//! Message queue of the normal chat and of the conversation bound as
//! orchestrator (feature 071). Enrage sessions use the same `MessageQueue`
//! through `Interact`.
//!
//! Delivery: a user message is queued, then `pump_queue` hands the next ready
//! one to the hub. The hub answers asynchronously: `LiveMsg::Sent` confirms it,
//! a busy error puts it back (still "en cola") and pauses the retries.

use super::{App, ChatMessage, Role};
use crate::agent::adapter::TURN_BUSY;
use crate::blocks::Block;
use crate::queue::{self, QueueItem, QueueMode, UserLine};
use crate::session::store::SessionMeta;

impl UserLine for ChatMessage {
    fn user_text(&self) -> Option<&str> {
        match (self.role, self.blocks.as_slice()) {
            (Role::User, [Block::Text(text)]) => Some(text),
            _ => None,
        }
    }

    fn set_user_text(&mut self, text: String) {
        self.blocks = vec![Block::Text(text)];
    }
}

impl App {
    fn queue_cap(&self) -> usize {
        self.interact.chat_cfg.queue_cap()
    }

    fn meta_of(&self, id: &str) -> Option<SessionMeta> {
        self.conversations.iter().find(|c| c.id == id).cloned()
    }

    /// Saves the queue of `id` next to its session (empty = file removed).
    fn save_queue(&mut self, id: &str) {
        let queue = self
            .queues
            .get(id)
            .map(queue::MessageQueue::without_silent)
            .unwrap_or_default();
        if let Err(err) = self.store().save_queue(id, &queue) {
            self.notice = Some(format!("no se pudo guardar la cola: {err}"));
        }
    }

    /// True when the queue of `id` cannot take another message (queue mode only).
    pub(super) fn queue_blocks_send(&mut self, id: &str) -> bool {
        if self.interact.chat_cfg.queue_mode == QueueMode::Direct {
            return false;
        }
        let cap = self.queue_cap();
        if self.queues.entry(id, cap).is_full() {
            self.notice = Some(format!("cola llena ({cap} mensajes)"));
            return true;
        }
        false
    }

    /// Shows `text` in the chat of `meta` as a user message and sends it to its
    /// agent: at once in "enviar directo", else through the queue.
    pub(super) fn submit_text(&mut self, meta: &SessionMeta, text: String) {
        self.scroll = 0;
        if self.interact.chat_cfg.queue_mode == QueueMode::Direct {
            self.chat_mut(&meta.id)
                .push(ChatMessage::new(Role::User, text.clone()));
            self.dispatch_text(meta, text);
            return;
        }
        let cap = self.queue_cap();
        if let Err(err) = self.queues.entry(&meta.id, cap).push(&text, false) {
            self.notice = Some(err.to_string());
            return;
        }
        self.closed.remove(&meta.id);
        self.chat_mut(&meta.id)
            .push(ChatMessage::new(Role::User, queue::marked(&text)));
        self.save_queue(&meta.id);
        self.pump_queue(&meta.id);
    }

    /// Queues messages the app itself sends to the orchestrator conversation.
    /// Returns what did not fit.
    pub(super) fn queue_silent(&mut self, id: &str, texts: Vec<String>) -> Vec<String> {
        let cap = self.queue_cap();
        let mut rest = texts.into_iter();
        while let Some(text) = rest.next() {
            if self.queues.entry(id, cap).push(&text, true).is_err() {
                let mut left = vec![text];
                left.extend(rest);
                return left;
            }
        }
        Vec::new()
    }

    /// Delivers the next ready queued message of every conversation.
    pub(super) fn pump_queues(&mut self) {
        for id in self.queues.pending_ids() {
            self.pump_queue(&id);
        }
    }

    fn pump_queue(&mut self, id: &str) {
        if self.closed.contains(id) || !self.queues.is_open(id) {
            return;
        }
        let Some(meta) = self.meta_of(id) else {
            return;
        };
        let auto = self.interact.chat_cfg.queue_send.is_auto();
        let Some(item) = self.queues.get_mut(id).and_then(|q| q.begin_send(auto)) else {
            return;
        };
        if !item.silent {
            queue::clear_mark(self.chat_mut(id), &item.text);
        }
        if !self.dispatch_text(&meta, item.text.clone()) {
            self.drop_inflight(id);
        }
    }

    /// The in-flight message failed for good: it is lost, the rest stays.
    fn drop_inflight(&mut self, id: &str) {
        let Some(item) = self.queues.get_mut(id).and_then(|q| q.drop_inflight()) else {
            return;
        };
        if !item.silent {
            let chat = self.chat_mut(id);
            queue::show_mark(chat, &item.text);
            queue::remove_marked(chat, &item.text);
        }
        self.save_queue(id);
    }

    /// The adapter took the in-flight message.
    pub(super) fn on_queue_sent(&mut self, id: &str) {
        if self
            .queues
            .get_mut(id)
            .and_then(|q| q.confirm_inflight())
            .is_some()
        {
            self.save_queue(id);
        }
    }

    /// An adapter error. Returns true when it was only "busy" for a queued
    /// message: it stays queued and is retried later.
    pub(super) fn on_queue_error(&mut self, id: &str, err: &str) -> bool {
        let inflight = self.queues.get(id).is_some_and(|q| q.in_flight().is_some());
        if !inflight {
            return false;
        }
        if err == TURN_BUSY {
            if let Some(item) = self.queues.get_mut(id).and_then(|q| q.fail_inflight())
                && !item.silent
            {
                queue::show_mark(self.chat_mut(id), &item.text);
            }
            self.queues.hold(id);
            return true;
        }
        self.drop_inflight(id);
        false
    }

    /// The adapter of `id` was stopped: what was in flight waits again.
    pub(super) fn reset_queue_inflight(&mut self, id: &str) {
        let items: Vec<QueueItem> = self
            .queues
            .get_mut(id)
            .map(|q| {
                let sent: Vec<QueueItem> = q
                    .items()
                    .iter()
                    .filter(|i| i.state == queue::ItemState::Enviando)
                    .cloned()
                    .collect();
                q.reset_inflight();
                sent
            })
            .unwrap_or_default();
        for item in items.iter().filter(|i| !i.silent) {
            queue::show_mark(self.chat_mut(id), &item.text);
        }
    }

    /// Loads the queues saved with the stored sessions and shows their messages
    /// in the chat, marked "en cola".
    pub(super) fn load_saved_queues(&mut self) {
        let cap = self.queue_cap();
        for meta in self.conversations.clone() {
            let Some(saved) = self.store().load_queue(&meta.id, cap) else {
                continue;
            };
            self.ensure_agent(&meta);
            for item in saved.items() {
                self.chat_mut(&meta.id)
                    .push(ChatMessage::new(Role::User, queue::marked(&item.text)));
            }
            self.queues.insert(&meta.id, saved);
        }
    }

    /// Queued messages of conversation `id`, for the management UI (feature 072).
    #[allow(dead_code)] // API for feature 072
    pub fn queue_items(&self, id: &str) -> Vec<QueueItem> {
        self.queues
            .get(id)
            .map_or_else(Vec::new, |q| q.items().to_vec())
    }

    /// Replaces the text of a waiting message, also in the chat.
    #[allow(dead_code)] // API for feature 072
    pub fn queue_edit(&mut self, id: &str, item: u64, text: &str) -> bool {
        let Some(old) = self.queues.get(id).and_then(|q| q.get(item)).cloned() else {
            return false;
        };
        if !self.queues.get_mut(id).is_some_and(|q| q.edit(item, text)) {
            return false;
        }
        if !old.silent {
            queue::rewrite_marked(self.chat_mut(id), &old.text, text);
        }
        self.save_queue(id);
        true
    }

    /// Removes a waiting message from the queue and the chat.
    #[allow(dead_code)] // API for feature 072
    pub fn queue_remove(&mut self, id: &str, item: u64) -> bool {
        let Some(removed) = self.queues.get_mut(id).and_then(|q| q.remove(item)) else {
            return false;
        };
        if !removed.silent {
            queue::remove_marked(self.chat_mut(id), &removed.text);
        }
        self.save_queue(id);
        true
    }

    /// Moves a waiting message `delta` places (negative = earlier).
    #[allow(dead_code)] // API for feature 072
    pub fn queue_move(&mut self, id: &str, item: u64, delta: isize) -> bool {
        let moved = self
            .queues
            .get_mut(id)
            .is_some_and(|q| q.move_by(item, delta));
        if moved {
            self.save_queue(id);
        }
        moved
    }

    /// Drops every waiting message of `id`; returns how many.
    #[allow(dead_code)] // API for feature 072
    pub fn queue_clear(&mut self, id: &str) -> usize {
        let gone = self
            .queues
            .get_mut(id)
            .map(|q| q.clear())
            .unwrap_or_default();
        for item in gone.iter().filter(|i| !i.silent) {
            queue::remove_marked(self.chat_mut(id), &item.text);
        }
        self.save_queue(id);
        gone.len()
    }

    /// Releases a waiting message now, even in manual mode and ahead of the
    /// others. It leaves as soon as no other message is in flight and the
    /// adapter is free.
    #[allow(dead_code)] // API for feature 072
    pub fn queue_send_now(&mut self, id: &str, item: u64) -> bool {
        if !self.queues.get_mut(id).is_some_and(|q| q.send_now(item)) {
            return false;
        }
        self.save_queue(id);
        self.pump_queue(id);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use async_trait::async_trait;

    use super::*;
    use crate::agent::adapter::{AgentAdapter, EventStream};
    use crate::live::{AdapterFactory, Hub};
    use crate::queue::QueueSend;
    use crate::session::store::SessionStore;

    type Log = Arc<std::sync::Mutex<Vec<String>>>;

    struct BusyAdapter {
        busy: Arc<AtomicBool>,
        log: Log,
    }

    #[async_trait]
    impl AgentAdapter for BusyAdapter {
        async fn start(&mut self) -> Result<EventStream, String> {
            Ok(Box::pin(futures::stream::iter(Vec::new())))
        }
        async fn send(&mut self, message: String) -> Result<(), String> {
            if self.busy.load(Ordering::SeqCst) {
                return Err(TURN_BUSY.to_string());
            }
            if message == "mala" {
                return Err("boom".to_string());
            }
            self.log.lock().unwrap().push(message);
            Ok(())
        }
        async fn stop(&mut self) -> Result<(), String> {
            Ok(())
        }
    }

    struct BusyFactory(Arc<AtomicBool>, Log);

    impl AdapterFactory for BusyFactory {
        fn build(&self, _meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String> {
            Ok(Box::new(BusyAdapter {
                busy: self.0.clone(),
                log: self.1.clone(),
            }))
        }
    }

    fn root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "dragon-tui-queue-{}-{tag}-{nanos}",
            std::process::id()
        ))
    }

    fn meta() -> SessionMeta {
        SessionMeta {
            id: "s1".into(),
            title: "demo".into(),
            agent: "strata".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 1,
        }
    }

    fn setup(tag: &str, busy: bool) -> (App, Arc<AtomicBool>, Log, PathBuf) {
        let dir = root(tag);
        let flag = Arc::new(AtomicBool::new(busy));
        let log: Log = Arc::default();
        let hub = Hub::new(Arc::new(BusyFactory(flag.clone(), log.clone())));
        let mut app = App::with_hub(dir.clone(), hub);
        app.queues.retry = Duration::from_millis(30);
        app.add_conversation(meta());
        (app, flag, log, dir)
    }

    fn say(app: &mut App, text: &str) {
        app.input.set(text);
        app.send();
    }

    fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(app) && Instant::now() < deadline {
            app.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn sent(log: &Log) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    fn texts(app: &App) -> Vec<String> {
        app.messages.iter().map(|m| m.text()).collect()
    }

    #[test]
    fn busy_agent_queues_marks_and_delivers_in_order() {
        let (mut app, busy, log, dir) = setup("fifo", true);
        say(&mut app, "uno");
        say(&mut app, "dos");
        tick_until(&mut app, |a| {
            texts(a) == [queue::marked("uno"), queue::marked("dos")]
        });
        assert_eq!(texts(&app), [queue::marked("uno"), queue::marked("dos")]);
        assert!(app.queue_items("s1").len() == 2);
        assert!(sent(&log).is_empty());
        busy.store(false, Ordering::SeqCst);
        tick_until(&mut app, |a| {
            sent(&log).len() == 2 && a.queue_items("s1").is_empty()
        });
        assert_eq!(sent(&log), ["uno", "dos"]);
        assert_eq!(texts(&app), ["uno", "dos"], "marks gone");
        assert!(app.store().load_queue("s1", 10).is_none(), "nothing saved");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn idle_agent_gets_the_message_without_a_visible_queue() {
        let (mut app, _busy, log, dir) = setup("idle", false);
        say(&mut app, "hola");
        assert_eq!(texts(&app), ["hola"], "never shown as queued");
        tick_until(&mut app, |a| {
            sent(&log).len() == 1 && a.queue_items("s1").is_empty()
        });
        assert_eq!(sent(&log), ["hola"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn queue_survives_closing_and_reopening() {
        let (mut app, busy, log, dir) = setup("persist", true);
        say(&mut app, "uno");
        say(&mut app, "dos");
        tick_until(&mut app, |a| {
            texts(a) == [queue::marked("uno"), queue::marked("dos")]
        });
        drop(app);
        assert_eq!(
            SessionStore::new(dir.clone())
                .load_queue("s1", 10)
                .unwrap()
                .len(),
            2
        );
        let hub = Hub::new(Arc::new(BusyFactory(busy.clone(), log.clone())));
        let mut again = App::with_hub(dir.clone(), hub);
        again.queues.retry = Duration::from_millis(30);
        again.load_conversations();
        assert_eq!(again.queue_items("s1").len(), 2);
        again.activate("s1");
        assert_eq!(texts(&again), [queue::marked("uno"), queue::marked("dos")]);
        busy.store(false, Ordering::SeqCst);
        tick_until(&mut again, |_| sent(&log).len() == 2);
        assert_eq!(sent(&log), ["uno", "dos"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn manual_send_holds_until_send_now() {
        let (mut app, _busy, log, dir) = setup("manual", false);
        app.interact.chat_cfg.queue_send = QueueSend::Manual;
        say(&mut app, "uno");
        say(&mut app, "dos");
        for _ in 0..5 {
            app.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(sent(&log).is_empty(), "nothing leaves by itself");
        assert_eq!(texts(&app), [queue::marked("uno"), queue::marked("dos")]);
        let second = app.queue_items("s1")[1].id;
        assert!(app.queue_send_now("s1", second));
        tick_until(&mut app, |a| {
            sent(&log).len() == 1 && a.queue_items("s1").len() == 1
        });
        assert_eq!(sent(&log), ["dos"]);
        assert_eq!(app.queue_items("s1").len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn full_queue_keeps_the_typed_text_and_warns() {
        let (mut app, _busy, _log, dir) = setup("cap", true);
        app.interact.chat_cfg.queue_max = 5;
        app.interact.chat_cfg.queue_send = QueueSend::Manual;
        for n in 0..5 {
            say(&mut app, &format!("m{n}"));
        }
        say(&mut app, "extra");
        assert_eq!(app.input.as_str(), "extra", "input is not lost");
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("cola llena"))
        );
        assert_eq!(app.messages.len(), 5);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn direct_mode_sends_without_queue() {
        let (mut app, busy, log, dir) = setup("direct", false);
        app.interact.chat_cfg.queue_mode = QueueMode::Direct;
        say(&mut app, "uno");
        assert!(app.queue_items("s1").is_empty());
        tick_until(&mut app, |_| sent(&log).len() == 1);
        busy.store(true, Ordering::SeqCst);
        say(&mut app, "dos");
        tick_until(&mut app, |a| a.notice.is_some());
        assert!(
            app.queue_items("s1").is_empty(),
            "busy is reported, not queued"
        );
        assert_eq!(texts(&app), ["uno", "dos"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn failed_delivery_loses_only_that_message_and_warns() {
        let (mut app, _busy, log, dir) = setup("fail", false);
        app.interact.chat_cfg.queue_send = QueueSend::Manual;
        say(&mut app, "mala");
        say(&mut app, "buena");
        let first = app.queue_items("s1")[0].id;
        assert!(app.queue_send_now("s1", first));
        tick_until(&mut app, |a| a.notice.is_some());
        assert!(app.notice.as_deref().unwrap().contains("boom"));
        assert_eq!(app.queue_items("s1").len(), 1, "the rest is kept");
        assert_eq!(texts(&app), [queue::marked("buena")]);
        let second = app.queue_items("s1")[0].id;
        assert!(app.queue_send_now("s1", second));
        tick_until(&mut app, |_| sent(&log).len() == 1);
        assert_eq!(sent(&log), ["buena"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn queue_api_edits_moves_removes_and_clears() {
        let (mut app, _busy, _log, dir) = setup("api", true);
        app.interact.chat_cfg.queue_send = QueueSend::Manual;
        for t in ["a", "b", "c"] {
            say(&mut app, t);
        }
        let ids: Vec<u64> = app.queue_items("s1").iter().map(|i| i.id).collect();
        assert!(app.queue_edit("s1", ids[0], "A"));
        assert!(app.queue_move("s1", ids[2], -2));
        assert_eq!(texts(&app)[0], queue::marked("A"));
        let order: Vec<String> = app
            .queue_items("s1")
            .iter()
            .map(|i| i.text.clone())
            .collect();
        assert_eq!(order, ["c", "A", "b"]);
        assert_eq!(
            SessionStore::new(dir.clone())
                .load_queue("s1", 10)
                .unwrap()
                .len(),
            3
        );
        assert!(app.queue_remove("s1", ids[1]));
        assert_eq!(app.messages.len(), 2);
        assert_eq!(app.queue_clear("s1"), 2);
        assert!(app.messages.is_empty());
        assert!(
            SessionStore::new(dir.clone())
                .load_queue("s1", 10)
                .is_none()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn orchestrator_feedback_goes_through_the_queue_without_showing() {
        let (mut app, _busy, log, dir) = setup("silent", false);
        assert!(app.queue_silent("s1", vec!["resultado".into()]).is_empty());
        assert!(app.messages.is_empty());
        tick_until(&mut app, |_| sent(&log).len() == 1);
        assert_eq!(sent(&log), ["resultado"]);
        assert!(app.messages.is_empty(), "feedback is not a chat message");
        std::fs::remove_dir_all(&dir).ok();
    }
}
