//! Context meter of a conversation (feature 092): how much of the model's window
//! the latest prompt fills. The figure is `autoclear::context_of` (feature 087).
//! Pure: fed by events, no I/O.

use crate::agent::event::AgentEvent;
use crate::autoclear::context_of;

const K200: u64 = 200_000;
const M1: u64 = 1_000_000;

/// Window of a model when the adapter reports none. `None` = not known.
pub fn estimated_window(model: &str) -> Option<u64> {
    let model = model.trim().to_ascii_lowercase();
    // `provider/model` (pi, opencode) is the same model.
    let name = model.rsplit('/').next().unwrap_or_default();
    if name.ends_with("[1m]") {
        return Some(M1);
    }
    match name {
        "sonnet" | "opus" | "haiku" | "fable" => return Some(M1),
        "gpt-5.5" | "gpt-5.4" => return Some(272_000),
        "gpt-5.4-mini" | "gpt-5.3-codex" | "gpt-5-mini" => return Some(400_000),
        _ => {}
    }
    let claude = name.strip_prefix("claude-")?;
    let (family, version) = claude.split_once('-')?;
    if !matches!(family, "fable" | "opus" | "sonnet" | "haiku") {
        return None;
    }
    if version.starts_with("4-5") {
        Some(K200)
    } else if ["5", "4-6", "4-7", "4-8"]
        .iter()
        .any(|v| version.starts_with(v))
    {
        Some(M1)
    } else {
        None
    }
}

/// `950`, `42k`, `1M`.
fn short(tokens: u64) -> String {
    if tokens >= M1 && tokens.is_multiple_of(M1) {
        format!("{}M", tokens / M1)
    } else if tokens >= 1000 {
        format!("{}k", tokens / 1000)
    } else {
        tokens.to_string()
    }
}

/// Context state of one conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextMeter {
    tokens: Option<u64>,
    /// Window the adapter reported, with the model it was reported for.
    window: Option<(String, u64)>,
}

impl ContextMeter {
    /// Folds one event in; `model` is the conversation's model.
    pub fn observe(&mut self, event: &AgentEvent, model: &str) {
        if *event == AgentEvent::ContextCleared {
            self.tokens = Some(0);
        }
        if let Some(tokens) = context_of(event) {
            self.tokens = Some(tokens);
        }
        if let AgentEvent::Context {
            window: Some(window),
            ..
        } = event
            && *window > 0
        {
            self.window = Some((model.to_string(), *window));
        }
    }

    /// `contexto 42k / 200k (21%)`; `~` marks an estimated window.
    pub fn text(&self, model: &str) -> String {
        let Some(tokens) = self.tokens else {
            return "contexto desconocido".into();
        };
        let reported = self.window.as_ref().filter(|(m, _)| m == model);
        let (mark, window) = match reported {
            Some((_, window)) => ("", Some(*window)),
            None => ("~", estimated_window(model)),
        };
        match window {
            Some(window) => format!(
                "contexto {} / {mark}{} ({}%)",
                short(tokens),
                short(window),
                tokens.saturating_mul(100) / window
            ),
            None => format!("contexto {}", short(tokens)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, read: u64, off_context: bool) -> AgentEvent {
        AgentEvent::Usage {
            input_tokens: input,
            output_tokens: 5,
            cache_read_tokens: read,
            cache_creation_tokens: 0,
            cost_usd: None,
            off_context,
        }
    }

    fn window(window: u64) -> AgentEvent {
        AgentEvent::Context {
            tokens: None,
            window: Some(window),
        }
    }

    fn after(events: &[AgentEvent], model: &str) -> String {
        let mut meter = ContextMeter::default();
        for event in events {
            meter.observe(event, model);
        }
        meter.text(model)
    }

    #[test]
    fn formats_tokens_window_and_percent() {
        let events = [window(200_000), usage(2_000, 40_000, false)];
        assert_eq!(after(&events, "x"), "contexto 42k / 200k (21%)");
    }

    #[test]
    fn unknown_without_data() {
        assert_eq!(after(&[], "sonnet"), "contexto desconocido");
        assert_eq!(after(&[window(200_000)], "x"), "contexto desconocido");
        assert_eq!(
            after(&[usage(9, 9, true)], "sonnet"),
            "contexto desconocido"
        );
    }

    #[test]
    fn table_window_is_marked_and_unknown_model_shows_tokens_only() {
        let events = [usage(42_000, 0, false)];
        assert_eq!(
            after(&events, "claude-haiku-4-5"),
            "contexto 42k / ~200k (21%)"
        );
        assert_eq!(
            after(&events, "openai/gpt-5.5"),
            "contexto 42k / ~272k (15%)"
        );
        assert_eq!(after(&events, "claude-code"), "contexto 42k");
    }

    #[test]
    fn clear_goes_back_to_zero() {
        let events = [
            window(200_000),
            usage(42_000, 0, false),
            AgentEvent::ContextCleared,
        ];
        assert_eq!(after(&events, "x"), "contexto 0 / 200k (0%)");
    }

    #[test]
    fn another_model_changes_the_window() {
        let mut meter = ContextMeter::default();
        meter.observe(&window(1_000_000), "sonnet");
        meter.observe(&usage(100_000, 0, false), "sonnet");
        assert_eq!(meter.text("sonnet"), "contexto 100k / 1M (10%)");
        assert_eq!(
            meter.text("claude-haiku-4-5"),
            "contexto 100k / ~200k (50%)"
        );
    }

    #[test]
    fn latest_call_only_and_off_context_reports_ignored() {
        let events = [
            usage(2_000, 40_000, false),
            usage(1_000, 30_000, false),
            // Subagent or turn total.
            usage(500_000, 0, true),
        ];
        assert_eq!(after(&events, "x"), "contexto 31k");
    }
}
