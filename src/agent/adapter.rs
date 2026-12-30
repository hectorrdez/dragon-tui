use std::pin::Pin;

use async_trait::async_trait;
use futures::stream::Stream;

use super::event::AgentEvent;

/// Error text of `send` while the previous turn is still alive. The interaction
/// layer queues the message and retries instead of surfacing it.
pub const TURN_BUSY: &str = "previous turn still running; call stop() first";

pub type EventStream = Pin<Box<dyn Stream<Item = AgentEvent> + Send>>;

#[async_trait]
pub trait AgentAdapter: Send {
    async fn start(&mut self) -> Result<EventStream, String>;
    async fn send(&mut self, message: String) -> Result<(), String>;
    async fn stop(&mut self) -> Result<(), String>;
    /// True while the adapter is running a turn. Adapters that cannot tell
    /// keep the default (idle).
    fn is_busy(&mut self) -> bool {
        false
    }
}

#[cfg(test)]
pub struct FakeAdapter {
    events: Vec<AgentEvent>,
}

#[cfg(test)]
impl FakeAdapter {
    pub fn new(events: Vec<AgentEvent>) -> Self {
        Self { events }
    }
}

#[cfg(test)]
#[async_trait]
impl AgentAdapter for FakeAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        Ok(Box::pin(futures::stream::iter(self.events.clone())))
    }

    async fn send(&mut self, _message: String) -> Result<(), String> {
        Ok(())
    }

    async fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    #[tokio::test]
    async fn fake_adapter_emits_events_in_order() {
        let events = vec![
            AgentEvent::Thinking("plan".into()),
            AgentEvent::Text("hi".into()),
            AgentEvent::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                args: serde_json::json!({}),
            },
            AgentEvent::ToolResult {
                id: "c1".into(),
                output: "done".into(),
                is_error: false,
            },
            AgentEvent::Usage {
                input_tokens: 3,
                output_tokens: 4,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: None,
                off_context: false,
            },
            AgentEvent::SubagentSpawn {
                id: "s1".into(),
                parent_id: None,
                name: "worker".into(),
            },
        ];

        let mut adapter = FakeAdapter::new(events.clone());
        let mut stream = adapter.start().await.expect("stream");
        let mut expected = events.iter().peekable();
        while let Some(event) = stream.next().await {
            let want = expected.next().expect("no extra events");
            assert_eq!(&event, want);
        }
        assert!(expected.peek().is_none(), "all events emitted");
    }
}
