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
        /// Real input tokens only; cache tokens are reported apart.
        input_tokens: u64,
        output_tokens: u64,
        /// Prompt-cache tokens read. 0 when the CLI does not report them.
        #[serde(default)]
        cache_read_tokens: u64,
        /// Prompt-cache tokens written. 0 when the CLI does not report them.
        #[serde(default)]
        cache_creation_tokens: u64,
        /// Cost of this usage in USD, `None` when the CLI does not report it.
        #[serde(default)]
        cost_usd: Option<f64>,
        /// The counts are not the prompt of one call of the main conversation
        /// (subagent, or a turn total): they add to totals, never to the context.
        #[serde(default)]
        off_context: bool,
    },
    /// Context figures the adapter knows apart from `Usage` (feature 092):
    /// prompt of the latest main-conversation call and the model's window.
    Context {
        tokens: Option<u64>,
        window: Option<u64>,
    },
    SubagentSpawn {
        id: String,
        parent_id: Option<String>,
        name: String,
    },
    /// A subagent finished. Emitted by adapters that know (Claude Code, when the
    /// `tool_result` of the spawning tool arrives). Old JSONL never contains it.
    SubagentEnd {
        id: String,
    },
    /// A structured question with selectable options (Claude Code `AskUserQuestion`,
    /// opencode `question`). Old JSONL files simply never contain this variant.
    Question {
        id: String,
        header: String,
        question: String,
        options: Vec<QuestionOption>,
        multi_select: bool,
    },
    /// The user ran `/clear` (feature 091): the agent starts without the earlier
    /// context. A chat marker only, never sent to the agent. Old JSONL never has it.
    ContextCleared,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// Maps the `questions` array of an ask-user tool call to one `Question` per entry.
/// `id` is `<tool_use id>-<index>`. Accepts `multiSelect` (Claude Code) or `multiple`
/// (opencode). Entries without a question text are skipped.
pub fn questions_from_args(tool_id: &str, args: &serde_json::Value) -> Vec<AgentEvent> {
    let Some(items) = args.get("questions").and_then(|q| q.as_array()) else {
        return Vec::new();
    };
    let text = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string()
    };
    items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let question = text(item, "question");
            if question.is_empty() {
                return None;
            }
            let options = item
                .get("options")
                .and_then(|o| o.as_array())
                .map(|list| {
                    list.iter()
                        .map(|o| QuestionOption {
                            label: text(o, "label"),
                            description: text(o, "description"),
                        })
                        .filter(|o| !o.label.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let multi_select = ["multiSelect", "multiple"]
                .iter()
                .any(|k| item.get(*k).and_then(|b| b.as_bool()) == Some(true));
            Some(AgentEvent::Question {
                id: format!("{tool_id}-{index}"),
                header: text(item, "header"),
                question,
                options,
                multi_select,
            })
        })
        .collect()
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
    fn context_cleared_round_trip() {
        round_trip(&AgentEvent::ContextCleared);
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
            cache_read_tokens: 3,
            cache_creation_tokens: 2,
            cost_usd: Some(0.25),
            off_context: false,
        });
        round_trip(&AgentEvent::Usage {
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: None,
            off_context: false,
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

    #[test]
    fn subagent_end_round_trip() {
        round_trip(&AgentEvent::SubagentEnd { id: "s1".into() });
    }

    fn sample_question() -> AgentEvent {
        AgentEvent::Question {
            id: "t1-0".into(),
            header: "Lib".into(),
            question: "Cual?".into(),
            options: vec![QuestionOption {
                label: "A".into(),
                description: "la a".into(),
            }],
            multi_select: true,
        }
    }

    #[test]
    fn question_round_trip() {
        round_trip(&sample_question());
    }

    #[test]
    fn question_is_tagged_like_the_others() {
        let json = serde_json::to_string(&sample_question()).unwrap();
        assert!(json.starts_with(r#"{"Question":{"#), "{json}");
    }

    #[test]
    fn old_jsonl_lines_still_load() {
        let old = [
            r#"{"Text":"hola"}"#,
            r#"{"Usage":{"input_tokens":1,"output_tokens":2}}"#,
        ];
        for line in old {
            serde_json::from_str::<AgentEvent>(line).expect("old line");
        }
        // Usage lines written before cache and cost existed read them as 0 / None.
        let usage = serde_json::from_str::<AgentEvent>(old[1]).expect("old usage");
        assert_eq!(
            usage,
            AgentEvent::Usage {
                input_tokens: 1,
                output_tokens: 2,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
                off_context: false,
            }
        );
        // An option stored without description still loads.
        let q = r#"{"Question":{"id":"x","header":"","question":"q","options":[{"label":"A"}],"multi_select":false}}"#;
        assert!(matches!(
            serde_json::from_str::<AgentEvent>(q).unwrap(),
            AgentEvent::Question { .. }
        ));
    }
}
