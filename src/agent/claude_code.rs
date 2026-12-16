use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use super::adapter::{AgentAdapter, EventStream};
use super::event::AgentEvent;

const CLAUDE_BIN: &str = "claude";

/// Drives the Claude Code CLI in headless mode (`claude -p --output-format stream-json`).
///
/// `start` returns the event stream. Each `send` spawns one CLI turn whose stdout
/// lines are mapped to `AgentEvent`s and pushed into that stream. The session id
/// reported by the CLI is kept so later turns can pass `--resume`.
pub struct ClaudeCodeAdapter {
    cwd: Option<PathBuf>,
    session_id: Arc<Mutex<Option<String>>>,
    tx: Option<mpsc::UnboundedSender<AgentEvent>>,
    child: Option<Child>,
}

impl ClaudeCodeAdapter {
    pub fn new(cwd: Option<PathBuf>, session_id: Option<String>) -> Self {
        Self {
            cwd,
            session_id: Arc::new(Mutex::new(session_id)),
            tx: None,
            child: None,
        }
    }

    /// Session id captured from the last init/result message, if any.
    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|id| id.clone())
    }
}

#[async_trait]
impl AgentAdapter for ClaudeCodeAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.tx = Some(tx);
        let stream = stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        });
        Ok(Box::pin(stream))
    }

    async fn send(&mut self, message: String) -> Result<(), String> {
        let tx = self
            .tx
            .clone()
            .ok_or_else(|| "start() must be called before send()".to_string())?;

        if let Some(child) = self.child.as_mut() {
            let still_running = child
                .try_wait()
                .map_err(|e| format!("failed to poll claude: {e}"))?
                .is_none();
            if still_running {
                return Err("previous turn still running; call stop() first".to_string());
            }
        }

        let mut cmd = Command::new(CLAUDE_BIN);
        cmd.arg("-p")
            .arg(&message)
            .args(["--output-format", "stream-json", "--verbose"]);
        if let Some(id) = self.session_id() {
            cmd.arg("--resume").arg(id);
        }
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn claude: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "claude stdout was not captured".to_string())?;

        let session = Arc::clone(&self.session_id);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(id) = session_id_of(&line)
                    && let Ok(mut slot) = session.lock()
                {
                    *slot = Some(id);
                }
                for event in map_line(&line) {
                    if tx.send(event).is_err() {
                        return;
                    }
                }
            }
        });

        self.child = Some(child);
        Ok(())
    }

    async fn stop(&mut self) -> Result<(), String> {
        if let Some(mut child) = self.child.take() {
            child
                .kill()
                .await
                .map_err(|e| format!("failed to stop claude: {e}"))?;
        }
        Ok(())
    }
}

/// Maps one stream-json line to zero or more events. Malformed or unknown lines yield nothing.
pub fn map_line(line: &str) -> Vec<AgentEvent> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    match str_field(&value, "type") {
        Some("assistant") => map_assistant(&value),
        Some("user") => map_user(&value),
        Some("result") => usage_event(value.get("usage")).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Returns the session id carried by a `system/init` or `result` line.
pub fn session_id_of(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    let carries_session = match str_field(&value, "type")? {
        "result" => true,
        "system" => str_field(&value, "subtype") == Some("init"),
        _ => false,
    };
    if !carries_session {
        return None;
    }
    str_field(&value, "session_id").map(str::to_string)
}

fn map_assistant(value: &Value) -> Vec<AgentEvent> {
    let message = value.get("message").unwrap_or(&Value::Null);
    let mut events = Vec::new();
    for block in content_blocks(message) {
        match str_field(block, "type") {
            Some("text") => {
                if let Some(text) = str_field(block, "text") {
                    events.push(AgentEvent::Text(text.to_string()));
                }
            }
            Some("thinking") => {
                if let Some(thinking) = str_field(block, "thinking") {
                    events.push(AgentEvent::Thinking(thinking.to_string()));
                }
            }
            Some("tool_use") => {
                let id = str_field(block, "id").unwrap_or_default().to_string();
                let name = str_field(block, "name").unwrap_or_default().to_string();
                let args = block
                    .get("input")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                if is_subagent_tool(&name) {
                    let subagent = args
                        .get("subagent_type")
                        .and_then(Value::as_str)
                        .unwrap_or(&name)
                        .to_string();
                    events.push(AgentEvent::ToolCall {
                        id: id.clone(),
                        name,
                        args,
                    });
                    events.push(AgentEvent::SubagentSpawn {
                        id,
                        parent_id: None,
                        name: subagent,
                    });
                } else {
                    events.push(AgentEvent::ToolCall { id, name, args });
                }
            }
            _ => {}
        }
    }
    events.extend(usage_event(message.get("usage")));
    events
}

fn map_user(value: &Value) -> Vec<AgentEvent> {
    let message = value.get("message").unwrap_or(&Value::Null);
    content_blocks(message)
        .iter()
        .filter(|block| str_field(block, "type") == Some("tool_result"))
        .map(|block| AgentEvent::ToolResult {
            id: str_field(block, "tool_use_id")
                .unwrap_or_default()
                .to_string(),
            output: tool_result_text(block.get("content")),
            is_error: block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
        .collect()
}

fn usage_event(usage: Option<&Value>) -> Option<AgentEvent> {
    let usage = usage?;
    let input = usage.get("input_tokens").and_then(Value::as_u64);
    let output = usage.get("output_tokens").and_then(Value::as_u64);
    input.or(output)?;
    Some(AgentEvent::Usage {
        input_tokens: input.unwrap_or(0),
        output_tokens: output.unwrap_or(0),
    })
}

fn is_subagent_tool(name: &str) -> bool {
    matches!(name, "Task" | "Agent")
}

fn content_blocks(message: &Value) -> &[Value] {
    message
        .get("content")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Tool results carry either a plain string or an array of `{type, text}` blocks.
fn tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| str_field(item, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INIT: &str = r#"{"type":"system","subtype":"init","cwd":"C:\\proj","session_id":"sess-1","tools":["Bash"],"model":"claude-sonnet-5-5"}"#;
    const THINKING: &str = r#"{"type":"assistant","message":{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"thinking","thinking":"plan the listing","signature":"sig"}],"usage":{"input_tokens":3,"cache_creation_input_tokens":0,"output_tokens":1}},"session_id":"sess-1"}"#;
    const TEXT: &str = r#"{"type":"assistant","message":{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"Hi. Ready. What need?"}],"usage":{"input_tokens":2,"output_tokens":4}},"session_id":"sess-1"}"#;
    const TOOL_USE: &str = r#"{"type":"assistant","message":{"id":"msg_2","type":"message","role":"assistant","content":[{"type":"tool_use","id":"toolu_01","name":"Bash","input":{"command":"ls -la"}}]},"session_id":"sess-1"}"#;
    const TASK_USE: &str = r#"{"type":"assistant","message":{"id":"msg_3","type":"message","role":"assistant","content":[{"type":"tool_use","id":"toolu_02","name":"Task","input":{"description":"scan","prompt":"look around","subagent_type":"Explore"}}]},"session_id":"sess-1"}"#;
    const TOOL_RESULT_OK: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_01","type":"tool_result","content":"Cargo.toml\nsrc","is_error":false}]},"session_id":"sess-1"}"#;
    const TOOL_RESULT_ERR: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_03","type":"tool_result","content":[{"type":"text","text":"exit 1"}],"is_error":true}]},"session_id":"sess-1"}"#;
    const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1400,"result":"Hi. Ready. What need?","session_id":"sess-2","total_cost_usd":0.16,"usage":{"input_tokens":2,"cache_creation_input_tokens":41978,"cache_read_input_tokens":0,"output_tokens":13}}"#;

    #[test]
    fn maps_text_block() {
        assert_eq!(
            map_line(TEXT),
            vec![
                AgentEvent::Text("Hi. Ready. What need?".into()),
                AgentEvent::Usage {
                    input_tokens: 2,
                    output_tokens: 4,
                },
            ]
        );
    }

    #[test]
    fn maps_thinking_block() {
        assert_eq!(
            map_line(THINKING),
            vec![
                AgentEvent::Thinking("plan the listing".into()),
                AgentEvent::Usage {
                    input_tokens: 3,
                    output_tokens: 1,
                },
            ]
        );
    }

    #[test]
    fn maps_tool_use_to_tool_call() {
        assert_eq!(
            map_line(TOOL_USE),
            vec![AgentEvent::ToolCall {
                id: "toolu_01".into(),
                name: "Bash".into(),
                args: serde_json::json!({"command": "ls -la"}),
            }]
        );
    }

    #[test]
    fn task_tool_also_emits_subagent_spawn() {
        assert_eq!(
            map_line(TASK_USE),
            vec![
                AgentEvent::ToolCall {
                    id: "toolu_02".into(),
                    name: "Task".into(),
                    args: serde_json::json!({
                        "description": "scan",
                        "prompt": "look around",
                        "subagent_type": "Explore"
                    }),
                },
                AgentEvent::SubagentSpawn {
                    id: "toolu_02".into(),
                    parent_id: None,
                    name: "Explore".into(),
                },
            ]
        );
    }

    #[test]
    fn maps_tool_result_ok_and_error() {
        assert_eq!(
            map_line(TOOL_RESULT_OK),
            vec![AgentEvent::ToolResult {
                id: "toolu_01".into(),
                output: "Cargo.toml\nsrc".into(),
                is_error: false,
            }]
        );
        assert_eq!(
            map_line(TOOL_RESULT_ERR),
            vec![AgentEvent::ToolResult {
                id: "toolu_03".into(),
                output: "exit 1".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn maps_result_usage() {
        assert_eq!(
            map_line(RESULT),
            vec![AgentEvent::Usage {
                input_tokens: 2,
                output_tokens: 13,
            }]
        );
    }

    #[test]
    fn init_and_unknown_lines_emit_nothing() {
        assert!(map_line(INIT).is_empty());
        assert!(map_line(r#"{"type":"rate_limit_event"}"#).is_empty());
    }

    #[test]
    fn malformed_lines_are_skipped() {
        assert!(map_line("").is_empty());
        assert!(map_line("not json").is_empty());
        assert!(map_line(r#"{"type":"assistant","message":"#).is_empty());
        assert!(map_line(r#"{"type":"assistant","message":{"content":42}}"#).is_empty());
    }

    #[test]
    fn session_id_comes_from_init_and_result() {
        assert_eq!(session_id_of(INIT).as_deref(), Some("sess-1"));
        assert_eq!(session_id_of(RESULT).as_deref(), Some("sess-2"));
        assert_eq!(session_id_of(TEXT), None);
        assert_eq!(session_id_of("garbage"), None);
    }

    #[tokio::test]
    async fn send_before_start_fails_without_spawning() {
        let mut adapter = ClaudeCodeAdapter::new(None, None);
        assert!(adapter.send("hi".into()).await.is_err());
    }

    #[tokio::test]
    async fn stop_without_turn_is_ok() {
        let mut adapter = ClaudeCodeAdapter::new(None, Some("sess-1".into()));
        assert_eq!(adapter.session_id().as_deref(), Some("sess-1"));
        assert!(adapter.stop().await.is_ok());
    }
}
