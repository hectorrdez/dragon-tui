//! Orchestrator patrol (feature 086): every few minutes the app sends the
//! orchestrator a compact status of its agents so it can close finished or
//! idle ones, or launch missing ones, without the user asking.
//!
//! This module is pure: the clock is passed in, nothing sleeps and nothing is
//! sent from here. `orchestrator::drive` feeds it events, asks `due`, builds
//! the rows and sends what `snapshot` returns.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use crate::agent::event::AgentEvent;

/// Minimum time between two patrol rounds.
pub const PATROL_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Agents reported per round; more are covered by rotating on later rounds.
pub const PATROL_BATCH: usize = 5;
/// Quiet time after which an agent counts as idle in the report.
pub const IDLE_AFTER: Duration = Duration::from_secs(5 * 60);
/// Marker of the message, quoted by the orchestrator prompt.
pub const PATROL_TAG: &str = "[RONDA]";

/// What the app knows about one agent at patrol time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub id: String,
    pub role: &'static str,
    pub feature: Option<String>,
    /// `RUNNING`, `IDLE`, `ERROR`, `ESPERANDO` or `STOPPED`.
    pub state: &'static str,
    pub idle: Duration,
    pub last_event: String,
    pub errors: u32,
    /// Reason the agent waits for the user (085).
    pub escalation: Option<String>,
}

impl AgentRow {
    /// Part of the row that, when it changes, makes the round worth sending.
    /// The exact idle time is left out (it grows by itself); only whether the
    /// agent crossed `IDLE_AFTER` counts.
    fn key(&self) -> String {
        format!(
            "{}|{}|{:?}|{}|{}|{}|{:?}",
            self.id,
            self.state,
            self.feature,
            self.last_event,
            self.errors,
            self.idle >= IDLE_AFTER,
            self.escalation
        )
    }

    fn line(&self) -> String {
        let feature = self
            .feature
            .as_deref()
            .map(|f| format!(", feature {f}"))
            .unwrap_or_default();
        let escalation = self
            .escalation
            .as_deref()
            .map(|r| format!(", espera al usuario: {r}"))
            .unwrap_or_default();
        format!(
            "- {} ({}{feature}): {}, inactivo {} min, ultimo evento: {}, errores: {}{escalation}",
            self.id,
            self.role,
            self.state,
            self.idle.as_secs() / 60,
            self.last_event,
            self.errors
        )
    }
}

/// Last activity seen from one agent.
#[derive(Debug, Clone)]
struct Activity {
    last: Instant,
    event: String,
    errors: u32,
}

/// Patrol state owned by `OrchState`.
#[derive(Debug, Default)]
pub struct Patrol {
    /// Start of the current interval (first sight, or last round decided).
    mark: Option<Instant>,
    /// Fingerprint of the agents at the last completed rotation.
    fingerprint: Option<u64>,
    /// First row of the next batch while a rotation is unfinished.
    cursor: usize,
    activity: HashMap<String, Activity>,
}

impl Patrol {
    /// Records the events of `batch` (idle time, last event, errors) and starts
    /// the first interval on first use.
    pub fn observe(&mut self, batch: &[(String, AgentEvent)], now: Instant) {
        self.mark.get_or_insert(now);
        for (id, event) in batch {
            let entry = self.touch(id, now);
            entry.last = now;
            match event {
                AgentEvent::Text(_) => entry.event = "texto".into(),
                AgentEvent::Thinking(_) => entry.event = "pensando".into(),
                AgentEvent::ToolCall { name, .. } => entry.event = format!("tool {name}"),
                AgentEvent::ToolResult { is_error, .. } => {
                    if *is_error {
                        entry.errors += 1;
                        entry.event = "tool con error".into();
                    } else {
                        entry.event = "tool ok".into();
                    }
                }
                AgentEvent::Question { .. } => entry.event = "pregunta".into(),
                _ => {}
            }
        }
    }

    fn touch(&mut self, id: &str, now: Instant) -> &mut Activity {
        self.activity
            .entry(id.to_string())
            .or_insert_with(|| Activity {
                last: now,
                event: "ninguno".into(),
                errors: 0,
            })
    }

    /// Idle time, last event and error count of `id` at `now`.
    pub fn activity_of(&mut self, id: &str, now: Instant) -> (Duration, String, u32) {
        let a = self.touch(id, now);
        (
            now.saturating_duration_since(a.last),
            a.event.clone(),
            a.errors,
        )
    }

    /// Starts counting idle time for every agent in `alive` the first time it
    /// is seen, and drops what is known of agents that are not alive any more.
    pub fn track(&mut self, alive: &[&str], now: Instant) {
        self.activity.retain(|id, _| alive.contains(&id.as_str()));
        for id in alive {
            self.touch(id, now);
        }
    }

    /// True when a round should be looked at now: the interval passed and the
    /// orchestrator is not in the middle of a turn.
    pub fn due(&self, now: Instant, orchestrator_busy: bool) -> bool {
        !orchestrator_busy
            && self
                .mark
                .is_some_and(|t| now.saturating_duration_since(t) >= PATROL_INTERVAL)
    }

    /// Restarts the interval: a round was sent, or there was nothing to say.
    pub fn done(&mut self, now: Instant) {
        self.mark = Some(now);
    }

    /// Message for the orchestrator, or `None` when nothing changed since the
    /// last completed rotation (or there are no agents). With more than
    /// `PATROL_BATCH` rows each call reports the next batch; the rotation is
    /// complete (and the fingerprint stored) when the last batch went out.
    pub fn snapshot(&mut self, rows: &[AgentRow]) -> Option<String> {
        if rows.is_empty() {
            self.cursor = 0;
            return None;
        }
        let mut hasher = DefaultHasher::new();
        for row in rows {
            row.key().hash(&mut hasher);
        }
        let fingerprint = hasher.finish();
        if self.cursor == 0 && self.fingerprint == Some(fingerprint) {
            return None;
        }
        let start = if self.cursor < rows.len() {
            self.cursor
        } else {
            0
        };
        let end = (start + PATROL_BATCH).min(rows.len());
        if end >= rows.len() {
            self.fingerprint = Some(fingerprint);
            self.cursor = 0;
        } else {
            self.cursor = end;
        }
        let lines: Vec<String> = rows[start..end].iter().map(AgentRow::line).collect();
        Some(format!(
            "{PATROL_TAG} revision periodica de agentes ({}-{} de {}):\n{}\n\
             Decide si cerrar los terminados o inactivos (close) o lanzar los que falten \
             (spawn/assign) con los comandos de siempre. No cierres a un agente que siga \
             trabajando (RUNNING) ni a uno que espera al usuario. Si no hace falta nada, no \
             hagas nada.",
            start + 1,
            end,
            rows.len(),
            lines.join("\n")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, state: &'static str) -> AgentRow {
        AgentRow {
            id: id.into(),
            role: "programador",
            feature: None,
            state,
            idle: Duration::from_secs(10),
            last_event: "texto".into(),
            errors: 0,
            escalation: None,
        }
    }

    fn rows(n: usize) -> Vec<AgentRow> {
        (1..=n)
            .map(|i| row(&format!("programador-{i}"), "IDLE"))
            .collect()
    }

    #[test]
    fn due_only_after_the_interval() {
        let t0 = Instant::now();
        let mut p = Patrol::default();
        assert!(!p.due(t0, false), "no interval started yet");
        p.observe(&[], t0);
        assert!(!p.due(t0 + PATROL_INTERVAL - Duration::from_secs(1), false));
        assert!(p.due(t0 + PATROL_INTERVAL, false));
        p.done(t0 + PATROL_INTERVAL);
        assert!(!p.due(t0 + PATROL_INTERVAL + Duration::from_secs(60), false));
        assert!(p.due(t0 + PATROL_INTERVAL * 2, false));
    }

    #[test]
    fn skipped_while_the_orchestrator_is_busy_and_retried_after() {
        let t0 = Instant::now();
        let mut p = Patrol::default();
        p.observe(&[], t0);
        let late = t0 + PATROL_INTERVAL * 2;
        assert!(!p.due(late, true), "busy: skipped");
        assert!(p.due(late, false), "still due once it is free");
    }

    #[test]
    fn nothing_is_sent_when_nothing_changed() {
        let mut p = Patrol::default();
        let list = rows(2);
        let first = p.snapshot(&list).expect("first round reports");
        assert!(first.starts_with(PATROL_TAG), "{first}");
        assert!(first.contains("programador-1") && first.contains("programador-2"));
        assert_eq!(p.snapshot(&list), None, "same state: silent");
        assert_eq!(p.snapshot(&[]), None, "no agents: silent");
    }

    #[test]
    fn a_state_change_makes_the_next_round_report() {
        let mut p = Patrol::default();
        let mut list = rows(2);
        p.snapshot(&list).unwrap();
        list[1].state = "RUNNING";
        let msg = p.snapshot(&list).expect("changed");
        assert!(
            msg.contains("programador-2 (programador): RUNNING"),
            "{msg}"
        );
        // Idle time alone growing does not count; crossing IDLE_AFTER does.
        list[1].idle = Duration::from_secs(120);
        assert_eq!(p.snapshot(&list), None);
        list[1].idle = IDLE_AFTER;
        assert!(p.snapshot(&list).is_some());
        // So do an escalation and an error.
        list[0].escalation = Some("decide".into());
        assert!(
            p.snapshot(&list)
                .unwrap()
                .contains("espera al usuario: decide")
        );
        list[0].errors = 1;
        assert!(p.snapshot(&list).is_some());
    }

    #[test]
    fn big_teams_are_reported_in_rotating_batches() {
        let mut p = Patrol::default();
        let list = rows(7);
        let a = p.snapshot(&list).unwrap();
        assert!(a.contains("(1-5 de 7)"), "{a}");
        assert!(a.contains("programador-5") && !a.contains("programador-6"));
        let b = p
            .snapshot(&list)
            .expect("rotation continues even if unchanged");
        assert!(b.contains("(6-7 de 7)"), "{b}");
        assert!(b.contains("programador-7") && !b.contains("- programador-1 "));
        assert_eq!(p.snapshot(&list), None, "rotation done, nothing changed");
    }

    #[test]
    fn observe_tracks_idle_last_event_and_errors() {
        let t0 = Instant::now();
        let mut p = Patrol::default();
        let id = "tester-1".to_string();
        p.observe(
            &[
                (id.clone(), AgentEvent::Text("hola".into())),
                (
                    id.clone(),
                    AgentEvent::ToolResult {
                        id: "t".into(),
                        output: String::new(),
                        is_error: true,
                    },
                ),
            ],
            t0,
        );
        let (idle, event, errors) = p.activity_of(&id, t0 + Duration::from_secs(90));
        assert_eq!(idle, Duration::from_secs(90));
        assert_eq!(event, "tool con error");
        assert_eq!(errors, 1);
        p.track(&[], t0);
        assert_eq!(p.activity_of(&id, t0).2, 0, "forgotten agents start clean");
    }
}
