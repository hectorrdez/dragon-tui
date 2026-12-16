use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AgentEvent {
    Thinking(String),
    Text(String),
    ToolCall {
        id: String,
        name: String,
        args: serde_json::Value,
    },
    ToolResult {
        id: String,
        output: String,
        is_error: bool,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
    },
    SubagentSpawn {
        id: String,
        parent_id: Option<String>,
        name: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(event: &AgentEvent) {
        let json = serde_json::to_string(event).expect("serialize");
        let back: AgentEvent = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(&back, event);
    }

    #[test]
    fn thinking_round_trip() {
        round_trip(&AgentEvent::Thinking("hmm".into()));
    }

    #[test]
    fn text_round_trip() {
        round_trip(&AgentEvent::Text("hello".into()));
    }

    #[test]
    fn tool_call_round_trip() {
        round_trip(&AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            args: serde_json::json!({"cmd": "ls"}),
        });
    }

    #[test]
    fn tool_result_round_trip() {
        round_trip(&AgentEvent::ToolResult {
            id: "c1".into(),
            output: "ok".into(),
            is_error: false,
        });
    }

    #[test]
    fn usage_round_trip() {
        round_trip(&AgentEvent::Usage {
            input_tokens: 10,
            output_tokens: 5,
        });
    }

    #[test]
    fn subagent_spawn_round_trip() {
        round_trip(&AgentEvent::SubagentSpawn {
            id: "s1".into(),
            parent_id: Some("c1".into()),
            name: "worker".into(),
        });
    }
}
