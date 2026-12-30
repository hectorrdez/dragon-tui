//! Adapter for `opencode serve` (HTTP + SSE).
//!
//! Endpoints used (from `GET /doc` of opencode 1.19.4):
//! - `POST /session` creates a session (returns JSON with `id`).
//! - `POST /session/{id}/prompt_async` sends a user message without blocking.
//! - `GET /event` is an SSE stream of every event; we keep those whose
//!   `properties.sessionID` matches our session.
//! - `POST /session/{id}/abort` aborts the running turn.
//!
//! Start the server with `opencode serve --port 4096 --hostname 127.0.0.1`.
//!
//! Findings about `agy` (Antigravity CLI, `agy --help`), not implemented here:
//! - Headless: `-p/--print` (alias `--prompt`) runs one prompt and exits;
//!   `--output-format stream-json` plus `--input-format stream-json` gives an
//!   NDJSON turn-by-turn protocol on stdin/stdout.
//! - Resume: `--conversation <id>` / `-r`; `-c` continues the latest session.
//!   `--model`, `--agent`, `--mode`
//!   (accept-edits|auto|plan) and `--dangerously-skip-permissions` exist.
//! - `agy acp` starts an Agent Client Protocol stdio server, which is probably
//!   the cleanest integration path. Its message shapes are not verified yet.
//!
//! Doubts about this adapter:
//! - Text, reasoning and tool events are emitted once, when the part is
//!   finished (or on the first tool update). The `message.part.updated` events
//!   carry cumulative snapshots, so emitting each one would duplicate text.
//! - `output_tokens` is `tokens.output` only. Reasoning tokens are not added.
//! - The stream ends on `session.idle` or `session.error` for our session.
//! - SSE frames are split on `\n\n` only. CRLF framing is not handled.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use serde_json::{Value, json};
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::UnboundedReceiverStream;

use super::adapter::{AgentAdapter, EventStream};
use super::event::{AgentEvent, questions_from_args};
use crate::config::PermissionMode;

/// The adapter talks to an already running `opencode serve`, so launch flags
/// never reach it. `opencode run --auto` exists but is not usable here: gap,
/// permissions are configured in the server's own config.
pub fn permission_args(mode: PermissionMode) -> Option<Vec<String>> {
    (mode == PermissionMode::Default).then(Vec::new)
}

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:4096";

pub struct OpencodeAdapter {
    base_url: String,
    client: reqwest::Client,
    session_id: Option<String>,
    model: Option<(String, String)>,
    reader: Option<JoinHandle<()>>,
    /// Set by `send`, cleared by the reader on the turn end (`session.idle` or
    /// `session.error` of our session) or when the stream closes.
    busy: Arc<AtomicBool>,
}

/// Reads SSE frames of the event stream into events for `session` until the turn
/// ends (or the receiver or the stream goes away), then clears `busy`.
async fn pump_turn<S, T, E>(
    mut bytes: Pin<Box<S>>,
    session: &str,
    tx: &UnboundedSender<AgentEvent>,
    busy: &AtomicBool,
) where
    S: Stream<Item = Result<T, E>>,
    T: AsRef<[u8]>,
{
    let mut buf: Vec<u8> = Vec::new();
    'frames: while let Some(Ok(chunk)) = bytes.next().await {
        buf.extend_from_slice(chunk.as_ref());
        for frame in take_sse_frames(&mut buf) {
            let Ok(value) = serde_json::from_str::<Value>(&frame) else {
                continue;
            };
            for event in map_event(&value, session) {
                if tx.send(event).is_err() {
                    break 'frames;
                }
            }
            if is_session_end(&value, session) {
                break 'frames;
            }
        }
    }
    busy.store(false, Ordering::SeqCst);
}

impl OpencodeAdapter {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            client: reqwest::Client::new(),
            session_id: None,
            model: None,
            reader: None,
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Model in `provider/model` form, e.g. `anthropic/claude-sonnet-4`.
    pub fn with_model(
        mut self,
        provider_id: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Self {
        self.model = Some((provider_id.into(), model_id.into()));
        self
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn session(&self) -> Result<&str, String> {
        self.session_id
            .as_deref()
            .ok_or_else(|| "opencode: no session, call start() first".to_string())
    }

    async fn create_session(&self) -> Result<String, String> {
        let resp = self
            .client
            .post(self.url("/session"))
            .json(&json!({}))
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        body["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "opencode: session response has no id".to_string())
    }
}

#[async_trait]
impl AgentAdapter for OpencodeAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        if self.session_id.is_none() {
            self.session_id = Some(self.create_session().await?);
        }
        let session = self.session()?.to_string();

        // Open the event stream before returning so no event is missed after send().
        let resp = self
            .client
            .get(self.url("/event"))
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;

        let (tx, rx) = mpsc::unbounded_channel();
        let busy = self.busy.clone();
        let handle = tokio::spawn(async move {
            pump_turn(Box::pin(resp.bytes_stream()), &session, &tx, &busy).await;
        });

        if let Some(old) = self.reader.replace(handle) {
            old.abort();
        }
        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }

    async fn send(&mut self, message: String) -> Result<(), String> {
        let session = self.session()?.to_string();
        let mut body = json!({ "parts": [{ "type": "text", "text": message }] });
        if let Some((provider, model)) = &self.model {
            body["model"] = json!({ "providerID": provider, "modelID": model });
        }
        // Set before the request: the turn can end before the response arrives.
        self.busy.store(true, Ordering::SeqCst);
        let posted = self
            .client
            .post(self.url(&format!("/session/{session}/prompt_async")))
            .json(&body)
            .send()
            .await
            .and_then(|r| r.error_for_status());
        match posted {
            Ok(_) => Ok(()),
            Err(e) => {
                self.busy.store(false, Ordering::SeqCst);
                Err(e.to_string())
            }
        }
    }

    fn is_busy(&mut self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    async fn stop(&mut self) -> Result<(), String> {
        self.busy.store(false, Ordering::SeqCst);
        if let Some(handle) = self.reader.take() {
            handle.abort();
        }
        if let Some(session) = self.session_id.clone() {
            self.client
                .post(self.url(&format!("/session/{session}/abort")))
                .send()
                .await
                .map_err(|e| e.to_string())?
                .error_for_status()
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// Session id an event belongs to, from `properties.sessionID` or the part.
fn event_session(event: &Value) -> Option<&str> {
    event["properties"]["sessionID"]
        .as_str()
        .or_else(|| event["properties"]["part"]["sessionID"].as_str())
}

/// True when the event ends the turn for `session_id`.
pub fn is_session_end(event: &Value, session_id: &str) -> bool {
    matches!(
        event["type"].as_str(),
        Some("session.idle" | "session.error")
    ) && event_session(event) == Some(session_id)
}

/// Pure mapping of one SSE event payload to zero or more `AgentEvent`s.
/// Events for other sessions, or of unsupported types, yield nothing.
pub fn map_event(event: &Value, session_id: &str) -> Vec<AgentEvent> {
    if event["type"].as_str() != Some("message.part.updated")
        || event_session(event) != Some(session_id)
    {
        return Vec::new();
    }
    let part = &event["properties"]["part"];
    match part["type"].as_str() {
        Some("text") => {
            if part["ignored"].as_bool() == Some(true) || !is_finished(part) {
                return Vec::new();
            }
            vec![AgentEvent::Text(str_field(part, "text"))]
        }
        Some("reasoning") => {
            let text = str_field(part, "text");
            if !is_finished(part) || text.trim().is_empty() {
                return Vec::new();
            }
            vec![AgentEvent::Thinking(text)]
        }
        Some("tool") => map_tool_part(part),
        Some("step-finish") => {
            let tokens = &part["tokens"];
            vec![AgentEvent::Usage {
                input_tokens: tokens["input"].as_u64().unwrap_or(0),
                output_tokens: tokens["output"].as_u64().unwrap_or(0),
                // `tokens.input` excludes the cached part.
                cache_read_tokens: tokens["cache"]["read"].as_u64().unwrap_or(0),
                cache_creation_tokens: tokens["cache"]["write"].as_u64().unwrap_or(0),
                cost_usd: None,
                off_context: false,
            }]
        }
        _ => Vec::new(),
    }
}

fn map_tool_part(part: &Value) -> Vec<AgentEvent> {
    let id = str_field(part, "callID");
    let state = &part["state"];
    match state["status"].as_str() {
        Some("running") => {
            let name = str_field(part, "tool");
            let args = state["input"].clone();
            // opencode's `question` tool: { questions: [{ question, header, options, multiple }] }.
            // Defensive mapping verified against a fixture only, not a live server.
            let questions = if name == "question" {
                questions_from_args(&id, &args)
            } else {
                Vec::new()
            };
            let mut events = vec![AgentEvent::ToolCall { id, name, args }];
            events.extend(questions);
            events
        }
        Some("completed") => vec![AgentEvent::ToolResult {
            id,
            output: str_field(state, "output"),
            is_error: false,
        }],
        Some("error") => vec![AgentEvent::ToolResult {
            id,
            output: str_field(state, "error"),
            is_error: true,
        }],
        _ => Vec::new(),
    }
}

/// A text or reasoning part is final when its `time.end` is set. Parts without
/// any `time` field are treated as final too.
fn is_finished(part: &Value) -> bool {
    part["time"]["end"].is_number() || part["time"].is_null()
}

fn str_field(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

/// Remove complete SSE frames (terminated by a blank line) from `buf` and
/// return the joined `data:` payload of each. Incomplete trailing bytes stay.
pub fn take_sse_frames(buf: &mut Vec<u8>) -> Vec<String> {
    let mut frames = Vec::new();
    while let Some(pos) = buf.windows(2).position(|w| w == b"\n\n") {
        let raw: Vec<u8> = buf.drain(..pos + 2).collect();
        let text = String::from_utf8_lossy(&raw);
        let data: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|d| d.strip_prefix(' ').unwrap_or(d))
            .collect();
        if !data.is_empty() {
            frames.push(data.join("\n"));
        }
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    const SES: &str = "ses_1";

    fn part_event(part: Value) -> Value {
        json!({
            "id": "evt_1",
            "type": "message.part.updated",
            "properties": { "sessionID": SES, "part": part, "time": 1 }
        })
    }

    #[test]
    fn finished_text_maps_to_text() {
        let ev = part_event(json!({
            "id": "prt_1", "sessionID": SES, "messageID": "msg_1",
            "type": "text", "text": "hola",
            "time": { "start": 1, "end": 2 }
        }));
        assert_eq!(map_event(&ev, SES), vec![AgentEvent::Text("hola".into())]);
    }

    #[test]
    fn streaming_text_without_end_is_skipped() {
        let ev = part_event(json!({
            "id": "prt_1", "sessionID": SES, "messageID": "msg_1",
            "type": "text", "text": "ho",
            "time": { "start": 1 }
        }));
        assert!(map_event(&ev, SES).is_empty());
    }

    #[test]
    fn ignored_text_is_skipped() {
        let ev = part_event(json!({
            "id": "prt_1", "sessionID": SES, "messageID": "msg_1",
            "type": "text", "text": "x", "ignored": true
        }));
        assert!(map_event(&ev, SES).is_empty());
    }

    #[test]
    fn finished_reasoning_maps_to_thinking() {
        let ev = part_event(json!({
            "id": "prt_2", "sessionID": SES, "messageID": "msg_1",
            "type": "reasoning", "text": "plan",
            "time": { "start": 1, "end": 3 }
        }));
        assert_eq!(
            map_event(&ev, SES),
            vec![AgentEvent::Thinking("plan".into())]
        );
    }

    #[test]
    fn blank_reasoning_is_skipped() {
        let ev = part_event(json!({
            "id": "prt_9", "sessionID": SES, "messageID": "msg_1",
            "type": "reasoning", "text": "   ",
            "time": { "start": 1, "end": 3 }
        }));
        assert!(map_event(&ev, SES).is_empty());
    }

    #[test]
    fn running_tool_maps_to_tool_call() {
        let ev = part_event(json!({
            "id": "prt_3", "sessionID": SES, "messageID": "msg_1",
            "type": "tool", "callID": "call_1", "tool": "bash",
            "state": { "status": "running", "input": { "command": "ls" }, "time": { "start": 1 } }
        }));
        assert_eq!(
            map_event(&ev, SES),
            vec![AgentEvent::ToolCall {
                id: "call_1".into(),
                name: "bash".into(),
                args: json!({ "command": "ls" }),
            }]
        );
    }

    #[test]
    fn completed_tool_maps_to_result() {
        let ev = part_event(json!({
            "id": "prt_3", "sessionID": SES, "messageID": "msg_1",
            "type": "tool", "callID": "call_1", "tool": "bash",
            "state": {
                "status": "completed", "input": {}, "output": "a.txt",
                "title": "ls", "metadata": {},
                "time": { "start": 1, "end": 2 }
            }
        }));
        assert_eq!(
            map_event(&ev, SES),
            vec![AgentEvent::ToolResult {
                id: "call_1".into(),
                output: "a.txt".into(),
                is_error: false,
            }]
        );
    }

    #[test]
    fn errored_tool_maps_to_error_result() {
        let ev = part_event(json!({
            "id": "prt_3", "sessionID": SES, "messageID": "msg_1",
            "type": "tool", "callID": "call_2", "tool": "bash",
            "state": {
                "status": "error", "input": {}, "error": "exit 1",
                "time": { "start": 1, "end": 2 }
            }
        }));
        assert_eq!(
            map_event(&ev, SES),
            vec![AgentEvent::ToolResult {
                id: "call_2".into(),
                output: "exit 1".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn pending_tool_is_skipped() {
        let ev = part_event(json!({
            "id": "prt_3", "sessionID": SES, "messageID": "msg_1",
            "type": "tool", "callID": "call_3", "tool": "bash",
            "state": { "status": "pending", "input": {}, "raw": "" }
        }));
        assert!(map_event(&ev, SES).is_empty());
    }

    #[test]
    fn step_finish_maps_to_usage() {
        let ev = part_event(json!({
            "id": "prt_4", "sessionID": SES, "messageID": "msg_1",
            "type": "step-finish", "reason": "stop", "cost": 0.0,
            "tokens": { "total": 15, "input": 10, "output": 5, "reasoning": 0,
                        "cache": { "read": 0, "write": 0 } }
        }));
        assert_eq!(
            map_event(&ev, SES),
            vec![AgentEvent::Usage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
                off_context: false,
            }]
        );
    }

    #[test]
    fn step_finish_cache_tokens_are_part_of_the_context_once() {
        let ev = part_event(json!({
            "sessionID": SES, "type": "step-finish",
            "tokens": { "total": 56069, "input": 110, "output": 237, "reasoning": 76,
                        "cache": { "read": 55646, "write": 0 } }
        }));
        let events = map_event(&ev, SES);
        assert_eq!(crate::autoclear::context_of(&events[0]), Some(55756));
    }

    #[test]
    fn other_session_is_ignored() {
        let ev = json!({
            "id": "evt_9", "type": "message.part.updated",
            "properties": { "sessionID": "ses_other", "part": {
                "id": "prt_1", "sessionID": "ses_other", "messageID": "msg_1",
                "type": "text", "text": "no", "time": { "start": 1, "end": 2 }
            }, "time": 1 }
        });
        assert!(map_event(&ev, SES).is_empty());
    }

    #[test]
    fn unknown_event_type_is_ignored() {
        let ev = json!({ "id": "evt_2", "type": "server.connected", "properties": {} });
        assert!(map_event(&ev, SES).is_empty());
    }

    #[test]
    fn session_idle_ends_turn_only_for_own_session() {
        let idle = json!({ "type": "session.idle", "properties": { "sessionID": SES } });
        let other = json!({ "type": "session.idle", "properties": { "sessionID": "ses_x" } });
        assert!(is_session_end(&idle, SES));
        assert!(!is_session_end(&other, SES));
    }

    #[test]
    fn sse_frames_split_across_chunks() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"data: {\"a\":1}\n\nda");
        assert_eq!(take_sse_frames(&mut buf), vec!["{\"a\":1}".to_string()]);
        buf.extend_from_slice(b"ta: {\"b\":2}\n\n");
        assert_eq!(take_sse_frames(&mut buf), vec!["{\"b\":2}".to_string()]);
        assert!(buf.is_empty());
    }

    #[test]
    fn sse_frame_without_data_is_dropped() {
        let mut buf = b": keepalive\n\n".to_vec();
        assert!(take_sse_frames(&mut buf).is_empty());
        assert!(buf.is_empty());
    }

    #[test]
    fn question_tool_maps_to_question_events() {
        let ev = part_event(json!({
            "type": "tool", "callID": "call_q", "tool": "question",
            "state": { "status": "running", "input": { "questions": [
                { "question": "Cual?", "header": "Pick", "multiple": true,
                  "options": [ { "label": "A", "description": "a" } ] }
            ] } }
        }));
        let events = map_event(&ev, SES);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[1],
            AgentEvent::Question { id, multi_select: true, .. } if id == "call_q-0"
        ));
    }
}

#[cfg(test)]
mod busy_tests {
    use super::*;
    use std::time::Duration;

    const SES: &str = "ses_1";

    fn frame(value: Value) -> Result<Vec<u8>, ()> {
        Ok(format!("data: {value}\n\n").into_bytes())
    }

    fn idle(session: &str) -> Value {
        json!({ "type": "session.idle", "properties": { "sessionID": session } })
    }

    fn text(session: &str) -> Value {
        json!({
            "type": "message.part.updated",
            "properties": { "part": { "sessionID": session, "type": "text", "text": "hi" } }
        })
    }

    #[tokio::test]
    async fn own_session_idle_clears_busy() {
        let busy = AtomicBool::new(true);
        let (tx, _rx) = mpsc::unbounded_channel();
        let frames = futures::stream::iter(vec![frame(text(SES)), frame(idle(SES))]);
        // Returns on the idle frame, so the stream never has to end.
        pump_turn(
            Box::pin(frames.chain(futures::stream::pending())),
            SES,
            &tx,
            &busy,
        )
        .await;
        assert!(!busy.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn other_session_idle_does_not_clear_busy() {
        let busy = AtomicBool::new(true);
        let (tx, _rx) = mpsc::unbounded_channel();
        let frames = futures::stream::iter(vec![frame(idle("ses_other"))]);
        let pumped = pump_turn(
            Box::pin(frames.chain(futures::stream::pending())),
            SES,
            &tx,
            &busy,
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), pumped).await;
        assert!(busy.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn own_session_error_clears_busy() {
        let busy = AtomicBool::new(true);
        let (tx, _rx) = mpsc::unbounded_channel();
        let error = json!({ "type": "session.error", "properties": { "sessionID": SES } });
        let frames = futures::stream::iter(vec![frame(error)]);
        pump_turn(
            Box::pin(frames.chain(futures::stream::pending())),
            SES,
            &tx,
            &busy,
        )
        .await;
        assert!(!busy.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn stream_close_clears_busy() {
        let busy = AtomicBool::new(true);
        let (tx, _rx) = mpsc::unbounded_channel();
        let frames = futures::stream::iter(vec![frame(text(SES))]);
        pump_turn(Box::pin(frames), SES, &tx, &busy).await;
        assert!(!busy.load(Ordering::SeqCst));
    }
}
