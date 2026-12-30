//! Adapter for the local Strata LLM server (OpenAI-compatible
//! `/v1/chat/completions`, streamed as Server-Sent Events).
//!
//! The SSE parsing is pure (`SseDecoder`) so it can be tested against
//! recorded fixtures without any network access.

use async_trait::async_trait;
use futures::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::adapter::{AgentAdapter, EventStream};
use super::event::AgentEvent;
use crate::config::PermissionMode;

/// Strata is a plain chat endpoint: no tools, so permissions do not apply.
pub fn permission_args(mode: PermissionMode) -> Option<Vec<String>> {
    (mode == PermissionMode::Default).then(Vec::new)
}

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:8080";
pub const DEFAULT_MODEL: &str = "strata";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// Incremental SSE decoder. Accepts raw bytes so chunks may split lines
/// or UTF-8 sequences anywhere; complete lines are only parsed once their
/// terminating `\n` has arrived.
#[derive(Debug, Default)]
pub struct SseDecoder {
    pending: Vec<u8>,
    done: bool,
}

impl SseDecoder {
    /// Feed a chunk of the response body and return the events it completes.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<AgentEvent>, String> {
        self.pending.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.pending.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop(); // '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            events.extend(self.parse_line(&line)?);
        }
        Ok(events)
    }

    /// Flush a trailing line that was not newline-terminated.
    pub fn finish(&mut self) -> Result<Vec<AgentEvent>, String> {
        if self.pending.is_empty() {
            return Ok(Vec::new());
        }
        let mut line = std::mem::take(&mut self.pending);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        self.parse_line(&line)
    }

    /// True once the `[DONE]` sentinel has been seen.
    pub fn is_done(&self) -> bool {
        self.done
    }

    fn parse_line(&mut self, line: &[u8]) -> Result<Vec<AgentEvent>, String> {
        // Only `data:` fields carry payloads; comments and `event:`/`id:` are ignored.
        let Some(rest) = line.strip_prefix(b"data:") else {
            return Ok(Vec::new());
        };
        let payload = std::str::from_utf8(rest)
            .map_err(|e| format!("invalid UTF-8 in SSE data: {e}"))?
            .trim();
        if payload.is_empty() {
            return Ok(Vec::new());
        }
        if payload == "[DONE]" {
            self.done = true;
            return Ok(Vec::new());
        }
        let chunk: Value =
            serde_json::from_str(payload).map_err(|e| format!("invalid SSE JSON payload: {e}"))?;
        events_from_chunk(&chunk)
    }
}

/// Map one parsed `chat.completion.chunk` object to agent events.
/// Order per chunk: Thinking (reasoning_content), Text (content), Usage.
pub fn events_from_chunk(chunk: &Value) -> Result<Vec<AgentEvent>, String> {
    if let Some(error) = chunk.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| error.to_string());
        return Err(format!("strata error: {message}"));
    }

    let mut events = Vec::new();
    for choice in chunk
        .get("choices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(delta) = choice.get("delta") else {
            continue;
        };
        if let Some(thinking) = delta.get("reasoning_content").and_then(Value::as_str)
            && !thinking.is_empty()
        {
            events.push(AgentEvent::Thinking(thinking.to_owned()));
        }
        if let Some(text) = delta.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            events.push(AgentEvent::Text(text.to_owned()));
        }
    }

    if let Some(usage) = chunk.get("usage").filter(|u| u.is_object()) {
        events.push(AgentEvent::Usage {
            input_tokens: usage
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output_tokens: usage
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: None,
            off_context: false,
        });
    }

    Ok(events)
}

/// Request body for a streamed chat completion over `history`.
pub fn build_request_body(model: &str, history: &[ChatMessage]) -> Value {
    json!({
        "model": model,
        "messages": history,
        "stream": true,
        "stream_options": { "include_usage": true },
    })
}

pub struct StrataAdapter {
    pub base_url: String,
    pub model: String,
    history: Vec<ChatMessage>,
    client: reqwest::Client,
    tx: Option<mpsc::UnboundedSender<AgentEvent>>,
    rx: Option<mpsc::UnboundedReceiver<AgentEvent>>,
}

impl StrataAdapter {
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            base_url: base_url.into(),
            model: DEFAULT_MODEL.to_owned(),
            history: Vec::new(),
            client: reqwest::Client::new(),
            tx: Some(tx),
            rx: Some(rx),
        }
    }

    fn endpoint(&self) -> String {
        format!(
            "{}/v1/chat/completions",
            self.base_url.trim_end_matches('/')
        )
    }
}

impl Default for StrataAdapter {
    fn default() -> Self {
        Self::with_base_url(DEFAULT_BASE_URL)
    }
}

/// Run one streamed turn: POST the history, forward every event to `tx`,
/// and return the assistant's visible text for the history.
async fn run_turn(
    client: &reqwest::Client,
    endpoint: &str,
    body: &Value,
    tx: &mpsc::UnboundedSender<AgentEvent>,
) -> Result<String, String> {
    let response = client
        .post(endpoint)
        .json(body)
        .send()
        .await
        .map_err(|e| format!("strata request failed: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("strata returned HTTP {status}"));
    }

    let mut decoder = SseDecoder::default();
    let mut text = String::new();
    let mut body_stream = response.bytes_stream();
    while let Some(chunk) = body_stream.next().await {
        let chunk = chunk.map_err(|e| format!("strata stream failed: {e}"))?;
        for event in decoder.push(&chunk)? {
            forward(event, &mut text, tx);
        }
        if decoder.is_done() {
            break;
        }
    }
    for event in decoder.finish()? {
        forward(event, &mut text, tx);
    }
    Ok(text)
}

fn forward(event: AgentEvent, text: &mut String, tx: &mpsc::UnboundedSender<AgentEvent>) {
    if let AgentEvent::Text(part) = &event {
        text.push_str(part);
    }
    // A dropped receiver means nobody is listening; the turn still completes.
    let _ = tx.send(event);
}

#[async_trait]
impl AgentAdapter for StrataAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        let rx = self
            .rx
            .take()
            .ok_or_else(|| "strata event stream already started".to_owned())?;
        let stream = futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        });
        Ok(Box::pin(stream))
    }

    async fn send(&mut self, message: String) -> Result<(), String> {
        let tx = self
            .tx
            .clone()
            .ok_or_else(|| "strata adapter is stopped".to_owned())?;

        self.history.push(ChatMessage {
            role: "user".to_owned(),
            content: message,
        });
        let body = build_request_body(&self.model, &self.history);
        let endpoint = self.endpoint();

        match run_turn(&self.client, &endpoint, &body, &tx).await {
            Ok(text) => {
                self.history.push(ChatMessage {
                    role: "assistant".to_owned(),
                    content: text,
                });
                Ok(())
            }
            Err(error) => {
                // Keep history consistent with what the server accepted.
                self.history.pop();
                Err(error)
            }
        }
    }

    async fn stop(&mut self) -> Result<(), String> {
        // Dropping the last sender closes the event stream once drained.
        self.tx = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = concat!(
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"Pienso \"},\"finish_reason\":null}]}\n",
        "\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"en hola.\"},\"finish_reason\":null}]}\n",
        "\n",
        ": keep-alive comment\n",
        "\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hola\"},\"finish_reason\":null}]}\n",
        "\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\" mundo\"},\"finish_reason\":null}]}\n",
        "\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n",
        "\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":7,\"total_tokens\":19}}\n",
        "\n",
        "data: [DONE]\n",
        "\n",
    );

    fn expected_events() -> Vec<AgentEvent> {
        vec![
            AgentEvent::Thinking("Pienso ".into()),
            AgentEvent::Thinking("en hola.".into()),
            AgentEvent::Text("Hola".into()),
            AgentEvent::Text(" mundo".into()),
            AgentEvent::Usage {
                input_tokens: 12,
                output_tokens: 7,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
                off_context: false,
            },
        ]
    }

    fn decode_all(chunks: &[&[u8]]) -> Result<Vec<AgentEvent>, String> {
        let mut decoder = SseDecoder::default();
        let mut events = Vec::new();
        for chunk in chunks {
            events.extend(decoder.push(chunk)?);
        }
        events.extend(decoder.finish()?);
        Ok(events)
    }

    #[test]
    fn fixture_maps_thinking_text_and_usage() {
        let events = decode_all(&[FIXTURE.as_bytes()]).expect("decode");
        assert_eq!(events, expected_events());
    }

    #[test]
    fn fixture_split_at_every_byte_offset_gives_same_events() {
        let bytes = FIXTURE.as_bytes();
        for split in 0..=bytes.len() {
            let (head, tail) = bytes.split_at(split);
            let events =
                decode_all(&[head, tail]).unwrap_or_else(|e| panic!("split {split} failed: {e}"));
            assert_eq!(events, expected_events(), "split at {split}");
        }
    }

    #[test]
    fn byte_by_byte_feed_handles_multibyte_utf8() {
        let line = "data: {\"choices\":[{\"delta\":{\"content\":\"ñandú ✓ 日本\"}}]}\n";
        let bytes = line.as_bytes();
        let chunks: Vec<&[u8]> = bytes.chunks(1).collect();
        let events = decode_all(&chunks).expect("decode");
        assert_eq!(events, vec![AgentEvent::Text("ñandú ✓ 日本".into())]);
    }

    #[test]
    fn crlf_line_endings_are_accepted() {
        let text =
            "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n";
        let events = decode_all(&[text.as_bytes()]).expect("decode");
        assert_eq!(events, vec![AgentEvent::Text("a".into())]);
    }

    #[test]
    fn trailing_line_without_newline_is_flushed_by_finish() {
        let mut decoder = SseDecoder::default();
        let first = decoder
            .push(b"data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}")
            .expect("push");
        assert!(first.is_empty(), "line not terminated yet");
        let last = decoder.finish().expect("finish");
        assert_eq!(last, vec![AgentEvent::Text("x".into())]);
    }

    #[test]
    fn done_sentinel_sets_done_flag() {
        let mut decoder = SseDecoder::default();
        assert!(!decoder.is_done());
        decoder.push(b"data: [DONE]\n\n").expect("push");
        assert!(decoder.is_done());
    }

    #[test]
    fn empty_deltas_and_usage_without_counts_are_handled() {
        let text = "data: {\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning_content\":null}}]}\n\
                    data: {\"choices\":[],\"usage\":{}}\n";
        let events = decode_all(&[text.as_bytes()]).expect("decode");
        assert_eq!(
            events,
            vec![AgentEvent::Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
                off_context: false,
            }]
        );
    }

    #[test]
    fn error_payload_becomes_err() {
        let text = "data: {\"error\":{\"message\":\"model not loaded\"}}\n";
        let err = decode_all(&[text.as_bytes()]).expect_err("should fail");
        assert!(err.contains("model not loaded"), "got: {err}");
    }

    #[test]
    fn invalid_json_becomes_err() {
        let err = decode_all(&[b"data: {not json}\n"]).expect_err("should fail");
        assert!(err.contains("invalid SSE JSON"), "got: {err}");
    }

    #[test]
    fn request_body_streams_full_history_in_order() {
        let history = vec![
            ChatMessage {
                role: "user".into(),
                content: "hola".into(),
            },
            ChatMessage {
                role: "assistant".into(),
                content: "buenas".into(),
            },
            ChatMessage {
                role: "user".into(),
                content: "y ahora?".into(),
            },
        ];
        let body = build_request_body("strata", &history);
        assert_eq!(body["model"], "strata");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        let messages = body["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[2]["content"], "y ahora?");
    }

    #[test]
    fn endpoint_joins_base_url_without_double_slash() {
        let adapter = StrataAdapter::with_base_url("http://127.0.0.1:8080/");
        assert_eq!(
            adapter.endpoint(),
            "http://127.0.0.1:8080/v1/chat/completions"
        );
        assert_eq!(
            StrataAdapter::default().endpoint(),
            "http://127.0.0.1:8080/v1/chat/completions"
        );
    }

    #[tokio::test]
    async fn start_twice_is_an_error() {
        let mut adapter = StrataAdapter::default();
        assert!(adapter.start().await.is_ok());
        assert!(adapter.start().await.is_err());
    }

    /// Serves one HTTP request with `body` as `text/event-stream`. Returns the
    /// base URL and the raw request text (head + body) it received.
    async fn spawn_sse_mock(
        body: &'static str,
    ) -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (request_tx, request_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if buf.len() >= head_end + 4 + len {
                        break;
                    }
                }
            }
            let _ = request_tx.send(String::from_utf8_lossy(&buf).into_owned());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });
        (format!("http://{addr}"), request_rx)
    }

    #[tokio::test]
    async fn run_turn_streams_sse_events_from_server() {
        let (base, request_rx) = spawn_sse_mock(FIXTURE).await;
        let adapter = StrataAdapter::with_base_url(base);
        let body = build_request_body(
            &adapter.model,
            &[ChatMessage {
                role: "user".into(),
                content: "hola".into(),
            }],
        );
        let endpoint = adapter.endpoint();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let text = run_turn(&adapter.client, &endpoint, &body, &tx)
            .await
            .expect("run_turn");
        drop(tx);

        assert_eq!(text, "Hola mundo");
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        assert_eq!(events, expected_events());

        let request = request_rx.await.expect("request captured");
        assert!(
            request.starts_with("POST /v1/chat/completions "),
            "{request}"
        );
        assert!(request.contains("\"stream\":true"), "{request}");
        assert!(request.contains("\"content\":\"hola\""), "{request}");
    }

    #[tokio::test]
    async fn send_after_stop_fails_without_network() {
        let mut adapter = StrataAdapter::with_base_url("http://127.0.0.1:1");
        adapter.stop().await.expect("stop");
        assert!(adapter.send("hola".into()).await.is_err());
    }
}
