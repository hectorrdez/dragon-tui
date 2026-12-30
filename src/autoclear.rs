//! Context auto-clear of Enrage agents (feature 087). When an agent's context
//! nears the limit, the app asks it for a short handoff note, relaunches the
//! same instance with a new session and sends the note as its first message.
//!
//! This module is pure: the clock is passed in, nothing sleeps and nothing is
//! sent from here. `orchestrator::drive` feeds it the events, performs the
//! `Step` it returns and reports back with `relaunched` or `failed`.
//!
//! Context size. Adapters emit `Usage` as per-message growth, so the plain sum
//! of a conversation is NOT its context. Every API call (one assistant message
//! in Claude Code) reports its whole prompt: real input + cache read + cache
//! creation. The context is that figure of the LATEST message; growth events
//! with no input (streaming output tokens) leave it untouched. Adapters that
//! never report input produce no figure and are never cleaned. Reports marked
//! `off_context` (subagents, turn totals) are skipped; Codex gives its figure
//! in a `Context` event instead.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::agent::event::AgentEvent;

/// Context tokens that trigger the clean-up (default of `autoclear_tokens`).
pub const AUTOCLEAR_THRESHOLD: u32 = 150_000;
/// Wait before a failed clean-up may be tried again.
pub const COOLDOWN: Duration = Duration::from_secs(10 * 60);
/// Longest wait for the handoff note.
pub const HANDOFF_TIMEOUT: Duration = Duration::from_secs(3 * 60);
/// Longest note passed on, in characters.
pub const MAX_NOTE: usize = 4000;
/// Message that asks the agent for its note.
pub const HANDOFF_REQUEST: &str = "[LIMPIEZA DE CONTEXTO] Escribe tu nota de handoff breve: que hiciste, siguiente paso, archivos tocados, trampas. Responde solo con la nota.";
/// First line of the message that starts the new session.
pub const RESUME_PREFIX: &str = "Continuas tras limpiar contexto. Nota de handoff:";

/// Context tokens an event reveals: the prompt of one model call.
pub fn context_of(event: &AgentEvent) -> Option<u64> {
    match event {
        AgentEvent::Usage {
            input_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            off_context: false,
            ..
        } => {
            let total = input_tokens
                .saturating_add(*cache_read_tokens)
                .saturating_add(*cache_creation_tokens);
            (total > 0).then_some(total)
        }
        AgentEvent::Context { tokens, .. } => tokens.filter(|t| *t > 0),
        _ => None,
    }
}

/// True when `tokens` reached `threshold` at a quiet point.
pub fn should_clear(tokens: u64, threshold: u32, quiet: bool) -> bool {
    quiet && threshold > 0 && tokens >= u64::from(threshold)
}

/// Text of the note made safe to pass on: no code fence a receiving agent
/// could echo as a `dragon` block, cut at `MAX_NOTE`.
pub fn clean_note(text: &str) -> String {
    let flat = text.replace("```", "'''");
    flat.trim().chars().take(MAX_NOTE).collect()
}

/// What the owner must do next.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Send `HANDOFF_REQUEST`.
    RequestHandoff,
    /// Relaunch with a new session and send this note.
    Relaunch(String),
    /// Gave up waiting for the note.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    AwaitingHandoff,
    Relaunching,
}

/// Context state of one role instance.
#[derive(Debug)]
pub struct ContextTracker {
    tokens: u64,
    armed: bool,
    rearm_at: Option<Instant>,
    phase: Phase,
    started: Option<Instant>,
    note: String,
    last_event: Option<Instant>,
    open_tools: HashSet<String>,
}

impl Default for ContextTracker {
    fn default() -> Self {
        Self {
            tokens: 0,
            armed: true,
            rearm_at: None,
            phase: Phase::Idle,
            started: None,
            note: String::new(),
            last_event: None,
            open_tools: HashSet::new(),
        }
    }
}

impl ContextTracker {
    /// Latest known context size.
    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Folds one event of the instance in.
    pub fn observe(&mut self, event: &AgentEvent, now: Instant) {
        self.last_event = Some(now);
        if let Some(tokens) = context_of(event) {
            self.tokens = tokens;
        }
        match event {
            AgentEvent::ToolCall { id, .. } => {
                self.open_tools.insert(id.clone());
            }
            AgentEvent::ToolResult { id, .. } => {
                self.open_tools.remove(id);
            }
            AgentEvent::Text(text) if self.phase == Phase::AwaitingHandoff => {
                self.note.push_str(text);
            }
            _ => {}
        }
    }

    /// Not mid-turn: no tool open and no event for `settle`.
    pub fn quiet(&self, now: Instant, settle: Duration) -> bool {
        self.open_tools.is_empty()
            && self
                .last_event
                .is_none_or(|t| now.saturating_duration_since(t) >= settle)
    }

    /// Decides the next step. `blocked` holds the agent back (it waits for the
    /// user); `enabled` is the setting.
    pub fn step(
        &mut self,
        now: Instant,
        settle: Duration,
        enabled: bool,
        blocked: bool,
        threshold: u32,
    ) -> Option<Step> {
        let quiet = self.quiet(now, settle);
        match self.phase {
            Phase::Idle => {
                if self.rearm_at.is_some_and(|t| now >= t) {
                    self.rearm_at = None;
                    self.armed = true;
                }
                if !enabled || blocked || !self.armed || self.rearm_at.is_some() {
                    return None;
                }
                if !should_clear(self.tokens, threshold, quiet) {
                    return None;
                }
                self.armed = false;
                self.phase = Phase::AwaitingHandoff;
                self.started = Some(now);
                self.note.clear();
                // The request is about to start a turn: not quiet until it answers.
                self.last_event = Some(now);
                Some(Step::RequestHandoff)
            }
            Phase::AwaitingHandoff => {
                let note = clean_note(&self.note);
                if quiet && !note.is_empty() {
                    self.phase = Phase::Relaunching;
                    return Some(Step::Relaunch(note));
                }
                let waited = self
                    .started
                    .is_some_and(|t| now.saturating_duration_since(t) >= HANDOFF_TIMEOUT);
                waited.then(|| Step::Failed("sin nota de handoff".into()))
            }
            Phase::Relaunching => None,
        }
    }

    /// The clean-up failed: the agent stays as it is and may try again after
    /// `COOLDOWN`.
    pub fn failed(&mut self, now: Instant) {
        self.phase = Phase::Idle;
        self.note.clear();
        self.started = None;
        self.armed = false;
        self.rearm_at = Some(now + COOLDOWN);
    }

    /// The instance runs a new session: the context starts again from zero.
    pub fn relaunched(&mut self, now: Instant) {
        self.phase = Phase::Idle;
        self.note.clear();
        self.started = None;
        self.tokens = 0;
        self.armed = true;
        self.rearm_at = None;
        self.open_tools.clear();
        self.last_event = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTLE: Duration = Duration::from_secs(2);
    const T: u32 = 1000;

    fn usage(input: u64, read: u64, creation: u64) -> AgentEvent {
        AgentEvent::Usage {
            input_tokens: input,
            output_tokens: 5,
            cache_read_tokens: read,
            cache_creation_tokens: creation,
            cost_usd: None,
            off_context: false,
        }
    }

    fn text(s: &str) -> AgentEvent {
        AgentEvent::Text(s.into())
    }

    fn step(t: &mut ContextTracker, now: Instant) -> Option<Step> {
        t.step(now, SETTLE, true, false, T)
    }

    #[test]
    fn context_is_the_prompt_of_the_latest_call_not_a_running_sum() {
        let now = Instant::now();
        let mut t = ContextTracker::default();
        t.observe(&usage(10, 400, 100), now);
        t.observe(&usage(12, 500, 0), now);
        assert_eq!(t.tokens(), 512, "latest message, not 510 + 512");
        // Output-only growth leaves it alone.
        t.observe(&usage(0, 0, 0), now);
        assert_eq!(t.tokens(), 512);
    }

    #[test]
    fn should_clear_needs_threshold_and_quiet() {
        assert!(should_clear(1000, 1000, true));
        assert!(!should_clear(999, 1000, true));
        assert!(!should_clear(5000, 1000, false));
        assert!(!should_clear(5000, 0, true));
    }

    #[test]
    fn fires_once_per_crossing() {
        let t0 = Instant::now();
        let mut t = ContextTracker::default();
        t.observe(&usage(0, 1200, 0), t0);
        let later = t0 + SETTLE;
        assert_eq!(step(&mut t, later), Some(Step::RequestHandoff));
        assert_eq!(t.phase(), Phase::AwaitingHandoff);
        // Still above the threshold: nothing more while waiting.
        assert_eq!(step(&mut t, later + SETTLE), None);
        t.observe(&text("nota"), later + SETTLE);
        assert_eq!(
            step(&mut t, later + SETTLE * 2),
            Some(Step::Relaunch("nota".into()))
        );
        t.relaunched(later + SETTLE * 2);
        assert_eq!(t.tokens(), 0);
        assert_eq!(step(&mut t, later + SETTLE * 4), None, "below again");
        // A new crossing fires again (re-armed).
        let t1 = later + SETTLE * 5;
        t.observe(&usage(0, 1500, 0), t1);
        assert_eq!(step(&mut t, t1 + SETTLE), Some(Step::RequestHandoff));
    }

    #[test]
    fn does_not_fire_mid_turn() {
        let t0 = Instant::now();
        let mut t = ContextTracker::default();
        t.observe(&usage(0, 2000, 0), t0);
        t.observe(
            &AgentEvent::ToolCall {
                id: "c".into(),
                name: "bash".into(),
                args: serde_json::json!({}),
            },
            t0,
        );
        let late = t0 + SETTLE * 10;
        assert_eq!(step(&mut t, late), None, "tool still open");
        t.observe(
            &AgentEvent::ToolResult {
                id: "c".into(),
                output: String::new(),
                is_error: false,
            },
            late,
        );
        assert_eq!(step(&mut t, late), None, "event just now");
        assert_eq!(step(&mut t, late + SETTLE), Some(Step::RequestHandoff));
    }

    #[test]
    fn disabled_or_blocked_never_fires() {
        let t0 = Instant::now();
        let mut t = ContextTracker::default();
        t.observe(&usage(0, 2000, 0), t0);
        let at = t0 + SETTLE;
        assert_eq!(t.step(at, SETTLE, false, false, T), None);
        assert_eq!(t.step(at, SETTLE, true, true, T), None);
        assert_eq!(
            t.step(at, SETTLE, true, false, T),
            Some(Step::RequestHandoff)
        );
    }

    #[test]
    fn no_usage_means_never_triggered() {
        let t0 = Instant::now();
        let mut t = ContextTracker::default();
        t.observe(&text("hola"), t0);
        assert_eq!(step(&mut t, t0 + SETTLE * 100), None);
    }

    #[test]
    fn missing_note_times_out_and_retries_after_the_cooldown() {
        let t0 = Instant::now();
        let mut t = ContextTracker::default();
        t.observe(&usage(0, 2000, 0), t0);
        let at = t0 + SETTLE;
        assert_eq!(step(&mut t, at), Some(Step::RequestHandoff));
        assert_eq!(
            step(&mut t, at + HANDOFF_TIMEOUT / 2),
            None,
            "still waiting"
        );
        let fail = at + HANDOFF_TIMEOUT;
        assert!(matches!(step(&mut t, fail), Some(Step::Failed(_))));
        t.failed(fail);
        assert_eq!(t.tokens(), 2000, "agent keeps its context");
        assert_eq!(step(&mut t, fail + COOLDOWN / 2), None, "cooling down");
        assert_eq!(
            step(&mut t, fail + COOLDOWN + SETTLE),
            Some(Step::RequestHandoff),
            "armed again"
        );
    }

    #[test]
    fn note_is_cleaned_and_cut() {
        assert_eq!(clean_note("  a ```dragon b  "), "a '''dragon b");
        assert_eq!(
            clean_note(&"x".repeat(MAX_NOTE + 50)).chars().count(),
            MAX_NOTE
        );
    }
}
