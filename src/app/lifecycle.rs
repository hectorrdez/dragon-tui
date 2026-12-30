//! Close / delete of conversations and agents (feature 037).
//!
//! Close = stop the adapter, keep the history and the row (dimmed, reopenable).
//! Delete = close and also remove the JSONL (conversations) or the panel row (agents).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::layout::Rect;

use super::{App, Focus};
use crate::agent::event::AgentEvent;
use crate::confirm::{ConfirmAction, ConfirmModal, ConfirmResult};
use crate::theme::{self, Status};

/// Terminal rows used by one conversation in the list.
pub const CONVERSATION_ROWS: u16 = 2;
/// Width of the click zone of the ✕ button, at the end of a row's first line.
const CLOSE_ZONE: u16 = 3;

/// Row (and ✕ button) of the conversations list drawn at (`column`, `row`).
/// The button only exists on the selected row.
pub fn conversation_hit(
    area: Rect,
    count: usize,
    selected: usize,
    column: u16,
    row: u16,
) -> Option<(usize, bool)> {
    let inner = theme::panel_block("", false).inner(area);
    let inside =
        column >= inner.x && column < inner.right() && row >= inner.y && row < inner.bottom();
    if !inside {
        return None;
    }
    let offset = row - inner.y;
    let index = usize::from(offset / CONVERSATION_ROWS);
    if index >= count {
        return None;
    }
    let on_close = index == selected
        && offset.is_multiple_of(CONVERSATION_ROWS)
        && column >= inner.right().saturating_sub(CLOSE_ZONE);
    Some((index, on_close))
}

/// Text of the separator `/clear` leaves in the chat.
pub const CONTEXT_CLEARED_LABEL: &str = "contexto limpiado";

impl App {
    fn conversation_title(&self, id: &str) -> Option<String> {
        self.conversations
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.title.clone())
    }

    /// Conversation a lifecycle shortcut applies to: the highlighted one when the
    /// list has focus, else the active one.
    fn target_conversation(&self) -> Option<String> {
        if self.focus == Focus::Conversations {
            self.conversations
                .get(self.conv_selected)
                .map(|c| c.id.clone())
        } else {
            self.active.clone()
        }
    }

    /// Whether the conversation was closed (adapter stopped, awaiting reopen).
    pub fn is_closed(&self, id: &str) -> bool {
        self.closed.contains(id)
    }

    /// Stops the adapter of `id` without touching history or the list. Idempotent.
    fn stop_session(&mut self, id: &str) {
        self.hub.close(id);
        self.closed.insert(id.to_string());
        self.reset_queue_inflight(id);
        self.pickers.remove(id);
        self.streaming.remove(id);
        self.agents.clear_children(id);
    }

    /// Closes a conversation: adapter stopped, still listed, reopenable by sending again.
    pub fn close_conversation(&mut self, id: &str) {
        let Some(title) = self.conversation_title(id) else {
            self.notice = Some(format!("no existe la conversacion {id}"));
            return;
        };
        self.stop_session(id);
        self.set_status(id, Status::Stopped);
        self.notice = Some(format!("{title}: cerrada (enviar un mensaje la reabre)"));
    }

    /// `/clear`: the next message of the active conversation starts a new agent
    /// session. The history stays and a separator is stored in the JSONL. Refused
    /// (notice only) while the agent runs a turn, is waiting for an answer, or
    /// the conversation has queued messages.
    pub fn clear_context(&mut self) {
        let Some(id) = self.active.clone() else {
            self.notice = Some("sin conversacion activa: Ctrl+N crea una".into());
            return;
        };
        let queued = self
            .queues
            .get(&id)
            .is_some_and(|q| !q.is_empty() || q.in_flight().is_some());
        if queued {
            self.notice = Some("hay mensajes en cola: espera a que se envien para limpiar".into());
            return;
        }
        if self.hub.is_busy(&id) || self.pickers.contains_key(&id) {
            self.notice = Some("agente ocupado: espera a que termine para limpiar".into());
            return;
        }
        // Drops the adapter, so the next send spawns a fresh one. Late events of the
        // old one are dropped (`closed`); the next send lifts that again.
        self.stop_session(&id);
        self.set_status(&id, Status::Idle);
        let event = AgentEvent::ContextCleared;
        if let Err(err) = self.store().append(&id, &event) {
            self.notice = Some(format!("no se pudo guardar el separador: {err}"));
        }
        self.on_agent_event(&id, &event);
        self.apply_to_chat(&id, &event);
        self.scroll = 0;
    }

    /// Asks for confirmation before deleting a conversation.
    pub fn request_delete_conversation(&mut self, id: &str) {
        let Some(title) = self.conversation_title(id) else {
            self.notice = Some(format!("no existe la conversacion {id}"));
            return;
        };
        self.confirm = Some(ConfirmModal::new(
            ConfirmAction::DeleteConversation(id.to_string()),
            "Eliminar conversacion",
            &format!("Eliminar '{title}' y su historial?\nNo se puede deshacer."),
        ));
    }

    /// Closes and deletes a conversation and its JSONL. Idempotent; a failed
    /// delete leaves the conversation listed and reports a notice.
    pub fn delete_conversation(&mut self, id: &str) {
        self.stop_session(id);
        if let Err(err) = self.store().delete(id) {
            self.notice = Some(format!("no se pudo eliminar: {err}"));
            return;
        }
        let title = self.conversation_title(id);
        self.conversations.retain(|c| c.id != id);
        self.chats.remove(id);
        self.queues.remove(id);
        self.agents.remove_agent(id);
        self.details.remove(id);
        if self.open_detail.as_deref() == Some(id) {
            self.open_detail = None;
        }
        if self.active.as_deref() == Some(id) {
            self.active = None;
            self.messages.clear();
            self.scroll = 0;
        }
        self.conv_selected = self
            .conv_selected
            .min(self.conversations.len().saturating_sub(1));
        // `closed` keeps the id so late events of the dead session are dropped.
        if let Some(title) = title {
            self.notice = Some(format!("{title}: eliminada"));
        }
    }

    /// Closes the agent `id` (adapter stopped, row kept as STOPPED).
    pub fn close_agent(&mut self, id: &str) {
        if self.agents.agents.iter().any(|a| a.id == id) {
            self.stop_session(id);
            self.set_status(id, Status::Stopped);
            self.notice = Some(format!("{id}: agente cerrado"));
        } else {
            self.notice = Some(format!("no existe el agente {id}"));
        }
    }

    /// Deletes an agent row; asks first when it is running or waiting.
    pub fn request_delete_agent(&mut self, id: &str) {
        let Some(agent) = self.agents.agents.iter().find(|a| a.id == id) else {
            self.notice = Some(format!("no existe el agente {id}"));
            return;
        };
        if matches!(agent.status, Status::Running | Status::Waiting) {
            self.confirm = Some(ConfirmModal::new(
                ConfirmAction::DeleteAgent(id.to_string()),
                "Eliminar agente",
                &format!(
                    "'{}' esta en ejecucion.\nDetenerlo y quitarlo del panel?",
                    agent.name
                ),
            ));
        } else {
            self.delete_agent(id);
        }
    }

    /// Stops the agent and removes its row and detail. The conversation stays
    /// listed; sending to it again brings the row back.
    pub fn delete_agent(&mut self, id: &str) {
        self.stop_session(id);
        if !self.agents.remove_agent(id) {
            return;
        }
        self.details.remove(id);
        if self.open_detail.as_deref() == Some(id) {
            self.open_detail = None;
        }
        self.notice = Some(format!("{id}: agente eliminado del panel"));
    }

    /// Re-adds the agents row of a conversation whose row was deleted (no replay).
    pub(super) fn restore_agent_row(&mut self, meta: &crate::session::store::SessionMeta) {
        if self.details.contains_key(&meta.id) {
            return;
        }
        let model = if meta.model.is_empty() {
            meta.agent.clone()
        } else {
            meta.model.clone()
        };
        let info =
            crate::panels::agents::AgentInfo::new(&meta.id, &meta.title, &model, Status::Idle)
                .with_agent(&meta.agent);
        self.details.insert(
            info.id.clone(),
            crate::panels::detail::AgentDetail::new(&info),
        );
        self.agents.agents.push(info);
    }

    /// Keys while the confirmation modal is open.
    pub(super) fn on_confirm_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.confirm.as_mut() else {
            return;
        };
        match modal.handle_key(key) {
            ConfirmResult::Pending => {}
            ConfirmResult::No => self.confirm = None,
            ConfirmResult::Yes => {
                let action = modal.action.clone();
                self.confirm = None;
                match action {
                    ConfirmAction::DeleteConversation(id) => self.delete_conversation(&id),
                    ConfirmAction::DeleteAgent(id) => self.delete_agent(&id),
                    ConfirmAction::ClearQueue(id) => self.clear_queue_confirmed(&id),
                }
            }
        }
    }

    /// Lifecycle shortcuts of the main view. Returns true when the key was used.
    /// Ctrl+W closes, Ctrl+D deletes (selected conversation, or the active one);
    /// with the list focused x / Supr close and D deletes; with the agents panel
    /// focused x closes the agent and Supr / D deletes it.
    pub(super) fn on_lifecycle_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl {
            match key.code {
                KeyCode::Char('w') => {
                    self.lifecycle_conversation(false);
                    return true;
                }
                KeyCode::Char('d') => {
                    self.lifecycle_conversation(true);
                    return true;
                }
                _ => return false,
            }
        }
        if alt {
            return false;
        }
        match (self.focus, key.code) {
            (Focus::Conversations, KeyCode::Char('x') | KeyCode::Delete) => {
                self.lifecycle_conversation(false);
                true
            }
            (Focus::Conversations, KeyCode::Char('D')) => {
                self.lifecycle_conversation(true);
                true
            }
            (Focus::Agents, KeyCode::Char('x')) => {
                match self.agents.selected_agent().map(|a| a.id.clone()) {
                    Some(id) => self.close_agent(&id),
                    None => self.notice = Some("sin agente seleccionado".into()),
                }
                true
            }
            (Focus::Agents, KeyCode::Delete | KeyCode::Char('D')) => {
                match self.agents.selected_agent().map(|a| a.id.clone()) {
                    Some(id) => self.request_delete_agent(&id),
                    None => self.notice = Some("sin agente seleccionado".into()),
                }
                true
            }
            _ => false,
        }
    }

    fn lifecycle_conversation(&mut self, delete: bool) {
        let Some(id) = self.target_conversation() else {
            self.notice = Some("sin conversacion seleccionada".into());
            return;
        };
        if delete {
            self.request_delete_conversation(&id);
        } else {
            self.close_conversation(&id);
        }
    }

    /// Left click on the conversations list or the agents panel (rows and ✕).
    /// Returns true when the click was handled. `columns` are the three panel columns.
    pub(super) fn on_lifecycle_click(&mut self, mouse: MouseEvent, columns: [Rect; 3]) -> bool {
        if let Some((index, on_close)) = conversation_hit(
            columns[0],
            self.conversations.len(),
            self.conv_selected,
            mouse.column,
            mouse.row,
        ) {
            let on_close = on_close && self.focus == Focus::Conversations;
            self.focus = Focus::Conversations;
            self.conv_selected = index;
            let id = self.conversations[index].id.clone();
            if on_close {
                self.request_delete_conversation(&id);
            } else {
                self.activate(&id);
            }
            return true;
        }
        if let Some(hit) = self.agents.hit_test(columns[2], mouse.column, mouse.row) {
            self.agents.selected = hit.index;
            self.focus = Focus::Agents;
            if hit.on_close {
                let id = self.agents.agents[hit.index].id.clone();
                self.request_delete_agent(&id);
            }
            return true;
        }
        false
    }

    /// One 50 ms tick without input: finished subagents count down and vanish.
    pub fn tick_lifecycle(&mut self) {
        self.agents.tick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::adapter::{AgentAdapter, EventStream};
    use crate::agent::event::AgentEvent;
    use crate::live::{AdapterFactory, Hub};
    use crate::panels::agents::{AgentInfo, SUBAGENT_LINGER_TICKS};
    use crate::session::store::{SessionMeta, SessionStore};
    use crossterm::event::{MouseButton, MouseEventKind};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Counters {
        built: AtomicUsize,
        stopped: AtomicUsize,
    }

    struct CountingAdapter(Arc<Counters>);

    #[async_trait::async_trait]
    impl AgentAdapter for CountingAdapter {
        async fn start(&mut self) -> Result<EventStream, String> {
            Ok(Box::pin(futures::stream::iter(vec![AgentEvent::Text(
                "ok".into(),
            )])))
        }
        async fn send(&mut self, _m: String) -> Result<(), String> {
            Ok(())
        }
        async fn stop(&mut self) -> Result<(), String> {
            self.0.stopped.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct CountingFactory(Arc<Counters>);

    impl AdapterFactory for CountingFactory {
        fn build(&self, _meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String> {
            self.0.built.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(CountingAdapter(self.0.clone())))
        }
    }

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "dragon-tui-life-{}-{tag}-{nanos}",
            std::process::id()
        ))
    }

    fn meta(id: &str) -> SessionMeta {
        SessionMeta {
            id: id.into(),
            title: format!("conv {id}"),
            agent: "strata".into(),
            model: "coder".into(),
            cwd: String::new(),
            created_at: 1,
        }
    }

    fn app_with(tag: &str) -> (App, Arc<Counters>, PathBuf) {
        let root = temp_root(tag);
        let counters = Arc::new(Counters::default());
        let hub = Hub::new(Arc::new(CountingFactory(counters.clone())));
        let mut app = App::with_hub(root.clone(), hub);
        app.add_conversation(meta("s1"));
        (app, counters, root)
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn type_str(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
    }

    fn wait(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(app) && Instant::now() < deadline {
            app.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn jsonl(root: &std::path::Path, id: &str) -> PathBuf {
        root.join(format!("{id}.jsonl"))
    }

    #[test]
    fn close_stops_adapter_keeps_history_and_can_reopen() {
        let (mut app, counters, root) = app_with("close");
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        wait(&mut app, |a| a.messages.len() >= 2);
        assert_eq!(counters.built.load(Ordering::SeqCst), 1);

        app.on_key(ctrl('w'));
        let c = counters.clone();
        wait(&mut app, move |_| c.stopped.load(Ordering::SeqCst) == 1);
        assert_eq!(
            counters.stopped.load(Ordering::SeqCst),
            1,
            "adapter stopped"
        );
        assert_eq!(app.agents.agents[0].status, Status::Stopped);
        assert_eq!(app.conversations.len(), 1, "still listed");
        assert!(jsonl(&root, "s1").exists(), "history kept");
        assert!(app.is_closed("s1"));

        // Closing again is harmless.
        app.on_key(ctrl('w'));
        assert!(app.notice.is_some());

        // Reopen by sending again: a fresh adapter is built.
        type_str(&mut app, "otra");
        app.on_key(key(KeyCode::Enter));
        assert!(!app.is_closed("s1"));
        assert_eq!(app.agents.agents[0].status, Status::Running);
        let c = counters.clone();
        wait(&mut app, move |_| c.built.load(Ordering::SeqCst) == 2);
        assert_eq!(counters.built.load(Ordering::SeqCst), 2);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn list_shortcuts_close_selected_conversation() {
        let (mut app, _c, root) = app_with("list-x");
        app.focus = Focus::Conversations;
        app.on_key(key(KeyCode::Char('x')));
        assert!(app.is_closed("s1"));
        assert_eq!(app.conversations.len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_asks_confirmation_and_default_is_no() {
        let (mut app, _c, root) = app_with("del-no");
        app.on_key(ctrl('d'));
        assert!(app.confirm.is_some());
        app.on_key(key(KeyCode::Enter)); // default No
        assert!(app.confirm.is_none());
        assert!(jsonl(&root, "s1").exists());
        app.on_key(ctrl('d'));
        app.on_key(key(KeyCode::Esc));
        assert!(jsonl(&root, "s1").exists());
        assert_eq!(app.conversations.len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_yes_removes_jsonl_list_entry_and_clears_chat() {
        let (mut app, _c, root) = app_with("del-yes");
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        wait(&mut app, |a| a.messages.len() >= 2);
        app.on_key(ctrl('d'));
        assert!(app.confirm.is_some());
        app.on_key(key(KeyCode::Char('s')));
        assert!(app.confirm.is_none());
        assert!(!jsonl(&root, "s1").exists());
        assert!(app.conversations.is_empty());
        assert!(app.active.is_none());
        assert!(app.messages.is_empty());
        assert!(app.agents.agents.is_empty());
        assert!(crate::ui::show_welcome(&app), "welcome card is back");
        // Late events of the deleted session never recreate the file.
        app.on_live(
            "s1",
            crate::live::LiveMsg::Event(AgentEvent::Text("x".into())),
        );
        app.tick();
        assert!(!jsonl(&root, "s1").exists());
        // Deleting again is a no-op, not a panic.
        app.delete_conversation("s1");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn confirm_modal_captures_keys() {
        let (mut app, _c, root) = app_with("modal-keys");
        app.on_key(ctrl('d'));
        type_str(&mut app, "abc");
        assert!(app.input.is_empty());
        app.on_key(key(KeyCode::Right));
        app.on_key(key(KeyCode::Enter)); // Yes selected
        assert!(!jsonl(&root, "s1").exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_outside_store_root_is_rejected_with_notice() {
        let (mut app, _c, root) = app_with("escape");
        let victim = root.join("victim.jsonl");
        std::fs::write(&victim, "keep").unwrap();
        let mut evil = meta("../victim");
        evil.title = "evil".into();
        app.conversations.push(evil);
        app.delete_conversation("../victim");
        let notice = app.notice.clone().expect("notice");
        assert!(notice.contains("no se pudo eliminar"), "{notice}");
        assert!(victim.exists());
        assert!(app.conversations.iter().any(|c| c.id == "../victim"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn closing_unknown_ids_only_sets_notices() {
        let (mut app, _c, root) = app_with("unknown");
        app.close_conversation("nope");
        assert!(app.notice.is_some());
        app.close_agent("nope");
        app.request_delete_agent("nope");
        app.request_delete_conversation("nope");
        assert!(app.confirm.is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn agent_close_keeps_row_stopped_and_delete_removes_it() {
        let (mut app, _c, root) = app_with("agent");
        app.focus = Focus::Agents;
        app.on_key(key(KeyCode::Char('x')));
        assert_eq!(app.agents.agents[0].status, Status::Stopped);
        assert_eq!(app.agents.agents.len(), 1);
        // Stopped agent: delete needs no confirmation.
        app.on_key(key(KeyCode::Delete));
        assert!(app.confirm.is_none());
        assert!(app.agents.agents.is_empty());
        assert!(app.details.is_empty());
        assert_eq!(app.conversations.len(), 1, "conversation untouched");
        assert!(jsonl(&root, "s1").exists());
        // Sending again brings the row back.
        app.focus = Focus::Chat;
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.agents.agents.len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn deleting_a_running_agent_asks_first() {
        let (mut app, _c, root) = app_with("agent-run");
        app.set_status("s1", Status::Running);
        app.focus = Focus::Agents;
        app.on_key(key(KeyCode::Char('D')));
        assert!(app.confirm.is_some());
        app.on_key(key(KeyCode::Char('n')));
        assert_eq!(app.agents.agents.len(), 1);
        app.on_key(key(KeyCode::Char('D')));
        app.on_key(key(KeyCode::Char('s')));
        assert!(app.agents.agents.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    fn spawn(id: &str) -> AgentEvent {
        AgentEvent::SubagentSpawn {
            id: id.into(),
            parent_id: None,
            name: format!("sub-{id}"),
        }
    }

    #[test]
    fn subagent_shows_under_parent_then_lingers_and_vanishes_by_ticks() {
        let (mut app, _c, root) = app_with("sub");
        app.on_agent_event("s1", &spawn("t1"));
        app.on_agent_event("s1", &spawn("t2"));
        assert_eq!(app.agents.children.len(), 2);
        assert_eq!(app.agents.children[0].status, Status::Running);

        app.on_agent_event(
            "s1",
            &AgentEvent::ToolResult {
                id: "t1".into(),
                output: "ok".into(),
                is_error: false,
            },
        );
        app.on_agent_event("s1", &AgentEvent::SubagentEnd { id: "t2".into() });
        assert_eq!(app.agents.children[0].status, Status::Idle);
        for _ in 0..SUBAGENT_LINGER_TICKS - 1 {
            app.tick_lifecycle();
        }
        assert_eq!(app.agents.children.len(), 2, "still lingering");
        app.tick_lifecycle();
        assert!(app.agents.children.is_empty(), "removed after the linger");
        assert_eq!(
            app.details["s1"].subagents.len(),
            2,
            "detail keeps the history"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn failed_subagent_shows_error_before_vanishing() {
        let (mut app, _c, root) = app_with("sub-err");
        app.on_agent_event("s1", &spawn("t1"));
        app.on_agent_event(
            "s1",
            &AgentEvent::ToolResult {
                id: "t1".into(),
                output: "boom".into(),
                is_error: true,
            },
        );
        assert_eq!(app.agents.children[0].status, Status::Error);
        assert_eq!(app.details["s1"].subagents[0].status, Status::Error);
        // A second end does not restart the countdown.
        app.tick_lifecycle();
        app.on_agent_event("s1", &AgentEvent::SubagentEnd { id: "t1".into() });
        assert_eq!(
            app.agents.children[0].linger,
            Some(SUBAGENT_LINGER_TICKS - 1)
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn subagent_rows_render_with_tree_glyphs() {
        let (mut app, _c, root) = app_with("sub-render");
        app.on_agent_event("s1", &spawn("t1"));
        app.on_agent_event("s1", &spawn("t2"));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 20)).unwrap();
        terminal
            .draw(|f| {
                crate::panels::agents::render(
                    f,
                    f.area(),
                    &app.agents,
                    true,
                    &crate::usage::no_usage,
                )
            })
            .unwrap();
        let mut text = |ascii| {
            crate::icons::with_ascii(ascii, || {
                terminal
                    .draw(|f| {
                        crate::panels::agents::render(
                            f,
                            f.area(),
                            &app.agents,
                            true,
                            &crate::usage::no_usage,
                        )
                    })
                    .unwrap();
                terminal
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|c| c.symbol())
                    .collect::<String>()
            })
        };
        let unicode = text(false);
        assert!(unicode.contains("sub-t1") && unicode.contains("sub-t2"));
        assert!(unicode.contains("✕"), "close button on the selected row");
        assert!(text(true).contains("sub-t1"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn hit_test_accounts_for_subagent_rows_and_close_button() {
        let (mut app, _c, root) = app_with("hit");
        app.add_conversation(meta("s2"));
        app.on_agent_event("s2", &spawn("t1"));
        let area = Rect::new(75, 0, 25, 30);
        let panel = &app.agents;
        // Agent 0 (s2, newest): rows 1..=6 plus one child row.
        let inner = theme::panel_block("", false).inner(area);
        let close_col = inner.right() - 1;
        let first = panel.agents[0].id.clone();
        assert_eq!(first, "s1");
        let hit = panel.hit_test(area, close_col, inner.y).unwrap();
        assert_eq!((hit.index, hit.on_close), (0, panel.selected == 0));
        assert!(!panel.hit_test(area, inner.x, inner.y).unwrap().on_close);
        // s2's block starts after s1's six rows (it has no children yet) -> index 1.
        assert_eq!(panel.hit_test(area, inner.x, inner.y + 6).unwrap().index, 1);
        // s2 has one child row: its block is 7 rows (child at +11, blank at +12).
        assert_eq!(
            panel.hit_test(area, inner.x, inner.y + 11).unwrap().index,
            1,
            "child row belongs to its parent"
        );
        assert!(panel.hit_test(area, inner.x, inner.y + 12).is_none());
        assert!(panel.hit_test(area, inner.x, inner.y + 13).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn conversation_hit_maps_rows_and_close_zone() {
        let area = Rect::new(0, 0, 22, 20);
        let inner = theme::panel_block("", false).inner(area);
        assert_eq!(
            conversation_hit(area, 3, 0, inner.x, inner.y),
            Some((0, false))
        );
        assert_eq!(
            conversation_hit(area, 3, 0, inner.right() - 1, inner.y),
            Some((0, true))
        );
        assert_eq!(
            conversation_hit(area, 3, 1, inner.right() - 1, inner.y),
            Some((0, false)),
            "button only on the selected row"
        );
        assert_eq!(
            conversation_hit(area, 3, 0, inner.right() - 1, inner.y + 1),
            Some((0, false)),
            "second line has no button"
        );
        assert_eq!(
            conversation_hit(area, 3, 0, inner.x, inner.y + 4)
                .unwrap()
                .0,
            2
        );
        assert!(conversation_hit(area, 3, 0, inner.x, inner.y + 6).is_none());
        assert!(conversation_hit(area, 3, 0, 0, inner.y).is_none());
    }

    fn click(app: &mut App, column: u16, row: u16, screen: Rect) {
        app.on_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
            screen,
        );
    }

    #[test]
    fn clicking_the_x_of_a_conversation_opens_the_delete_modal() {
        let (mut app, _c, root) = app_with("click-x");
        let screen = Rect::new(0, 0, 100, 30);
        let (columns, _) = crate::ui::layout(screen);
        let inner = theme::panel_block("", false).inner(columns[0]);
        // First click focuses the list and selects the row; the button is then live.
        click(&mut app, inner.x, inner.y, screen);
        assert_eq!(app.focus, Focus::Conversations);
        assert!(app.confirm.is_none());
        click(&mut app, inner.right() - 1, inner.y, screen);
        assert!(matches!(
            app.confirm.as_ref().map(|m| &m.action),
            Some(ConfirmAction::DeleteConversation(id)) if id == "s1"
        ));
        // Clicks are ignored while the modal is open.
        click(&mut app, inner.x, inner.y, screen);
        assert!(app.confirm.is_some());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn clicking_the_x_of_an_idle_agent_removes_it() {
        let (mut app, _c, root) = app_with("click-agent");
        let screen = Rect::new(0, 0, 100, 30);
        let (columns, _) = crate::ui::layout(screen);
        let inner = theme::panel_block("", false).inner(columns[2]);
        click(&mut app, inner.right() - 1, inner.y, screen);
        assert!(app.agents.agents.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn old_jsonl_without_subagent_end_loads_and_replays_cleanly() {
        let root = temp_root("old");
        let store = SessionStore::new(root.clone());
        store.create(&meta("old")).unwrap();
        store.append("old", &spawn("t1")).unwrap();
        store
            .append("old", &AgentEvent::Text("hecho".into()))
            .unwrap();
        let mut app = App::with_store_root(root.clone());
        app.load_conversations();
        app.focus = Focus::Conversations;
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.active.as_deref(), Some("old"));
        assert_eq!(
            app.details["old"].subagents.len(),
            1,
            "history kept in detail"
        );
        assert!(app.agents.children.is_empty(), "no stuck running rows");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn closed_session_drops_late_events() {
        let (mut app, _c, root) = app_with("late");
        app.close_conversation("s1");
        app.on_live(
            "s1",
            crate::live::LiveMsg::Event(AgentEvent::Text("tarde".into())),
        );
        assert!(app.messages.is_empty());
        let _ = AgentInfo::new("x", "x", "m", Status::Idle);
        std::fs::remove_dir_all(&root).ok();
    }
}
