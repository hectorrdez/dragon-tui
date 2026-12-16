use std::collections::HashMap;
use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::agent::event::AgentEvent;
use crate::panels::agents::{AgentInfo, AgentsPanel};
use crate::panels::detail::{self, AgentDetail};
use crate::ui;

use crate::dialog::{DialogResult, NewConversationDialog};
use crate::session::store::{SessionMeta, SessionStore};

use crate::settings::SettingsScreen;

/// Lines moved by one PageUp / PageDown press.
pub const PAGE_LINES: u16 = 5;

/// Panel that currently receives focus. Tab cycles it forward, BackTab backward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Conversations,
    Chat,
    Agents,
}

impl Focus {
    pub fn cycle_forward(self) -> Self {
        match self {
            Focus::Conversations => Focus::Chat,
            Focus::Chat => Focus::Agents,
            Focus::Agents => Focus::Conversations,
        }
    }

    pub fn cycle_backward(self) -> Self {
        match self {
            Focus::Conversations => Focus::Agents,
            Focus::Chat => Focus::Conversations,
            Focus::Agents => Focus::Chat,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub text: String,
}

pub struct App {
    pub should_quit: bool,
    pub focus: Focus,
    pub messages: Vec<ChatMessage>,
    /// Text being composed in the chat input box. May contain '\n'.
    pub input: String,
    /// Lines scrolled up from the newest message (0 = bottom).
    pub scroll: u16,
    /// "Nueva conversacion" modal; while open it receives every key.
    pub dialog: Option<NewConversationDialog>,
    /// Sessions shown in the Conversaciones panel, newest first.
    pub conversations: Vec<SessionMeta>,
    /// Last persistence failure, if any.
    pub notice: Option<String>,
    store_root: PathBuf,
    pub agents: AgentsPanel,
    /// Per-agent detail buffers, keyed by agent id.
    pub details: HashMap<String, AgentDetail>,
    /// Id of the agent whose detail view is open, if any.
    pub open_detail: Option<String>,
    /// Ajustes screen, open while `Some`. It takes over keys and the main area.
    pub settings: Option<SettingsScreen>,
}

impl App {
    pub fn new() -> Self {
        Self::with_store_root(SessionStore::default_root())
    }

    /// App that persists sessions under `store_root`. Seeds the mock agents'
    /// detail buffers through the same path real events use.
    pub fn with_store_root(store_root: PathBuf) -> Self {
        let mut app = Self {
            should_quit: false,
            focus: Focus::Chat,
            dialog: None,
            conversations: Vec::new(),
            notice: None,
            store_root,
            // Fake history until the session layer exists.
            messages: vec![
                ChatMessage {
                    role: Role::User,
                    text: "revisa el adaptador de Codex".into(),
                },
                ChatMessage {
                    role: Role::Agent,
                    text: "El evento ToolCall llega sin id, lo arreglo.\nListo: 2 tests nuevos en verde."
                        .into(),
                },
            ],
            input: String::new(),
            scroll: 0,
            agents: AgentsPanel::seeded(),
            details: HashMap::new(),
            open_detail: None,
            settings: None,
        };
        // Seed each mock agent's detail buffer through the same path real events use.
        let seeded: Vec<AgentInfo> = app.agents.agents.clone();
        for info in seeded {
            app.details.insert(info.id.clone(), AgentDetail::new(&info));
            for event in detail::fake_events() {
                app.on_agent_event(&info.id, &event);
            }
        }
        app
    }

    /// Routes one event of agent `agent_id` to the panel counters and its detail buffer.
    pub fn on_agent_event(&mut self, agent_id: &str, event: &AgentEvent) {
        self.agents.apply_event(agent_id, event);
        if let Some(buffer) = self.details.get_mut(agent_id) {
            buffer.apply(event);
        }
    }

    /// Detail view of the open agent, when one is open.
    pub fn open_detail_view(&self) -> Option<&AgentDetail> {
        self.open_detail
            .as_ref()
            .and_then(|id| self.details.get(id))
    }

    /// Fills `conversations` with the sessions stored under the store root.
    pub fn load_conversations(&mut self) {
        self.conversations = SessionStore::new(self.store_root.clone())
            .list()
            .unwrap_or_default();
    }

    /// Persists a new session and lists it in the Conversaciones panel.
    fn add_conversation(&mut self, meta: SessionMeta) {
        if let Err(err) = SessionStore::new(self.store_root.clone()).create(&meta) {
            self.notice = Some(format!("no se pudo guardar la conversacion: {err}"));
        }
        self.conversations.insert(0, meta);
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if ctrl && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        if let Some(dialog) = self.dialog.as_mut() {
            match dialog.handle_key(key) {
                DialogResult::Pending => {}
                DialogResult::Cancel => self.dialog = None,
                DialogResult::Create(meta) => {
                    self.dialog = None;
                    self.add_conversation(meta);
                }
            }
            return;
        }

        if self.settings.is_some() {
            self.on_settings_key(key);
            return;
        }

        if self.open_detail.is_some() {
            self.on_detail_key(key.code);
            return;
        }

        if key.code == KeyCode::F(2) {
            self.settings = Some(SettingsScreen::open());
            return;
        }

        if ctrl && key.code == KeyCode::Char('n') {
            self.dialog = Some(NewConversationDialog::new());
            return;
        }

        match key.code {
            KeyCode::Tab => {
                self.focus = self.focus.cycle_forward();
                return;
            }
            KeyCode::BackTab => {
                self.focus = self.focus.cycle_backward();
                return;
            }
            KeyCode::Enter if self.focus == Focus::Agents => {
                self.open_selected_detail();
                return;
            }
            _ => {}
        }

        if self.focus == Focus::Chat {
            self.on_chat_key(key);
        } else if self.focus == Focus::Agents && self.agents.handle_key(key.code) {
            // Selection moved; handled by the panel.
        } else if key.code == KeyCode::Char('q') && !ctrl && !alt {
            self.should_quit = true;
        }
    }

    /// Keys while the settings screen is open: Esc or F2 closes it, Up/Down select.
    fn on_settings_key(&mut self, key: KeyEvent) {
        let Some(settings) = self.settings.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::F(2) => self.settings = None,
            KeyCode::Up => settings.select_prev(),
            KeyCode::Down => settings.select_next(),
            KeyCode::Char('q')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.should_quit = true
            }
            _ => {}
        }
    }

    /// Opens the detail view of the highlighted agent.
    fn open_selected_detail(&mut self) {
        let Some(agent) = self.agents.selected_agent() else {
            return;
        };
        let id = agent.id.clone();
        if self.details.contains_key(&id) {
            self.open_detail = Some(id);
        }
    }

    /// Keys while the detail view is open: Esc closes it, the rest go to the view.
    fn on_detail_key(&mut self, code: KeyCode) {
        if code == KeyCode::Esc {
            self.open_detail = None;
            return;
        }
        let Some(id) = self.open_detail.as_ref() else {
            return;
        };
        if let Some(buffer) = self.details.get_mut(id) {
            buffer.handle_key(code);
        }
    }

    /// Left click inside the Agents panel selects the row under the cursor and
    /// focuses the panel. `screen` is the full terminal area.
    pub fn on_mouse(&mut self, mouse: MouseEvent, screen: Rect) {
        if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
            return;
        }
        let (columns, _) = ui::layout(screen);
        if self
            .agents
            .handle_click(columns[2], mouse.column, mouse.row)
        {
            self.focus = Focus::Agents;
        }
    }

    fn on_chat_key(&mut self, key: KeyEvent) {
        let newline = key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter if newline => self.input.push('\n'),
            KeyCode::Enter => self.send(),
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.input.push(c)
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::PageUp => self.scroll = self.scroll.saturating_add(PAGE_LINES),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(PAGE_LINES),
            _ => {}
        }
    }

    /// Moves the input into the message list. Blank input is ignored.
    fn send(&mut self) {
        if self.input.trim().is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.input);
        self.messages.push(ChatMessage {
            role: Role::User,
            text,
        });
        self.scroll = 0;
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn with_mods(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn type_str(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn q_quits_outside_chat() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Tab)); // Chat -> Agents
        app.on_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
    }

    #[test]
    fn q_types_into_chat_input() {
        let mut app = App::new();
        assert_eq!(app.focus, Focus::Chat);
        app.on_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        assert_eq!(app.input, "q");
    }

    #[test]
    fn ctrl_c_quits_in_chat() {
        let mut app = App::new();
        app.on_key(with_mods(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
    }

    #[test]
    fn ctrl_c_quits_outside_chat() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Tab));
        app.on_key(with_mods(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
    }

    #[test]
    fn other_keys_do_not_quit() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Char('j')));
        assert!(!app.should_quit);
    }

    #[test]
    fn default_focus_is_chat() {
        let app = App::new();
        assert_eq!(app.focus, Focus::Chat);
    }

    #[test]
    fn seeds_two_fake_messages() {
        let app = App::new();
        assert_eq!(app.messages.len(), 2);
        assert_eq!(app.messages[0].role, Role::User);
        assert_eq!(app.messages[1].role, Role::Agent);
    }

    #[test]
    fn tab_cycles_focus_forward() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Agents);
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Conversations);
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Chat);
    }

    #[test]
    fn backtab_cycles_focus_backward() {
        let mut app = App::new();
        app.on_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Conversations);
        app.on_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Agents);
        app.on_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Chat);
    }

    #[test]
    fn tab_does_not_quit() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Tab));
        assert!(!app.should_quit);
    }

    #[test]
    fn typing_appends_to_input() {
        let mut app = App::new();
        type_str(&mut app, "hola");
        assert_eq!(app.input, "hola");
    }

    #[test]
    fn backspace_deletes_last_char() {
        let mut app = App::new();
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Backspace));
        assert_eq!(app.input, "hol");
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Backspace)); // extra presses on empty input are harmless
        assert_eq!(app.input, "");
    }

    #[test]
    fn shift_enter_and_alt_enter_insert_newline() {
        let mut app = App::new();
        type_str(&mut app, "a");
        app.on_key(with_mods(KeyCode::Enter, KeyModifiers::SHIFT));
        type_str(&mut app, "b");
        app.on_key(with_mods(KeyCode::Enter, KeyModifiers::ALT));
        type_str(&mut app, "c");
        assert_eq!(app.input, "a\nb\nc");
        assert_eq!(app.messages.len(), 2, "newline must not send");
    }

    #[test]
    fn enter_sends_and_clears_input() {
        let mut app = App::new();
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.input, "");
        assert_eq!(app.messages.len(), 3);
        let last = app.messages.last().unwrap();
        assert_eq!(last.role, Role::User);
        assert_eq!(last.text, "hola");
    }

    #[test]
    fn empty_enter_is_ignored() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.messages.len(), 2);
        type_str(&mut app, "   ");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.messages.len(), 2);
    }

    #[test]
    fn page_keys_scroll_messages() {
        let mut app = App::new();
        app.on_key(key(KeyCode::PageUp));
        assert_eq!(app.scroll, PAGE_LINES);
        app.on_key(key(KeyCode::PageUp));
        assert_eq!(app.scroll, PAGE_LINES * 2);
        app.on_key(key(KeyCode::PageDown));
        assert_eq!(app.scroll, PAGE_LINES);
        app.on_key(key(KeyCode::PageDown));
        app.on_key(key(KeyCode::PageDown));
        assert_eq!(app.scroll, 0, "scroll never goes below the bottom");
    }

    fn temp_store_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "dragon-tui-app-test-{}-{tag}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn ctrl_n_opens_dialog_and_dialog_captures_keys() {
        let mut app = App::with_store_root(temp_store_root("capture"));
        app.on_key(with_mods(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert!(app.dialog.is_some());
        type_str(&mut app, "abc");
        assert!(app.input.is_empty(), "chat must not receive keys");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Chat, "Tab goes to the dialog");
        assert!(!app.should_quit);
    }

    #[test]
    fn esc_closes_dialog_without_creating() {
        let root = temp_store_root("cancel");
        let mut app = App::with_store_root(root.clone());
        app.on_key(with_mods(KeyCode::Char('n'), KeyModifiers::CONTROL));
        app.on_key(key(KeyCode::Esc));
        assert!(app.dialog.is_none());
        assert!(app.conversations.is_empty());
        assert!(!root.exists());
    }

    #[test]
    fn create_persists_and_lists_conversation() {
        let root = temp_store_root("create");
        let mut app = App::with_store_root(root.clone());
        app.on_key(with_mods(KeyCode::Char('n'), KeyModifiers::CONTROL));
        app.on_key(key(KeyCode::Down)); // ClaudeCode
        app.on_key(key(KeyCode::Tab)); // Model
        type_str(&mut app, "sonnet");
        app.on_key(key(KeyCode::Tab)); // Cwd
        app.on_key(key(KeyCode::Tab)); // Title
        type_str(&mut app, "Plan");
        app.on_key(key(KeyCode::Tab)); // Create
        app.on_key(key(KeyCode::Enter));

        assert!(app.dialog.is_none());
        assert_eq!(app.conversations.len(), 1);
        let meta = app.conversations[0].clone();
        assert_eq!(meta.agent, "claude-code");
        assert_eq!(meta.model, "sonnet");
        assert_eq!(meta.title, "Plan");
        assert!(app.notice.is_none());

        let stored = SessionStore::new(root.clone()).list().expect("list");
        assert_eq!(stored, vec![meta]);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn load_conversations_reads_stored_sessions() {
        let root = temp_store_root("load");
        let store = SessionStore::new(root.clone());
        let meta = SessionMeta {
            id: "1".into(),
            title: "guardada".into(),
            agent: "codex".into(),
            model: String::new(),
            cwd: "/".into(),
            created_at: 5,
        };
        store.create(&meta).expect("create");

        let mut app = App::with_store_root(root.clone());
        app.load_conversations();
        assert_eq!(app.conversations, vec![meta]);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn arrows_move_agent_selection_when_agents_focused() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Tab)); // Chat -> Agents
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Char('j')));
        app.on_key(key(KeyCode::Char('j')));
        assert_eq!(app.agents.selected, 2, "clamped at last agent");
        app.on_key(key(KeyCode::Up));
        assert_eq!(app.agents.selected, 1);
        assert!(!app.should_quit);
    }

    #[test]
    fn left_click_in_agents_panel_selects_row() {
        let screen = Rect::new(0, 0, 100, 20);
        let mut app = App::new();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 80,
            row: 6,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(click, screen);
        assert_eq!(app.agents.selected, 1);
        assert_eq!(app.focus, Focus::Agents);
    }

    #[test]
    fn click_outside_agents_panel_is_ignored() {
        let screen = Rect::new(0, 0, 100, 20);
        let mut app = App::new();
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: 6,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(click, screen);
        assert_eq!(app.agents.selected, 0);
        assert_eq!(app.focus, Focus::Chat);
    }

    #[test]
    fn sending_returns_scroll_to_bottom() {
        let mut app = App::new();
        app.on_key(key(KeyCode::PageUp));
        type_str(&mut app, "x");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn f2_opens_and_esc_closes_settings() {
        let mut app = App::new();
        assert!(app.settings.is_none());
        app.on_key(key(KeyCode::F(2)));
        assert!(app.settings.is_some());
        app.on_key(key(KeyCode::Esc));
        assert!(app.settings.is_none());
    }

    #[test]
    fn f2_toggles_settings_closed() {
        let mut app = App::new();
        app.on_key(key(KeyCode::F(2)));
        app.on_key(key(KeyCode::F(2)));
        assert!(app.settings.is_none());
    }

    #[test]
    fn settings_swallow_typing_and_navigate_with_arrows() {
        let mut app = App::new();
        app.on_key(key(KeyCode::F(2)));
        type_str(&mut app, "abc");
        assert_eq!(app.input, "", "keys must not reach the chat input");
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.settings.as_ref().unwrap().selected, 2);
        app.on_key(key(KeyCode::Up));
        assert_eq!(app.settings.as_ref().unwrap().selected, 1);
    }

    #[test]
    fn q_quits_from_settings() {
        let mut app = App::new();
        app.on_key(key(KeyCode::F(2)));
        app.on_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
    }
}
