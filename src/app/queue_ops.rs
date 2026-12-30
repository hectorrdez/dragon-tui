//! Message queue of the normal chat and of the conversation bound as
//! orchestrator (feature 071). Enrage sessions use the same `MessageQueue`
//! through `Interact`.
//!
//! Delivery: a user message is queued, then `pump_queue` hands the next ready
//! one to the hub. The hub answers asynchronously: `LiveMsg::Sent` confirms it,
//! a busy error puts it back (still "en cola") and pauses the retries.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;

use super::{App, ChatMessage, Role};
use crate::agent::adapter::TURN_BUSY;
use crate::blocks::Block;
use crate::queue::{self, QueueItem, QueueMode, UserLine};
use crate::queue_panel::{self, Global, QueueHost, QueueUi};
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

impl QueueHost for App {
    fn queue_items(&self, id: &str) -> Vec<QueueItem> {
        App::queue_items(self, id)
    }
    fn queue_edit(&mut self, id: &str, item: u64, text: &str) -> bool {
        App::queue_edit(self, id, item, text)
    }
    fn queue_remove(&mut self, id: &str, item: u64) -> bool {
        App::queue_remove(self, id, item)
    }
    fn queue_move(&mut self, id: &str, item: u64, delta: isize) -> bool {
        App::queue_move(self, id, item, delta)
    }
    fn queue_send_now(&mut self, id: &str, item: u64) -> Result<(), String> {
        if App::queue_send_now(self, id, item) {
            Ok(())
        } else {
            Err("el mensaje ya no esta en la cola".into())
        }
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

    /// Messages of the active conversation the queue panel lists.
    pub fn queue_view(&self, id: &str) -> Vec<QueueItem> {
        queue_panel::visible(self.queue_items(id))
    }

    /// Rows the queue panel of the active chat takes when `avail` are free.
    pub fn queue_rows(&self, avail: u16) -> u16 {
        match self.active.as_deref() {
            Some(id) => {
                queue_panel::height(&self.interact.chat_cfg, self.queue_view(id).len(), avail)
            }
            None => 0,
        }
    }

    /// Waiting messages of the chat the user sees: the active conversation, or
    /// the orchestrator chat in Enrage (status bar "N en cola").
    pub fn queued_count(&self) -> usize {
        if self.enrage_active {
            return self
                .interact
                .typing_target()
                .map_or(0, |id| self.interact.queue_view(id).len());
        }
        self.active
            .as_deref()
            .map_or(0, |id| self.queue_view(id).len())
    }

    /// True while a queue panel has the keys.
    pub fn queue_panel_focused(&self) -> bool {
        if self.enrage_active {
            return self
                .interact
                .typing_target()
                .is_some_and(|id| self.interact.queue_focused(id));
        }
        self.active
            .as_deref()
            .and_then(|id| self.queue_uis.get(id))
            .is_some_and(|ui| ui.focused)
    }

    pub(super) fn with_queue_ui<R>(
        &mut self,
        id: &str,
        f: impl FnOnce(&mut QueueUi, &mut Self) -> R,
    ) -> R {
        let mut ui = self.queue_uis.remove(id).unwrap_or_default();
        let out = f(&mut ui, self);
        self.queue_uis.insert(id.to_string(), ui);
        out
    }

    /// Applies what the panel asked for. True when the key was a queue key.
    fn apply_queue_outcome(&mut self, id: &str, out: queue_panel::Outcome) -> bool {
        use queue_panel::Outcome;
        match out {
            Outcome::Done => {}
            Outcome::Notice(msg) => self.notice = Some(msg),
            Outcome::Edit { text, .. } => self.input.set(&text),
            Outcome::ConfirmClear(count) => {
                self.confirm = Some(crate::confirm::ConfirmModal::new(
                    crate::confirm::ConfirmAction::ClearQueue(id.to_string()),
                    "Vaciar cola",
                    &format!("Se borran {count} mensajes en espera. Seguro?"),
                ));
            }
        }
        true
    }

    /// Keys of the queue panel in the normal chat: the focused panel takes all
    /// of them; Alt+Q focuses it and Alt+N sends the next waiting message.
    pub(super) fn on_queue_key(&mut self, key: KeyEvent) -> bool {
        let Some(id) = self.active.clone() else {
            return false;
        };
        if self.queue_uis.get(&id).is_some_and(|ui| ui.focused) {
            let out = self.with_queue_ui(&id, |ui, host| ui.key(host, &id, key));
            return self.apply_queue_outcome(&id, out);
        }
        let out = match queue_panel::global_key(&key) {
            Some(Global::Focus) => self.with_queue_ui(&id, |ui, host| ui.focus(host, &id)),
            Some(Global::SendNext) => self.with_queue_ui(&id, |ui, host| ui.send_next(host, &id)),
            None => return false,
        };
        self.apply_queue_outcome(&id, out)
    }

    /// Esc in the chat input: forgets a queue edit, else with an empty input
    /// pulls the last waiting message back to be edited.
    pub(super) fn on_queue_esc(&mut self, key: KeyEvent) -> bool {
        let Some(id) = self.active.clone() else {
            return false;
        };
        if key.code != KeyCode::Esc || !key.modifiers.is_empty() {
            return false;
        }
        if self.with_queue_ui(&id, |ui, _| ui.cancel_edit()) {
            self.input.clear();
            return true;
        }
        if !self.input.is_empty() {
            return false;
        }
        match self.with_queue_ui(&id, |ui, host| ui.pull_back(host, &id)) {
            Some(text) => {
                self.input.set(&text);
                true
            }
            None => false,
        }
    }

    /// Enter in the chat input while a queue message is being edited: the text
    /// goes back to its place. True when it did (nothing to send then).
    pub(super) fn finish_queue_edit(&mut self, id: &str) -> bool {
        let text = self.input.as_str().to_string();
        match self.with_queue_ui(id, |ui, host| ui.finish_edit(host, id, &text)) {
            queue_panel::EditEnd::Saved => {
                self.input.clear();
                true
            }
            queue_panel::EditEnd::Blank => true,
            queue_panel::EditEnd::Send => false,
        }
    }

    /// Left click on the queue panel of the active chat: selects the row, a
    /// double click loads it into the input. False when the click is elsewhere.
    pub(super) fn on_queue_click(&mut self, x: u16, y: u16, chat_column: Rect) -> bool {
        let Some(id) = self.active.clone() else {
            return false;
        };
        let area = crate::ui::chat_queue(self, chat_column);
        let items = self.queue_view(&id);
        let selected = self
            .queue_uis
            .get(&id)
            .and_then(|ui| ui.index_in(&items))
            .unwrap_or(0);
        let Some(row) = queue_panel::row_at(area, items.len(), selected, x, y) else {
            return false;
        };
        self.focus = super::Focus::Chat;
        let double = self.with_queue_ui(&id, |ui, _| ui.click(&items, row, Instant::now()));
        if double {
            let out = self.with_queue_ui(&id, |ui, host| ui.edit_selected(host, &id));
            self.apply_queue_outcome(&id, out);
        }
        true
    }

    /// The user confirmed emptying the queue of `id`.
    pub(super) fn clear_queue_confirmed(&mut self, id: &str) {
        let gone = if self.interact.queue_hosted(id) {
            self.interact.queue_clear_confirmed(id)
        } else {
            self.with_queue_ui(id, |ui, _| ui.focused = false);
            self.queue_clear(id)
        };
        self.notice = Some(format!("cola vaciada ({gone})"));
    }

    /// Queued messages of conversation `id`, for the management UI (feature 072).
    pub fn queue_items(&self, id: &str) -> Vec<QueueItem> {
        self.queues
            .get(id)
            .map_or_else(Vec::new, |q| q.items().to_vec())
    }

    /// Replaces the text of a waiting message, also in the chat.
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

    // ---- Queue panel (feature 072) ----

    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::config::ChatConfig;
    use crate::queue::QueuePanel;

    const SCREEN: Rect = Rect::new(0, 0, 120, 40);

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn alt(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::ALT));
    }

    fn order(app: &App) -> Vec<String> {
        app.queue_items("s1")
            .iter()
            .map(|i| i.text.clone())
            .collect()
    }

    fn panel_app(tag: &str, busy: bool, texts: &[&str]) -> (App, Arc<AtomicBool>, Log, PathBuf) {
        let (mut app, flag, log, dir) = setup(tag, busy);
        app.focus = super::super::Focus::Chat;
        for t in texts {
            say(&mut app, t);
        }
        // Let the busy answers come back: nothing is in flight afterwards.
        tick_until(&mut app, |a| {
            a.queue_items("s1")
                .iter()
                .all(|i| i.state == queue::ItemState::EnEspera)
        });
        (app, flag, log, dir)
    }

    fn focused(app: &App) -> bool {
        app.queue_uis.get("s1").is_some_and(|ui| ui.focused)
    }

    fn screen_text(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(SCREEN.width, SCREEN.height)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..SCREEN.height)
            .map(|y| {
                (0..SCREEN.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn chat_column() -> Rect {
        crate::ui::layout(SCREEN).0[1]
    }

    fn click(app: &mut App, x: u16, y: u16) {
        app.on_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            },
            SCREEN,
        );
    }

    #[test]
    fn alt_q_focuses_the_panel_and_keys_delete_and_reorder() {
        let (mut app, _busy, _log, dir) = panel_app("keys", true, &["uno", "dos", "tres"]);
        alt(&mut app, KeyCode::Char('q'));
        assert!(focused(&app));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(order(&app), ["uno", "tres"]);
        assert_eq!(app.messages.len(), 2, "the chat line goes too");
        alt(&mut app, KeyCode::Up);
        assert_eq!(order(&app), ["tres", "uno"]);
        alt(&mut app, KeyCode::Down);
        assert_eq!(order(&app), ["uno", "tres"]);
        assert_eq!(
            app.input.as_str(),
            "",
            "panel keys never type into the input"
        );
        press(&mut app, KeyCode::Esc);
        assert!(!focused(&app));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn editing_keeps_the_position_and_the_chat_line() {
        let (mut app, _busy, log, dir) = panel_app("edit", true, &["uno", "dos", "tres"]);
        alt(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.input.as_str(), "dos");
        assert!(!focused(&app), "typing again");
        app.input.set("dos corregido");
        press(&mut app, KeyCode::Enter);
        assert_eq!(order(&app), ["uno", "dos corregido", "tres"]);
        assert_eq!(texts(&app)[1], queue::marked("dos corregido"));
        assert!(app.input.is_empty());
        assert!(sent(&log).is_empty());
        // `e` does the same.
        alt(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(
            app.input.as_str(),
            "dos corregido",
            "the edited one stays selected"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn esc_cancels_an_edit_and_leaves_the_message_alone() {
        let (mut app, _busy, _log, dir) = panel_app("edit-esc", true, &["uno"]);
        alt(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.input.as_str(), "uno");
        press(&mut app, KeyCode::Esc);
        assert!(app.input.is_empty());
        assert_eq!(order(&app), ["uno"]);
        app.input.set("otro");
        press(&mut app, KeyCode::Enter);
        assert_eq!(order(&app), ["uno", "otro"], "no longer an edit");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn esc_in_the_input_pulls_the_last_queued_message_back() {
        let (mut app, _busy, _log, dir) = panel_app("pull", true, &["uno", "dos"]);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.input.as_str(), "dos");
        assert_eq!(order(&app), ["uno"]);
        assert_eq!(app.messages.len(), 1);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.input.as_str(), "dos", "typed text is never replaced");
        assert_eq!(order(&app), ["uno"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn x_asks_before_emptying_and_no_keeps_the_queue() {
        let (mut app, _busy, _log, dir) = panel_app("clear", true, &["uno", "dos"]);
        alt(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Char('x'));
        assert!(matches!(
            app.confirm.as_ref().map(|m| &m.action),
            Some(crate::confirm::ConfirmAction::ClearQueue(id)) if id == "s1"
        ));
        press(&mut app, KeyCode::Char('n'));
        assert!(app.confirm.is_none());
        assert_eq!(order(&app).len(), 2);
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::Char('s'));
        assert!(app.confirm.is_none());
        assert!(order(&app).is_empty());
        assert!(app.messages.is_empty());
        assert!(!focused(&app));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn s_sends_the_selected_message_now_in_manual_mode() {
        let (mut app, _busy, log, dir) = panel_app("now", false, &[]);
        app.interact.chat_cfg.queue_send = QueueSend::Manual;
        say(&mut app, "uno");
        say(&mut app, "dos");
        for _ in 0..5 {
            app.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(sent(&log).is_empty(), "manual holds everything");
        alt(&mut app, KeyCode::Char('q'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('s'));
        tick_until(&mut app, |_| sent(&log).len() == 1);
        assert_eq!(sent(&log), ["dos"], "it jumped the line");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn alt_n_sends_the_next_waiting_message_in_manual_mode() {
        let (mut app, _busy, log, dir) = panel_app("next", false, &[]);
        app.interact.chat_cfg.queue_send = QueueSend::Manual;
        say(&mut app, "uno");
        say(&mut app, "dos");
        alt(&mut app, KeyCode::Char('n'));
        tick_until(&mut app, |_| sent(&log).len() == 1);
        assert_eq!(sent(&log), ["uno"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn panel_modes_decide_whether_it_takes_rows() {
        let (mut app, _busy, _log, dir) = panel_app("modes", true, &[]);
        let rows = |app: &App| crate::ui::chat_queue(app, chat_column()).height;
        let set = |app: &mut App, mode| {
            app.interact.chat_cfg = ChatConfig {
                queue_panel: mode,
                ..app.interact.chat_cfg
            };
        };
        set(&mut app, QueuePanel::OnlyWithQueue);
        assert_eq!(rows(&app), 0, "empty queue, no panel");
        set(&mut app, QueuePanel::Always);
        assert_eq!(rows(&app), 3, "always shows the empty panel");
        assert!(screen_text(&app).contains("sin mensajes en cola"));
        say(&mut app, "uno");
        say(&mut app, "dos");
        set(&mut app, QueuePanel::OnlyWithQueue);
        assert_eq!(rows(&app), 4);
        set(&mut app, QueuePanel::Hidden);
        assert_eq!(rows(&app), 0);
        assert!(!screen_text(&app).contains("Cola ("));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn panel_renders_rows_above_the_input_and_the_status_bar_counts() {
        let (app, _busy, _log, dir) = panel_app("render", true, &["uno", "dos"]);
        let text = screen_text(&app);
        assert!(text.contains("Cola (2)"));
        assert!(text.contains(" 1 uno"));
        assert!(text.contains(" 2 dos"));
        assert!(text.contains("en cola"), "status bar");
        assert!(text.contains("Alt+Q"));
        let queue = crate::ui::chat_queue(&app, chat_column());
        let [messages, input] = crate::ui::chat_split(&app, chat_column());
        assert!(messages.bottom() <= queue.y);
        assert_eq!(queue.bottom(), input.y, "right above the input");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn manual_mode_shows_the_indicator_and_the_key() {
        let (mut app, _busy, _log, dir) = panel_app("manual-ui", true, &[]);
        app.interact.chat_cfg.queue_send = QueueSend::Manual;
        say(&mut app, "uno");
        let text = screen_text(&app);
        assert!(text.contains("manual: Alt+N"));
        assert!(text.contains("Alt+N enviar siguiente"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn focused_panel_shows_its_own_keys_in_the_status_bar() {
        let (mut app, _busy, _log, dir) = panel_app("hints", true, &["uno"]);
        alt(&mut app, KeyCode::Char('q'));
        let text = screen_text(&app);
        assert!(text.contains("vaciar"));
        assert!(text.contains("enviar ya"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn click_selects_a_row_and_double_click_edits_it() {
        let (mut app, _busy, _log, dir) = panel_app("click", true, &["uno", "dos", "tres"]);
        app.focus = super::super::Focus::Conversations;
        let queue = crate::ui::chat_queue(&app, chat_column());
        let inner = queue_panel::rows_area(queue);
        let second = inner.y + 1;
        click(&mut app, inner.x + 2, second);
        assert!(focused(&app), "a click gives the panel the keys");
        assert_eq!(app.focus, super::super::Focus::Chat);
        assert!(app.input.is_empty(), "single click only selects");
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(order(&app), ["uno", "tres"], "the clicked row was selected");
        // The panel shrank with the queue: ask for its rows again.
        let queue = crate::ui::chat_queue(&app, chat_column());
        let inner = queue_panel::rows_area(queue);
        click(&mut app, inner.x + 2, inner.y + 1);
        click(&mut app, inner.x + 2, inner.y + 1);
        assert_eq!(app.input.as_str(), "tres", "double click edits");
        click(&mut app, inner.x + 2, queue.y - 1);
        assert_eq!(
            app.input.as_str(),
            "tres",
            "a click outside is not the panel"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
