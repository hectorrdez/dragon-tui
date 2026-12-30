use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

use super::adapter::{AgentAdapter, EventStream};
use super::event::AgentEvent;
use crate::config::PermissionMode;
use crate::usage::newest_rollouts;

/// Newest rollouts searched for the thread of the turn just finished.
const RECENT_ROLLOUTS: usize = 40;

/// Adapter for the Codex CLI: runs `codex exec --json "<prompt>"` and maps
/// its JSONL stdout to `AgentEvent`s.
///
/// `codex exec` is one-shot, so the prompt is queued with `send` and the
/// process is spawned by `start`.
pub struct CodexAdapter {
    program: String,
    cwd: Option<PathBuf>,
    model: Option<String>,
    prompt: Option<String>,
    child: Option<Child>,
    extra_args: Vec<String>,
}

/// Permission flags of `mode` (`codex exec --help`; this version has no
/// `--full-auto`, so auto-edit maps to the workspace-write sandbox).
pub fn permission_args(mode: PermissionMode) -> Option<Vec<String>> {
    let args: &[&str] = match mode {
        PermissionMode::Default => &[],
        PermissionMode::AcceptEdits => &["--sandbox", "workspace-write"],
        PermissionMode::Plan => &["--sandbox", "read-only"],
        PermissionMode::Yolo => &["--dangerously-bypass-approvals-and-sandbox"],
    };
    Some(args.iter().map(|a| a.to_string()).collect())
}

/// Arguments of one `codex exec` run. Empty `model` keeps the CLI default.
pub fn exec_args(prompt: &str, model: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut args = vec!["exec".to_string(), "--json".to_string()];
    if let Some(model) = model {
        args.extend(["-m".to_string(), model.to_string()]);
    }
    args.extend(extra.iter().cloned());
    args.push(prompt.to_string());
    args
}

impl CodexAdapter {
    /// Uses a specific executable (e.g. a resolved `codex.cmd` shim).
    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    /// Model passed as `-m`. Blank keeps the CLI default.
    pub fn with_model(mut self, model: impl AsRef<str>) -> Self {
        let model = model.as_ref().trim();
        self.model = (!model.is_empty()).then(|| model.to_string());
        self
    }

    pub fn new(cwd: Option<PathBuf>) -> Self {
        Self {
            program: "codex".to_string(),
            cwd,
            model: None,
            prompt: None,
            child: None,
            extra_args: Vec::new(),
        }
    }

    /// Permission flags and user args placed before the prompt.
    pub fn with_extra_args(mut self, extra: Vec<String>) -> Self {
        self.extra_args = extra;
        self
    }
}

#[async_trait]
impl AgentAdapter for CodexAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        let prompt = self
            .prompt
            .take()
            .ok_or("codex: no prompt queued, call send() before start()")?;

        let args = exec_args(&prompt, self.model.as_deref(), &self.extra_args);
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }

        let mut child = command
            .spawn()
            .map_err(|e| format!("failed to spawn codex: {e}"))?;
        let stdout = child.stdout.take().ok_or("codex: stdout was not piped")?;
        self.child = Some(child);

        let stream = async_stream::stream! {
            let mut lines = BufReader::new(stdout).lines();
            let mut seen_calls = HashSet::new();
            let mut thread = None;
            while let Ok(Some(line)) = lines.next_line().await {
                thread = thread.or_else(|| thread_id(&line));
                for event in stream_events(&line, &mut seen_calls) {
                    yield event;
                }
            }
            // Once per turn, after the process closed stdout (rollout complete).
            if let (Some(id), Some(dir)) = (thread, sessions_dir())
                && let Ok(Some(event)) =
                    tokio::task::spawn_blocking(move || rollout_context(&dir, &id)).await
            {
                yield event;
            }
        };
        Ok(Box::pin(stream))
    }

    async fn send(&mut self, message: String) -> Result<(), String> {
        if self.child.is_some() {
            return Err("codex exec is one-shot: start a new adapter for another prompt".into());
        }
        self.prompt = Some(message);
        Ok(())
    }

    /// One process per prompt: busy while it runs.
    fn is_busy(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }

    async fn stop(&mut self) -> Result<(), String> {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            child
                .wait()
                .await
                .map_err(|e| format!("failed to wait for codex: {e}"))?;
        }
        Ok(())
    }
}

fn thread_id(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    (str_field(&value, "type") == Some("thread.started"))
        .then(|| str_field(&value, "thread_id").map(str::to_string))?
}

fn stream_events(line: &str, seen_calls: &mut HashSet<String>) -> Vec<AgentEvent> {
    let mut events = map_line(line);
    // Completion-only records still carry the call for older Codex output.
    events.retain(|event| match event {
        AgentEvent::ToolCall { id, .. } => seen_calls.insert(id.clone()),
        _ => true,
    });
    events
}

/// Pure mapper: one JSONL line from `codex exec --json` to zero or more events.
/// Malformed lines and unknown item types yield no events.
pub fn map_line(line: &str) -> Vec<AgentEvent> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    match str_field(&value, "type") {
        Some("item.started") => value
            .get("item")
            .filter(|item| str_field(item, "type") == Some("command_execution"))
            .and_then(command_call)
            .into_iter()
            .collect(),
        Some("item.completed") => value.get("item").map(map_item).unwrap_or_default(),
        Some("turn.completed") => map_usage(&value),
        _ => Vec::new(),
    }
}

fn command_call(item: &Value) -> Option<AgentEvent> {
    Some(AgentEvent::ToolCall {
        id: str_field(item, "id")?.to_string(),
        name: "shell".into(),
        args: serde_json::json!({ "command": str_field(item, "command").unwrap_or_default() }),
    })
}

fn map_item(item: &Value) -> Vec<AgentEvent> {
    let Some(id) = str_field(item, "id") else {
        return Vec::new();
    };
    match str_field(item, "type") {
        Some("reasoning") => str_field(item, "text")
            .filter(|t| !t.is_empty())
            .map(|t| vec![AgentEvent::Thinking(t.to_string())])
            .unwrap_or_default(),
        Some("agent_message") => str_field(item, "text")
            .map(|t| vec![AgentEvent::Text(t.to_string())])
            .unwrap_or_default(),
        Some("command_execution") => {
            let output = str_field(item, "aggregated_output")
                .unwrap_or_default()
                .to_string();
            let exit_code = item.get("exit_code").and_then(Value::as_i64);
            let is_error = exit_code.is_some_and(|code| code != 0)
                || str_field(item, "status") == Some("failed");
            command_call(item)
                .into_iter()
                .chain([AgentEvent::ToolResult {
                    id: id.to_string(),
                    output,
                    is_error,
                }])
                .collect()
        }
        Some("mcp_tool_call") => {
            let server = str_field(item, "server").unwrap_or_default();
            let tool = str_field(item, "tool").unwrap_or_default();
            let args = item.get("arguments").cloned().unwrap_or(Value::Null);
            let (output, is_error) = match item.get("error").filter(|e| !e.is_null()) {
                Some(error) => (value_text(error), true),
                None => (
                    item.get("result").map(value_text).unwrap_or_default(),
                    str_field(item, "status") == Some("failed"),
                ),
            };
            vec![
                AgentEvent::ToolCall {
                    id: id.to_string(),
                    name: format!("{server}.{tool}"),
                    args,
                },
                AgentEvent::ToolResult {
                    id: id.to_string(),
                    output,
                    is_error,
                },
            ]
        }
        _ => Vec::new(),
    }
}

fn map_usage(value: &Value) -> Vec<AgentEvent> {
    let Some(usage) = value.get("usage") else {
        return Vec::new();
    };
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    vec![AgentEvent::Usage {
        input_tokens: count("input_tokens"),
        output_tokens: count("output_tokens"),
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        cost_usd: None,
        // Summed over every call of the turn (and `input_tokens` already holds
        // the cached part): the context comes from the rollout instead.
        off_context: true,
    }]
}

/// Context figures of the thread's rollout: the last `token_count` line has the
/// prompt of the latest call (cache included) and the window.
fn rollout_context(sessions: &Path, thread_id: &str) -> Option<AgentEvent> {
    let mut files = Vec::new();
    newest_rollouts(sessions, 3, RECENT_ROLLOUTS, &mut files);
    let suffix = format!("{thread_id}.jsonl");
    let file = files.iter().find(|f| {
        f.file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(&suffix))
    })?;
    let text = std::fs::read_to_string(file).ok()?;
    text.lines()
        .rev()
        .filter(|line| line.contains("last_token_usage"))
        .find_map(parse_token_count)
}

fn parse_token_count(line: &str) -> Option<AgentEvent> {
    let value: Value = serde_json::from_str(line).ok()?;
    let info = &value["payload"]["info"];
    Some(AgentEvent::Context {
        tokens: Some(info["last_token_usage"]["input_tokens"].as_u64()?),
        window: info["model_context_window"].as_u64(),
    })
}

fn sessions_dir() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    var("CODEX_HOME")
        .or_else(|| {
            var("USERPROFILE")
                .or_else(|| var("HOME"))
                .map(|home| home.join(".codex"))
        })
        .map(|home| home.join("sessions"))
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_args_map_every_mode() {
        let args = |m| permission_args(m).unwrap();
        assert!(args(PermissionMode::Default).is_empty());
        assert_eq!(
            args(PermissionMode::AcceptEdits),
            ["--sandbox", "workspace-write"]
        );
        assert_eq!(args(PermissionMode::Plan), ["--sandbox", "read-only"]);
        assert_eq!(
            args(PermissionMode::Yolo),
            ["--dangerously-bypass-approvals-and-sandbox"]
        );
    }

    #[test]
    fn exec_args_put_extra_after_model_and_before_prompt() {
        let extra = vec!["--dangerously-bypass-approvals-and-sandbox".to_string()];
        assert_eq!(
            exec_args("hola", Some("gpt-5.5"), &extra),
            [
                "exec",
                "--json",
                "-m",
                "gpt-5.5",
                "--dangerously-bypass-approvals-and-sandbox",
                "hola"
            ]
        );
    }

    #[test]
    fn exec_args_without_model_keep_cli_default() {
        assert_eq!(exec_args("hola", None, &[]), ["exec", "--json", "hola"]);
    }

    #[test]
    fn exec_args_pass_model_as_short_flag_before_prompt() {
        assert_eq!(
            exec_args("hola", Some("gpt-5.5"), &[]),
            ["exec", "--json", "-m", "gpt-5.5", "hola"]
        );
    }

    #[test]
    fn blank_model_builder_means_cli_default() {
        assert_eq!(CodexAdapter::new(None).with_model("  ").model, None);
        let adapter = CodexAdapter::new(None).with_model(" gpt-5.4 ");
        assert_eq!(adapter.model.as_deref(), Some("gpt-5.4"));
    }

    // Trimmed copies of lines recorded from `codex exec --json "say hi"`
    // (codex-cli 0.177.4), plus hand-written shapes marked below.
    const THREAD_STARTED: &str =
        r#"{"type":"thread.started","thread_id":"01a27e82-1570-7301-ad15-29a6f64ba478"}"#;
    const TURN_STARTED: &str = r#"{"type":"turn.started"}"#;
    const AGENT_MESSAGE: &str = r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"Hi!","phase":"final_answer"}}"#;
    const COMMAND_STARTED: &str = r#"{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"powershell.exe -Command \"Get-Content x\"","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#;
    const COMMAND_OK: &str = r#"{"type":"item.completed","item":{"id":"item_1","type":"command_execution","command":"powershell.exe -Command \"Get-Content x\"","aggregated_output":"name: caveman\r\n","exit_code":0,"status":"completed"}}"#;
    const COMMAND_FAILED: &str = r#"{"type":"item.completed","item":{"id":"item_3","type":"command_execution","command":"cargo test","aggregated_output":"error: test failed\n","exit_code":1,"status":"failed"}}"#;
    const TURN_COMPLETED: &str = r#"{"type":"turn.completed","usage":{"input_tokens":54938,"cached_input_tokens":36896,"cache_write_input_tokens":0,"output_tokens":79,"reasoning_output_tokens":0}}"#;
    // Hand-written: reasoning item shape not yet recorded.
    const REASONING: &str = r#"{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"Plan the edit"}}"#;
    // Hand-written: mcp tool call shape not yet recorded.
    const MCP_OK: &str = r#"{"type":"item.completed","item":{"id":"item_4","type":"mcp_tool_call","server":"docs","tool":"search","arguments":{"q":"rust"},"result":"found 2","error":null,"status":"completed"}}"#;
    const MCP_ERROR: &str = r#"{"type":"item.completed","item":{"id":"item_5","type":"mcp_tool_call","server":"docs","tool":"search","arguments":{"q":"rust"},"result":null,"error":"timeout","status":"failed"}}"#;

    #[test]
    fn thread_and_turn_start_emit_nothing() {
        assert!(map_line(THREAD_STARTED).is_empty());
        assert!(map_line(TURN_STARTED).is_empty());
    }

    #[test]
    fn agent_message_maps_to_text() {
        assert_eq!(
            map_line(AGENT_MESSAGE),
            vec![AgentEvent::Text("Hi!".into())]
        );
    }

    #[test]
    fn reasoning_maps_to_thinking() {
        assert_eq!(
            map_line(REASONING),
            vec![AgentEvent::Thinking("Plan the edit".into())]
        );
    }

    #[test]
    fn command_started_and_completed_emit_one_call_and_one_result() {
        let mut seen_calls = HashSet::new();
        let started = stream_events(COMMAND_STARTED, &mut seen_calls);
        assert!(matches!(started.as_slice(), [AgentEvent::ToolCall { id, .. }] if id == "item_1"));
        let completed = stream_events(COMMAND_OK, &mut seen_calls);
        assert!(
            matches!(completed.as_slice(), [AgentEvent::ToolResult { id, is_error: false, .. }] if id == "item_1")
        );
    }

    #[test]
    fn successful_command_maps_to_call_and_result() {
        assert_eq!(
            map_line(COMMAND_OK),
            vec![
                AgentEvent::ToolCall {
                    id: "item_1".into(),
                    name: "shell".into(),
                    args: serde_json::json!({ "command": "powershell.exe -Command \"Get-Content x\"" }),
                },
                AgentEvent::ToolResult {
                    id: "item_1".into(),
                    output: "name: caveman\r\n".into(),
                    is_error: false,
                },
            ]
        );
    }

    #[test]
    fn non_zero_exit_is_tool_error() {
        let events = map_line(COMMAND_FAILED);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[1],
            AgentEvent::ToolResult {
                id: "item_3".into(),
                output: "error: test failed\n".into(),
                is_error: true,
            }
        );
    }

    #[test]
    fn mcp_success_maps_to_call_and_result() {
        assert_eq!(
            map_line(MCP_OK),
            vec![
                AgentEvent::ToolCall {
                    id: "item_4".into(),
                    name: "docs.search".into(),
                    args: serde_json::json!({ "q": "rust" }),
                },
                AgentEvent::ToolResult {
                    id: "item_4".into(),
                    output: "found 2".into(),
                    is_error: false,
                },
            ]
        );
    }

    #[test]
    fn mcp_error_maps_to_tool_error() {
        let events = map_line(MCP_ERROR);
        assert_eq!(
            events[1],
            AgentEvent::ToolResult {
                id: "item_5".into(),
                output: "timeout".into(),
                is_error: true,
            }
        );
    }

    #[test]
    fn turn_completed_maps_to_usage() {
        assert_eq!(
            map_line(TURN_COMPLETED),
            vec![AgentEvent::Usage {
                input_tokens: 54938,
                output_tokens: 79,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
                off_context: true,
            }]
        );
    }

    #[test]
    fn context_comes_from_the_last_call_of_the_rollout_without_double_count() {
        // Recorded shape (codex-cli 0.179.0), trimmed. `input_tokens` includes
        // the cached part; `total_token_usage` sums every call.
        const LINE: &str = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":140236,"cached_input_tokens":127459},"last_token_usage":{"input_tokens":24260,"cached_input_tokens":24174},"model_context_window":475000}}}"#;
        let root = std::env::temp_dir().join(format!("dragon-codex-ctx-{}", std::process::id()));
        let day = root.join("2026").join("12").join("30");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join("rollout-x-th1.jsonl"), format!("{LINE}\n")).unwrap();
        let event = rollout_context(&root, "th1").expect("context");
        assert_eq!(crate::autoclear::context_of(&event), Some(24260));
        assert_eq!(
            event,
            AgentEvent::Context {
                tokens: Some(24260),
                window: Some(475000),
            }
        );
        assert_eq!(rollout_context(&root, "other"), None);
        // The turn total of `exec --json` never counts as context.
        let total = map_line(TURN_COMPLETED);
        assert_eq!(total.iter().find_map(crate::autoclear::context_of), None);
        assert_eq!(
            thread_id(THREAD_STARTED).as_deref(),
            Some("01a27e82-1570-7301-ad15-29a6f64ba478")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn malformed_and_unknown_lines_are_skipped() {
        assert!(map_line("").is_empty());
        assert!(map_line("{not json").is_empty());
        assert!(map_line("Reading additional input from stdin...").is_empty());
        assert!(map_line(r#"{"type":"item.completed"}"#).is_empty());
        assert!(
            map_line(r#"{"type":"item.completed","item":{"type":"agent_message","text":"no id"}}"#)
                .is_empty()
        );
        assert!(map_line(r#"{"type":"turn.completed"}"#).is_empty());
    }

    #[tokio::test]
    async fn send_queues_prompt_and_stop_without_child_is_noop() {
        let mut adapter = CodexAdapter::new(None);
        adapter.send("say hi".into()).await.expect("queue prompt");
        assert_eq!(adapter.prompt.as_deref(), Some("say hi"));
        adapter.stop().await.expect("stop without child is a no-op");
    }

    #[tokio::test]
    async fn start_without_prompt_fails_without_spawning() {
        let mut adapter = CodexAdapter::new(None);
        assert!(adapter.start().await.is_err());
    }
}
