use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

use super::adapter::{AgentAdapter, EventStream};
use super::event::AgentEvent;
use crate::config::PermissionMode;

/// Adapter for the Pi coding agent running in RPC mode (`pi --mode rpc`).
///
/// Protocol: strict JSONL on stdin/stdout. Commands go to stdin, session
/// events come out of stdout. Stderr is discarded so diagnostics never
/// corrupt the protocol or the TUI.
pub struct PiAdapter {
    program: String,
    model: Option<String>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    extra_args: Vec<String>,
    /// Set by `send`, cleared when the reader sees the turn end (`agent_settled`)
    /// or the stream closes.
    busy: Arc<AtomicBool>,
}

/// Record that ends a turn in `pi --mode rpc` (the agent has settled after a
/// `prompt`). Only seen in `lifecycle_records_are_ignored`, not in a full turn fixture.
const TURN_END: &str = "agent_settled";

/// Event stream of the RPC lines read from `lines`. Clears `busy` on the turn end
/// and when the stream closes.
fn rpc_stream<R>(reader: R, busy: Arc<AtomicBool>) -> EventStream
where
    R: AsyncBufRead + Unpin + Send + 'static,
{
    let mut lines = reader.lines();
    Box::pin(async_stream::stream! {
        // next_line splits on LF only (strips a trailing CR), as the
        // RPC framing requires; it never splits on Unicode separators.
        while let Ok(Some(line)) = lines.next_line().await {
            if turn_ends(&line) {
                busy.store(false, Ordering::SeqCst);
            }
            for event in map_line(&line) {
                yield event;
            }
        }
        busy.store(false, Ordering::SeqCst);
    })
}

/// True for the record that ends a turn: `agent_settled`, or a `prompt` response
/// that started no run (rejected, or handled by an extension).
fn turn_ends(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|v| {
        v["type"] == TURN_END
            || (v["type"] == "response"
                && v["command"] == "prompt"
                && (v["success"] == false || v["data"]["disposition"] == "handled"))
    })
}

/// Pi has no permission flags (`pi --help`; its tools run unprompted), so only
/// the default mode exists. Gap: no approve/plan mode to map.
pub fn permission_args(mode: PermissionMode) -> Option<Vec<String>> {
    (mode == PermissionMode::Default).then(Vec::new)
}

/// Arguments of the RPC process. Empty `model` keeps the CLI default.
pub fn rpc_args(model: Option<&str>, extra: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["--mode", "rpc", "--no-session"]
        .map(str::to_string)
        .to_vec();
    if let Some(model) = model {
        args.extend(["--model".to_string(), model.to_string()]);
    }
    args.extend(extra.iter().cloned());
    args
}

impl PiAdapter {
    /// Uses the `pi` executable found on PATH.
    pub fn new() -> Self {
        Self::with_program("pi")
    }

    /// Uses a specific executable (useful when `pi` is only available as a
    /// shim, e.g. `pi.cmd` on Windows).
    pub fn with_program(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            model: None,
            child: None,
            stdin: None,
            extra_args: Vec::new(),
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    /// User args appended to the RPC process arguments.
    pub fn with_extra_args(mut self, extra: Vec<String>) -> Self {
        self.extra_args = extra;
        self
    }

    /// Model pattern or id passed as `--model` (`provider/id` accepted). Blank
    /// keeps the CLI default.
    pub fn with_model(mut self, model: impl AsRef<str>) -> Self {
        let model = model.as_ref().trim();
        self.model = (!model.is_empty()).then(|| model.to_string());
        self
    }
}

impl Default for PiAdapter {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl AgentAdapter for PiAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        if self.child.is_some() {
            return Err("pi adapter already started".into());
        }

        let mut child = Command::new(&self.program)
            .args(rpc_args(self.model.as_deref(), &self.extra_args))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("failed to spawn `{}`: {e}", self.program))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "pi stdin not available".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "pi stdout not available".to_string())?;

        self.stdin = Some(stdin);
        self.child = Some(child);

        Ok(rpc_stream(BufReader::new(stdout), self.busy.clone()))
    }

    async fn send(&mut self, message: String) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "pi adapter not started".to_string())?;

        let command = serde_json::json!({ "type": "prompt", "message": message });
        let mut line = command.to_string();
        line.push('\n');

        self.busy.store(true, Ordering::SeqCst);
        let written = async {
            stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("failed to write to pi stdin: {e}"))?;
            stdin
                .flush()
                .await
                .map_err(|e| format!("failed to flush pi stdin: {e}"))
        }
        .await;
        if written.is_err() {
            self.busy.store(false, Ordering::SeqCst);
        }
        written
    }

    fn is_busy(&mut self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    async fn stop(&mut self) -> Result<(), String> {
        self.stdin = None;
        self.busy.store(false, Ordering::SeqCst);
        match self.child.take() {
            Some(mut child) => child
                .kill()
                .await
                .map_err(|e| format!("failed to kill pi: {e}")),
            None => Ok(()),
        }
    }
}

/// Maps one stdout record from `pi --mode rpc` to zero or more events.
///
/// Pure function: no I/O. Malformed JSON and unrecognised records yield an
/// empty vector. Only final/authoritative data is emitted:
/// - `thinking_delta` / `text_delta` stream as `Thinking` / `Text`.
/// - `text_end` / `thinking_end` are skipped (they repeat the deltas).
/// - Usage comes from the completed assistant `message_end`, because the
///   streaming `usage` field is cumulative and would double count.
pub fn map_line(line: &str) -> Vec<AgentEvent> {
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };

    match record.get("type").and_then(Value::as_str) {
        Some("message_update") => map_message_update(&record),
        Some("message_end") => map_message_end(&record),
        Some("tool_execution_start") => map_tool_start(&record),
        Some("tool_execution_end") => map_tool_end(&record),
        _ => Vec::new(),
    }
}

fn map_message_update(record: &Value) -> Vec<AgentEvent> {
    let Some(update) = record.get("assistantMessageEvent") else {
        return Vec::new();
    };
    let delta = update.get("delta").and_then(Value::as_str);

    match (update.get("type").and_then(Value::as_str), delta) {
        (Some("thinking_delta"), Some(text)) => vec![AgentEvent::Thinking(text.to_string())],
        (Some("text_delta"), Some(text)) => vec![AgentEvent::Text(text.to_string())],
        _ => Vec::new(),
    }
}

fn map_message_end(record: &Value) -> Vec<AgentEvent> {
    let Some(message) = record.get("message") else {
        return Vec::new();
    };
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(usage) = message.get("usage") else {
        return Vec::new();
    };

    let input = usage.get("input").and_then(Value::as_u64);
    let output = usage.get("output").and_then(Value::as_u64);
    match (input, output) {
        (None, None) => Vec::new(),
        (input, output) => vec![AgentEvent::Usage {
            input_tokens: input.unwrap_or(0),
            output_tokens: output.unwrap_or(0),
            // `input` excludes the cached part (pi-ai).
            cache_read_tokens: usage.get("cacheRead").and_then(Value::as_u64).unwrap_or(0),
            cache_creation_tokens: usage.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0),
            cost_usd: None,
            off_context: false,
        }],
    }
}

fn map_tool_start(record: &Value) -> Vec<AgentEvent> {
    let (Some(id), Some(name)) = (
        record.get("toolCallId").and_then(Value::as_str),
        record.get("toolName").and_then(Value::as_str),
    ) else {
        return Vec::new();
    };

    vec![AgentEvent::ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        args: record.get("args").cloned().unwrap_or(Value::Null),
    }]
}

fn map_tool_end(record: &Value) -> Vec<AgentEvent> {
    let Some(id) = record.get("toolCallId").and_then(Value::as_str) else {
        return Vec::new();
    };

    let output = record
        .get("result")
        .and_then(|result| result.get("content"))
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default();

    vec![AgentEvent::ToolResult {
        id: id.to_string(),
        output,
        is_error: record
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_runs_that_started_stay_busy_after_the_prompt_response() {
        let response = |success: bool, disposition: &str| {
            format!(
                r#"{{"type":"response","command":"prompt","success":{success},"data":{{"disposition":"{disposition}"}}}}"#
            )
        };
        assert!(!turn_ends(&response(true, "started")));
        assert!(turn_ends(&response(true, "handled")));
        assert!(turn_ends(&response(false, "started")));
    }

    #[test]
    fn only_default_permission_mode_is_supported() {
        assert_eq!(permission_args(PermissionMode::Default), Some(vec![]));
        assert_eq!(permission_args(PermissionMode::Yolo), None);
        assert_eq!(permission_args(PermissionMode::Plan), None);
    }

    #[test]
    fn rpc_args_append_extra_after_model() {
        assert_eq!(
            rpc_args(Some("x/y"), &["--foo".to_string()]),
            ["--mode", "rpc", "--no-session", "--model", "x/y", "--foo"]
        );
    }

    #[test]
    fn rpc_args_without_model_keep_cli_default() {
        assert_eq!(rpc_args(None, &[]), ["--mode", "rpc", "--no-session"]);
    }

    #[test]
    fn rpc_args_pass_provider_model_pattern() {
        assert_eq!(
            rpc_args(Some("openai/gpt-5.5"), &[]),
            ["--mode", "rpc", "--no-session", "--model", "openai/gpt-5.5"]
        );
    }

    #[test]
    fn blank_model_builder_means_cli_default() {
        assert_eq!(PiAdapter::new().with_model("").model, None);
        let adapter = PiAdapter::new().with_model("strata/qwen4");
        assert_eq!(adapter.model.as_deref(), Some("strata/qwen4"));
    }

    #[test]
    fn text_delta_maps_to_text() {
        let line = r#"{"type":"message_update","usage":{"input":1,"output":1},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hello "}}"#;
        assert_eq!(map_line(line), vec![AgentEvent::Text("Hello ".into())]);
    }

    #[test]
    fn thinking_delta_maps_to_thinking() {
        let line = r#"{"type":"message_update","usage":{"input":1,"output":1},"assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"plan"}}"#;
        assert_eq!(map_line(line), vec![AgentEvent::Thinking("plan".into())]);
    }

    #[test]
    fn text_end_and_toolcall_deltas_are_skipped() {
        let end = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_end","contentIndex":0,"content":"Hello"}}"#;
        let args = r#"{"type":"message_update","assistantMessageEvent":{"type":"toolcall_delta","contentIndex":1,"delta":"{\"cmd\""}}"#;
        assert!(map_line(end).is_empty());
        assert!(map_line(args).is_empty());
    }

    #[test]
    fn tool_execution_start_maps_to_tool_call() {
        let line = r#"{"type":"tool_execution_start","toolCallId":"call_abc","toolName":"bash","args":{"command":"ls -la"}}"#;
        assert_eq!(
            map_line(line),
            vec![AgentEvent::ToolCall {
                id: "call_abc".into(),
                name: "bash".into(),
                args: serde_json::json!({"command": "ls -la"}),
            }]
        );
    }

    #[test]
    fn tool_execution_end_maps_to_tool_result() {
        let line = r#"{"type":"tool_execution_end","toolCallId":"call_abc","toolName":"bash","result":{"content":[{"type":"text","text":"complete "},{"type":"text","text":"output"}],"details":{}},"isError":false,"durationMs":12}"#;
        assert_eq!(
            map_line(line),
            vec![AgentEvent::ToolResult {
                id: "call_abc".into(),
                output: "complete output".into(),
                is_error: false,
            }]
        );
    }

    #[test]
    fn failed_tool_execution_sets_is_error() {
        let line = r#"{"type":"tool_execution_end","toolCallId":"c9","toolName":"bash","result":{"content":[{"type":"text","text":"boom"}],"details":{}},"isError":true}"#;
        assert_eq!(
            map_line(line),
            vec![AgentEvent::ToolResult {
                id: "c9".into(),
                output: "boom".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn assistant_message_end_maps_to_usage() {
        let line = r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"stop","usage":{"input":100,"output":25,"cacheRead":0,"cacheWrite":0,"totalTokens":125}}}"#;
        assert_eq!(
            map_line(line),
            vec![AgentEvent::Usage {
                input_tokens: 100,
                output_tokens: 25,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
                off_context: false,
            }]
        );
    }

    #[test]
    fn cached_prompt_is_part_of_the_context_once() {
        let line = r#"{"type":"message_end","message":{"role":"assistant","usage":{"input":100,"output":25,"cacheRead":900,"cacheWrite":50}}}"#;
        let events = map_line(line);
        assert_eq!(crate::autoclear::context_of(&events[0]), Some(1050));
    }

    #[test]
    fn user_message_end_is_ignored() {
        let line =
            r#"{"type":"message_end","message":{"role":"user","content":"hi","timestamp":1}}"#;
        assert!(map_line(line).is_empty());
    }

    #[test]
    fn lifecycle_records_are_ignored() {
        for line in [
            r#"{"type":"agent_start"}"#,
            r#"{"type":"turn_start"}"#,
            r#"{"type":"agent_settled","aborted":false}"#,
            r#"{"id":"req-1","type":"response","command":"prompt","success":true,"data":{"disposition":"started"}}"#,
        ] {
            assert!(map_line(line).is_empty(), "should ignore {line}");
        }
    }

    #[test]
    fn malformed_lines_are_skipped() {
        assert!(map_line("").is_empty());
        assert!(map_line("not json").is_empty());
        assert!(map_line(r#"{"type":"text_delta""#).is_empty());
        assert!(map_line(r#"{"type":"tool_execution_start"}"#).is_empty());
        assert!(map_line(r#"{"type":"tool_execution_end"}"#).is_empty());
    }

    #[test]
    fn crlf_terminated_line_still_parses() {
        // Callers strip LF; a stray trailing CR must not break parsing.
        let line = "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"ok\"}}\r";
        assert_eq!(map_line(line), vec![AgentEvent::Text("ok".into())]);
    }

    #[test]
    fn unicode_separators_inside_json_strings_are_kept() {
        let line = "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"a\u{2028}b\"}}";
        assert_eq!(map_line(line), vec![AgentEvent::Text("a\u{2028}b".into())]);
    }
}

#[cfg(test)]
mod busy_tests {
    use super::*;
    use futures::StreamExt;
    use std::time::Duration;

    const TEXT: &str = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"hi"}}"#;
    const SETTLED: &str = r#"{"type":"agent_settled","aborted":false}"#;

    #[tokio::test]
    async fn agent_settled_clears_busy_while_the_stream_stays_open() {
        let busy = Arc::new(AtomicBool::new(true));
        let (mut writer, reader) = tokio::io::duplex(4096);
        let mut stream = rpc_stream(BufReader::new(reader), busy.clone());

        writer
            .write_all(format!("{TEXT}\n").as_bytes())
            .await
            .unwrap();
        let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("text yielded");
        assert_eq!(first, Some(AgentEvent::Text("hi".into())));
        assert!(
            busy.load(Ordering::SeqCst),
            "a text delta is not the turn end"
        );

        writer
            .write_all(format!("{SETTLED}\n").as_bytes())
            .await
            .unwrap();
        // The settled record yields nothing; the read happens before the next pending.
        let _ = tokio::time::timeout(Duration::from_millis(300), stream.next()).await;
        assert!(!busy.load(Ordering::SeqCst), "agent_settled ends the turn");
        drop(writer);
    }

    #[tokio::test]
    async fn stream_close_clears_busy() {
        let busy = Arc::new(AtomicBool::new(true));
        let stream = rpc_stream(BufReader::new(&b""[..]), busy.clone());
        let events: Vec<AgentEvent> = stream.collect().await;
        assert!(events.is_empty());
        assert!(!busy.load(Ordering::SeqCst));
    }

    #[test]
    fn turn_end_is_only_agent_settled() {
        assert!(turn_ends(SETTLED));
        assert!(!turn_ends(TEXT));
        assert!(!turn_ends("not json"));
    }
}
