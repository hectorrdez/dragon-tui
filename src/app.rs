use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::agent::event::AgentEvent;
use crate::enrage::EnrageState;
use crate::harness::watcher::{HarnessEvent, HarnessWatcher};
use crate::interact::{self, Interact};
use crate::live::{Hub, LiveMsg};
use crate::panels::agents::{AgentInfo, AgentsPanel};
use crate::panels::detail::AgentDetail;
use crate::picker::{Picker, PickerQuestion, PickerResult};
use crate::theme::Status;
use crate::ui;

mod lifecycle;

use crate::confirm::ConfirmModal;
use crate::dialog::{DialogResult, NewConversationDialog};
use crate::session::store::{SessionMeta, SessionStore};

use crate::settings::SettingsScreen;
use crate::transition::{Direction, Transition};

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

/// `DRAGON_REDUCED_MOTION=1` turns transitions off; any other value keeps them.
fn reduced_motion_from_env(value: Option<&str>) -> bool {
    value == Some("1")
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
    /// Enrage transition sweep, while it runs. Any key skips it.
    pub transition: Option<Transition>,
    /// Reduced motion (env `DRAGON_REDUCED_MOTION=1`): no transition is started.
    pub reduced_motion: bool,
    /// Enrage mode state; `Some` only when a harness was found at startup.
    pub enrage: Option<EnrageState>,
    /// Whether the Enrage view replaces the main area.
    pub enrage_active: bool,
    harness_watcher: Option<HarnessWatcher>,
    harness_events: Option<UnboundedReceiver<HarnessEvent>>,
    /// Id of the conversation whose chat is shown in `messages`.
    pub active: Option<String>,
    /// Highlighted row of the Conversaciones panel.
    pub conv_selected: usize,
    /// Chats of conversations that are not the active one.
    chats: HashMap<String, Vec<ChatMessage>>,
    /// Sessions whose last chat message is an agent reply still being streamed.
    streaming: HashSet<String>,
    hub: Hub,
    /// Pending agent questions per session. While the active session has one,
    /// the picker takes every key (feature 034).
    pub pickers: HashMap<String, Picker>,
    /// Role pool and live sessions of the Enrage instances (feature 023).
    pub interact: Interact,
    /// Subscription usage monitors (feature 035).
    pub usage_claude: crate::usage::UsageMonitor,
    pub usage_codex: crate::usage::UsageMonitor,
    /// Yes/No modal for destructive actions (feature 037); takes every key while open.
    pub confirm: Option<ConfirmModal>,
    /// Sessions whose adapter was closed; their late live events are dropped.
    closed: HashSet<String>,
}

impl App {
    pub fn new() -> Self {
        let mut app = Self::with_store_root(SessionStore::default_root());
        app.reduced_motion =
            reduced_motion_from_env(std::env::var("DRAGON_REDUCED_MOTION").ok().as_deref());
        app
    }

    /// App that persists sessions under `store_root`, using the real adapters.
    pub fn with_store_root(store_root: PathBuf) -> Self {
        Self::with_hub(store_root, Hub::with_real_adapters())
    }

    /// App with an injected live hub (tests pass fake adapters).
    pub fn with_hub(store_root: PathBuf, hub: Hub) -> Self {
        Self {
            should_quit: false,
            focus: Focus::Chat,
            dialog: None,
            conversations: Vec::new(),
            notice: None,
            store_root,
            messages: Vec::new(),
            input: String::new(),
            scroll: 0,
            agents: AgentsPanel::new(Vec::new()),
            details: HashMap::new(),
            open_detail: None,
            settings: None,
            transition: None,
            reduced_motion: false,
            enrage: None,
            enrage_active: false,
            harness_watcher: None,
            harness_events: None,
            active: None,
            conv_selected: 0,
            chats: HashMap::new(),
            streaming: HashSet::new(),
            hub,
            pickers: HashMap::new(),
            interact: Interact::with_real_adapters(),
            confirm: None,
            closed: HashSet::new(),
            usage_claude: crate::usage::UsageMonitor::start(
                std::sync::Arc::new(crate::usage::ClaudeCodeUsageSource::new()),
                crate::usage::REFRESH_INTERVAL,
            ),
            usage_codex: crate::usage::UsageMonitor::start(
                std::sync::Arc::new(crate::usage::CodexUsageSource::new()),
                crate::usage::REFRESH_INTERVAL,
            ),
        }
    }

    /// Usage of the active conversation's agent; `None` unless it is subscription-based.
    pub fn active_usage(&self) -> Option<crate::usage::UsageSnapshot> {
        let id = self.active.as_ref()?;
        let agent = &self.conversations.iter().find(|c| &c.id == id)?.agent;
        if !crate::usage::is_subscription_agent(agent) {
            return None;
        }
        if crate::usage::is_codex_agent(agent) {
            self.usage_codex.snapshot()
        } else {
            self.usage_claude.snapshot()
        }
    }

    fn store(&self) -> SessionStore {
        SessionStore::new(self.store_root.clone())
    }

    /// Drains live events without blocking and applies them. Call once per loop turn.
    pub fn tick(&mut self) {
        for (session_id, msg) in self.hub.poll() {
            self.on_live(&session_id, msg);
        }
        self.interact.pump_into(self.enrage.as_mut());
    }

    fn on_live(&mut self, session_id: &str, msg: LiveMsg) {
        if self.closed.contains(session_id) {
            return;
        }
        match msg {
            LiveMsg::Event(event) => {
                if let Err(err) = self.store().append(session_id, &event) {
                    self.notice = Some(format!("no se pudo guardar el evento: {err}"));
                }
                self.on_agent_event(session_id, &event);
                if let AgentEvent::Text(text) = &event {
                    self.append_agent_text(session_id, text);
                }
                if let Some(question) = PickerQuestion::from_event(&event) {
                    self.pickers
                        .entry(session_id.to_string())
                        .or_default()
                        .push(question);
                    self.set_status(session_id, Status::Waiting);
                }
            }
            LiveMsg::Error(err) => {
                self.set_status(session_id, Status::Error);
                self.notice = Some(format!("{}: {err}", self.title_of(session_id)));
            }
        }
    }

    fn title_of(&self, session_id: &str) -> String {
        self.conversations
            .iter()
            .find(|c| c.id == session_id)
            .map(|c| c.title.clone())
            .unwrap_or_else(|| session_id.to_string())
    }

    fn set_status(&mut self, session_id: &str, status: Status) {
        if let Some(agent) = self.agents.agents.iter_mut().find(|a| a.id == session_id) {
            agent.status = status;
        }
        if let Some(buffer) = self.details.get_mut(session_id) {
            buffer.status = status;
        }
    }

    /// Chat of `session_id`: the visible one when active, else its stored copy.
    fn chat_mut(&mut self, session_id: &str) -> &mut Vec<ChatMessage> {
        if self.active.as_deref() == Some(session_id) {
            &mut self.messages
        } else {
            self.chats.entry(session_id.to_string()).or_default()
        }
    }

    /// Streaming `Text` chunks of one turn merge into a single agent message.
    fn append_agent_text(&mut self, session_id: &str, text: &str) {
        let continuing = self.streaming.contains(session_id);
        let chat = self.chat_mut(session_id);
        match chat.last_mut() {
            Some(last) if continuing && last.role == Role::Agent => last.text.push_str(text),
            _ => chat.push(ChatMessage {
                role: Role::Agent,
                text: text.to_string(),
            }),
        }
        self.streaming.insert(session_id.to_string());
    }

    /// Makes sure the agents panel lists the conversation, replaying its stored events.
    fn ensure_agent(&mut self, meta: &SessionMeta) {
        if self.details.contains_key(&meta.id) {
            return;
        }
        let model = if meta.model.is_empty() {
            meta.agent.clone()
        } else {
            meta.model.clone()
        };
        let info = AgentInfo::new(&meta.id, &meta.title, &model, Status::Idle);
        self.details
            .insert(info.id.clone(), AgentDetail::new(&info));
        self.agents.agents.push(info);
        if let Ok((_, events)) = self.store().load(&meta.id) {
            for event in events {
                self.on_agent_event(&meta.id, &event);
                if let AgentEvent::Text(text) = &event {
                    self.append_agent_text(&meta.id, text);
                }
            }
            self.streaming.remove(&meta.id);
            // Subagents of a replayed history are long gone.
            self.agents.clear_children(&meta.id);
        }
    }

    /// Shows the chat of conversation `id` and attaches it to the agents panel.
    fn activate(&mut self, id: &str) {
        if self.active.as_deref() == Some(id) {
            return;
        }
        let Some(meta) = self.conversations.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        if let Some(prev) = self.active.take() {
            let chat = std::mem::take(&mut self.messages);
            self.chats.insert(prev, chat);
        }
        self.messages = self.chats.remove(id).unwrap_or_default();
        self.active = Some(id.to_string());
        self.scroll = 0;
        self.ensure_agent(&meta);
    }

    /// Up/Down move the highlighted conversation, Enter opens it.
    fn on_conversations_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.conv_selected = self.conv_selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.conversations.is_empty() {
                    self.conv_selected = (self.conv_selected + 1).min(self.conversations.len() - 1);
                }
            }
            KeyCode::Enter => {
                if let Some(id) = self
                    .conversations
                    .get(self.conv_selected)
                    .map(|c| c.id.clone())
                {
                    self.activate(&id);
                }
            }
            _ => return false,
        }
        true
    }

    /// Enables Enrage when `dir` holds a harness, and starts watching it.
    /// Without a harness nothing changes.
    pub fn attach_harness(&mut self, dir: &Path) {
        let Some(state) = EnrageState::build(dir, &self.interact.pool) else {
            return;
        };
        let (watcher, events) = HarnessWatcher::spawn(dir.to_path_buf());
        self.enrage = Some(state);
        self.harness_watcher = Some(watcher);
        self.harness_events = Some(events);
    }

    /// Drains pending harness events without blocking. Called once per frame.
    pub fn poll_harness(&mut self) {
        let Some(events) = self.harness_events.as_mut() else {
            return;
        };
        while let Ok(event) = events.try_recv() {
            if let Some(enrage) = self.enrage.as_mut() {
                enrage.apply_harness_event(&event);
            }
        }
    }

    /// Flips Enrage on or off. Turning it on needs a harness; otherwise a notice says so.
    fn toggle_enrage(&mut self) {
        if self.enrage.is_none() {
            self.notice = Some("no harness en este directorio".into());
            return;
        }
        self.enrage_active = !self.enrage_active;
        let direction = if self.enrage_active {
            Direction::Enter
        } else {
            Direction::Exit
        };
        self.start_transition(direction);
    }

    /// Keys while Enrage is active: Esc leaves, Tab/BackTab move the focus,
    /// the rest goes to the focused pipeline column or role panel.
    fn on_enrage_key(&mut self, key: KeyEvent) {
        let Some(state) = self.enrage.as_mut() else {
            self.enrage_active = false;
            return;
        };
        let outcome = self.interact.handle_key(key, state);
        if let Some(notice) = outcome.notice {
            self.notice = Some(notice);
        }
        if outcome.consumed {
            return;
        }
        match key.code {
            KeyCode::Esc => self.enrage_active = false,
            KeyCode::Tab => state.cycle_focus(true),
            KeyCode::BackTab => state.cycle_focus(false),
            KeyCode::Char('q')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.should_quit = true
            }
            code => state.handle_key(code),
        }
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
        let id = meta.id.clone();
        self.conversations.insert(0, meta);
        self.conv_selected = 0;
        self.activate(&id);
    }

    /// Starts the Enrage sweep. Called by `toggle_enrage`. With reduced motion
    /// no sweep is started at all.
    pub fn start_transition(&mut self, direction: Direction) {
        if self.reduced_motion {
            self.transition = None;
            return;
        }
        self.transition = Some(Transition::new(direction, self.reduced_motion));
    }

    /// Advances the sweep by one tick; clears it once done. Called by the main
    /// loop each time a tick passes without input.
    pub fn tick_transition(&mut self) {
        let done = match self.transition.as_mut() {
            Some(transition) => {
                transition.advance();
                transition.is_done()
            }
            None => return,
        };
        if done {
            self.transition = None;
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if ctrl && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }
        // A notice lasts until the next key.
        self.notice = None;

        // Any other key skips the sweep and is consumed.
        if let Some(transition) = self.transition.as_mut() {
            transition.skip();
            self.transition = None;
            return;
        }

        if self.confirm.is_some() {
            self.on_confirm_key(key);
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

        if let Some(id) = self.active_picker_session() {
            self.on_picker_key(&id, key);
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

        // While typing to an instance or filling the spawn prompt, every key goes there.
        if self.enrage_active && self.interact.captures_input() {
            self.on_enrage_key(key);
            return;
        }
        // E toggles Enrage outside the chat input (or with Ctrl). Inside Enrage every key is routed there.
        let is_e = matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&'e'));
        if is_e && (ctrl || (!alt && (self.focus != Focus::Chat || self.enrage_active))) {
            self.toggle_enrage();
            return;
        }
        if self.enrage_active {
            self.on_enrage_key(key);
            return;
        }

        if self.on_lifecycle_key(key) {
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
            _ if self.focus == Focus::Conversations && self.on_conversations_key(key.code) => {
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

    /// Active session that has a question waiting, if any.
    fn active_picker_session(&self) -> Option<String> {
        let id = self.active.as_ref()?;
        self.pickers
            .get(id)
            .is_some_and(|p| !p.is_empty())
            .then(|| id.clone())
    }

    /// Picker of the active session, when it has a question waiting.
    pub fn active_picker(&self) -> Option<&Picker> {
        let id = self.active_picker_session()?;
        self.pickers.get(&id)
    }

    /// Feeds a key to the picker of `id`. A finished picker sends the answer to
    /// the agent as the next user message (see `picker` docs); Esc drops it.
    fn on_picker_key(&mut self, id: &str, key: KeyEvent) {
        let Some(picker) = self.pickers.get_mut(id) else {
            return;
        };
        match picker.handle_key(key) {
            PickerResult::Pending => {}
            PickerResult::Cancel => {
                self.pickers.remove(id);
                self.set_status(id, Status::Idle);
            }
            PickerResult::Answer(text) => {
                self.pickers.remove(id);
                if let Some(meta) = self.conversations.iter().find(|c| c.id == id).cloned() {
                    self.send_user_text(&meta, text);
                }
            }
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
        if mouse.kind != MouseEventKind::Down(MouseButton::Left)
            || self.confirm.is_some()
            || self.dialog.is_some()
        {
            return;
        }
        let (columns, _) = ui::layout(screen);
        if self.enrage_active {
            self.on_enrage_click(mouse, columns);
            return;
        }
        if self.settings.is_some() || self.open_detail.is_some() {
            return;
        }
        self.on_lifecycle_click(mouse, columns);
    }

    /// Left click in Enrage: focuses the pipeline or role panel and selects the clicked instance.
    fn on_enrage_click(&mut self, mouse: MouseEvent, columns: [Rect; 3]) {
        if self.interact.prompt.is_some() {
            return;
        }
        let main = Rect::new(
            columns[0].x,
            columns[0].y,
            columns[2].right() - columns[0].x,
            columns[0].height,
        );
        let Some(state) = self.enrage.as_mut() else {
            return;
        };
        let (view, _) = interact::split_main(main, state.selected_instance_id().is_some());
        state.click(view, mouse.column, mouse.row);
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

    /// Moves the input into the chat and hands it to the active conversation's
    /// adapter. Blank input is ignored; without a conversation a notice is shown.
    fn send(&mut self) {
        if self.input.trim().is_empty() {
            return;
        }
        let Some(meta) = self
            .active
            .as_ref()
            .and_then(|id| self.conversations.iter().find(|c| &c.id == id))
            .cloned()
        else {
            self.notice = Some("sin conversacion activa: Ctrl+N crea una".into());
            return;
        };
        let text = std::mem::take(&mut self.input);
        self.send_user_text(&meta, text);
    }

    /// Adds `text` to the chat of `meta` as a user message and hands it to its adapter.
    fn send_user_text(&mut self, meta: &SessionMeta, text: String) {
        self.chat_mut(&meta.id).push(ChatMessage {
            role: Role::User,
            text: text.clone(),
        });
        self.scroll = 0;
        self.streaming.remove(&meta.id);
        self.closed.remove(&meta.id);
        self.restore_agent_row(meta);
        self.notice = None;
        self.set_status(&meta.id, Status::Running);
        if let Err(err) = self.hub.send(meta, text) {
            self.set_status(&meta.id, Status::Error);
            self.notice = Some(format!("{}: {err}", meta.title));
        }
    }
}

#[cfg(test)]
impl App {
    /// Test-only: the three mock agents (with fake detail events) and two fake messages.
    pub fn seeded() -> Self {
        let mut app = Self::new();
        app.messages = vec![
            ChatMessage {
                role: Role::User,
                text: "revisa el adaptador de Codex".into(),
            },
            ChatMessage {
                role: Role::Agent,
                text:
                    "El evento ToolCall llega sin id, lo arreglo.\nListo: 2 tests nuevos en verde."
                        .into(),
            },
        ];
        app.agents = AgentsPanel::seeded();
        let seeded: Vec<AgentInfo> = app.agents.agents.clone();
        for info in seeded {
            app.details.insert(info.id.clone(), AgentDetail::new(&info));
            for event in crate::panels::detail::fake_events() {
                app.on_agent_event(&info.id, &event);
            }
        }
        // Seeded history is old news: no live subagent rows.
        app.agents.children.clear();
        app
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
    use crate::enrage::test_support::{FakeHarness, HISTORY};
    use crate::roles::pool::RolePool;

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
    fn starts_without_fake_data() {
        let app = App::new();
        assert!(app.messages.is_empty());
        assert!(app.agents.agents.is_empty());
        assert!(app.details.is_empty());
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
        assert!(app.messages.is_empty(), "newline must not send");
    }

    #[test]
    fn enter_without_conversation_sets_notice_and_keeps_input() {
        let mut app = App::new();
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.input, "hola");
        assert!(app.messages.is_empty());
        assert!(app.notice.is_some());
    }

    #[test]
    fn seeds_two_fake_messages() {
        let app = App::seeded();
        assert_eq!(app.messages.len(), 2);
        assert_eq!(app.messages[0].role, Role::User);
        assert_eq!(app.messages[1].role, Role::Agent);
    }

    #[test]
    fn enter_sends_and_clears_input() {
        let root = temp_store_root("enter-send");
        let mut app = live_app(&root, Vec::new(), None);
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.input, "");
        assert_eq!(app.messages.len(), 1);
        let last = app.messages.last().unwrap();
        assert_eq!(last.role, Role::User);
        assert_eq!(last.text, "hola");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn empty_enter_is_ignored() {
        let mut app = App::new();
        app.on_key(key(KeyCode::Enter));
        type_str(&mut app, "   ");
        app.on_key(key(KeyCode::Enter));
        assert!(app.messages.is_empty());
        assert!(app.notice.is_none());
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
        let mut app = App::seeded();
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
        let mut app = App::seeded();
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

    use crate::agent::adapter::{AgentAdapter, FakeAdapter};
    use crate::live::AdapterFactory;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct FakeFactory {
        events: Vec<AgentEvent>,
        fail: Option<String>,
    }

    impl AdapterFactory for FakeFactory {
        fn build(&self, _meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String> {
            match &self.fail {
                Some(err) => Err(err.clone()),
                None => Ok(Box::new(FakeAdapter::new(self.events.clone()))),
            }
        }
    }

    fn live_app(root: &std::path::Path, events: Vec<AgentEvent>, fail: Option<&str>) -> App {
        let factory = FakeFactory {
            events,
            fail: fail.map(String::from),
        };
        let mut app = App::with_hub(root.to_path_buf(), Hub::new(Arc::new(factory)));
        app.add_conversation(SessionMeta {
            id: "s1".into(),
            title: "demo".into(),
            agent: "strata".into(),
            model: "coder".into(),
            cwd: String::new(),
            created_at: 1,
        });
        app
    }

    fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(app) && Instant::now() < deadline {
            app.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn sending_with_fake_adapter_fills_chat_panel_and_jsonl() {
        let root = temp_store_root("live");
        let mut app = live_app(
            &root,
            vec![
                AgentEvent::Thinking("pienso".into()),
                AgentEvent::Text("hola ".into()),
                AgentEvent::Text("mundo".into()),
                AgentEvent::Usage {
                    input_tokens: 7,
                    output_tokens: 3,
                },
            ],
            None,
        );
        assert_eq!(app.agents.agents.len(), 1);
        type_str(&mut app, "ping");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.messages[0].role, Role::User);
        assert_eq!(app.messages[0].text, "ping");

        tick_until(&mut app, |a| a.agents.agents[0].output_tokens == 3);
        assert_eq!(app.messages.len(), 2, "chunks merge into one message");
        assert_eq!(app.messages[1].role, Role::Agent);
        assert_eq!(app.messages[1].text, "hola mundo");
        assert_eq!(app.agents.agents[0].input_tokens, 7);
        assert_eq!(app.details["s1"].reasoning, "pienso");

        let (_, stored) = SessionStore::new(root.clone()).load("s1").expect("load");
        assert_eq!(stored.len(), 4);
        assert!(app.notice.is_none());
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn new_turn_starts_a_new_agent_message() {
        let root = temp_store_root("turns");
        let mut app = live_app(&root, vec![AgentEvent::Text("a".into())], None);
        app.on_live("s1", LiveMsg::Event(AgentEvent::Text("a".into())));
        app.on_live("s1", LiveMsg::Event(AgentEvent::Text("b".into())));
        type_str(&mut app, "otra");
        app.on_key(key(KeyCode::Enter));
        app.on_live("s1", LiveMsg::Event(AgentEvent::Text("c".into())));
        let texts: Vec<&str> = app.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, vec!["ab", "otra", "c"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn spawn_error_sets_notice_without_panic() {
        let root = temp_store_root("err");
        let mut app = live_app(&root, Vec::new(), Some("no se encontro 'claude'"));
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        tick_until(&mut app, |a| a.notice.is_some());
        let notice = app.notice.clone().expect("notice");
        assert!(notice.contains("no se encontro 'claude'"), "{notice}");
        assert_eq!(app.agents.agents[0].status, Status::Error);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn tick_with_empty_channel_is_noop() {
        let mut app = App::with_store_root(temp_store_root("noop"));
        app.tick();
        assert!(app.messages.is_empty());
        assert!(app.notice.is_none());
    }

    #[test]
    fn selecting_a_stored_conversation_replays_its_events() {
        let root = temp_store_root("resume");
        let store = SessionStore::new(root.clone());
        let meta = SessionMeta {
            id: "old".into(),
            title: "vieja".into(),
            agent: "strata".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 1,
        };
        store.create(&meta).expect("create");
        store
            .append("old", &AgentEvent::Text("antes".into()))
            .expect("append");
        store
            .append(
                "old",
                &AgentEvent::Usage {
                    input_tokens: 2,
                    output_tokens: 1,
                },
            )
            .expect("append");

        let mut app = App::with_store_root(root.clone());
        app.load_conversations();
        app.on_key(key(KeyCode::BackTab)); // Chat -> Conversations
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.active.as_deref(), Some("old"));
        assert_eq!(app.messages.len(), 1);
        assert_eq!(app.messages[0].text, "antes");
        assert_eq!(app.agents.agents[0].input_tokens, 2);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// Adapter that emits `events` and records every message it receives.
    struct RecordingAdapter {
        events: Vec<AgentEvent>,
        sent: Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl AgentAdapter for RecordingAdapter {
        async fn start(&mut self) -> Result<crate::agent::adapter::EventStream, String> {
            Ok(Box::pin(futures::stream::iter(self.events.clone())))
        }
        async fn send(&mut self, message: String) -> Result<(), String> {
            self.sent.lock().unwrap().push(message);
            Ok(())
        }
        async fn stop(&mut self) -> Result<(), String> {
            Ok(())
        }
    }

    struct RecordingFactory {
        events: Vec<AgentEvent>,
        sent: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl AdapterFactory for RecordingFactory {
        fn build(&self, _meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String> {
            Ok(Box::new(RecordingAdapter {
                events: self.events.clone(),
                sent: self.sent.clone(),
            }))
        }
    }

    fn question_event(multi: bool) -> AgentEvent {
        use crate::agent::event::QuestionOption;
        AgentEvent::Question {
            id: "t-0".into(),
            header: "Base".into(),
            question: "Cual?".into(),
            options: vec![
                QuestionOption {
                    label: "PG".into(),
                    description: String::new(),
                },
                QuestionOption {
                    label: "SQLite".into(),
                    description: String::new(),
                },
            ],
            multi_select: multi,
        }
    }

    /// App with a recording adapter that asks `question_event`; the question is already pending.
    fn asking_app(tag: &str, multi: bool) -> (App, Arc<std::sync::Mutex<Vec<String>>>, PathBuf) {
        let root = temp_store_root(tag);
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let factory = RecordingFactory {
            events: vec![question_event(multi)],
            sent: sent.clone(),
        };
        let mut app = App::with_hub(root.clone(), Hub::new(Arc::new(factory)));
        app.add_conversation(SessionMeta {
            id: "s1".into(),
            title: "demo".into(),
            agent: "strata".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 1,
        });
        type_str(&mut app, "pregunta");
        app.on_key(key(KeyCode::Enter));
        tick_until(&mut app, |a| a.active_picker().is_some());
        (app, sent, root)
    }

    #[test]
    fn question_opens_picker_and_marks_agent_waiting() {
        let (app, _sent, root) = asking_app("q-open", false);
        assert!(app.active_picker().is_some());
        assert_eq!(app.agents.agents[0].status, Status::Waiting);
        let (_, stored) = SessionStore::new(root.clone()).load("s1").expect("load");
        assert!(
            stored
                .iter()
                .any(|e| matches!(e, AgentEvent::Question { .. }))
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn picker_captures_keys_instead_of_chat_input() {
        let (mut app, _sent, root) = asking_app("q-capture", false);
        app.on_key(key(KeyCode::Char('x')));
        assert!(app.input.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn enter_sends_answer_to_adapter_and_chat() {
        let (mut app, sent, root) = asking_app("q-answer", false);
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Enter));
        assert!(app.active_picker().is_none());
        assert_eq!(app.messages.last().unwrap().role, Role::User);
        assert_eq!(app.messages.last().unwrap().text, "Base: SQLite");
        assert_eq!(app.agents.agents[0].status, Status::Running);
        let deadline = Instant::now() + Duration::from_secs(5);
        while sent.lock().unwrap().len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let got = sent.lock().unwrap().clone();
        assert_eq!(
            got,
            vec!["pregunta".to_string(), "Base: SQLite".to_string()]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn multi_select_answer_joins_labels() {
        let (mut app, _sent, root) = asking_app("q-multi", true);
        app.on_key(key(KeyCode::Char(' ')));
        app.on_key(key(KeyCode::Char('2')));
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.messages.last().unwrap().text, "Base: PG, SQLite");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn esc_cancels_without_sending() {
        let (mut app, sent, root) = asking_app("q-esc", false);
        let before = app.messages.len();
        app.on_key(key(KeyCode::Esc));
        assert!(app.active_picker().is_none());
        assert_eq!(app.messages.len(), before);
        assert_eq!(app.agents.agents[0].status, Status::Idle);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(sent.lock().unwrap().len(), 1, "only the original prompt");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn replaying_stored_question_does_not_reopen_picker() {
        let root = temp_store_root("q-replay");
        let store = SessionStore::new(root.clone());
        let meta = SessionMeta {
            id: "old".into(),
            title: "vieja".into(),
            agent: "strata".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 1,
        };
        store.create(&meta).expect("create");
        store.append("old", &question_event(false)).expect("append");
        let mut app = App::with_store_root(root.clone());
        app.load_conversations();
        app.on_key(key(KeyCode::BackTab));
        app.on_key(key(KeyCode::Enter));
        assert!(app.active_picker().is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn sending_returns_scroll_to_bottom() {
        let root = temp_store_root("scroll");
        let mut app = live_app(&root, Vec::new(), None);
        app.on_key(key(KeyCode::PageUp));
        type_str(&mut app, "x");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.scroll, 0);
        std::fs::remove_dir_all(&root).ok();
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

    #[test]
    fn transition_ends_after_total_ticks() {
        let mut app = App::new();
        app.start_transition(Direction::Enter);
        for _ in 0..crate::transition::TOTAL_TICKS - 1 {
            app.tick_transition();
        }
        assert!(app.transition.is_some());
        app.tick_transition();
        assert!(app.transition.is_none());
    }

    #[test]
    fn key_skips_transition_and_is_consumed() {
        let mut app = App::new();
        app.start_transition(Direction::Exit);
        type_str(&mut app, "a");
        assert!(app.transition.is_none());
        assert_eq!(app.input, "", "the skipping key must not reach the chat");
    }

    #[test]
    fn ctrl_c_still_quits_during_transition() {
        let mut app = App::new();
        app.start_transition(Direction::Enter);
        app.on_key(with_mods(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
    }

    fn enrage_app(tag: &str, harness: &FakeHarness) -> App {
        let mut app = App::with_store_root(temp_store_root(tag));
        app.attach_harness(harness.path());
        app
    }

    /// Runs the sweep to its end by ticks, so the next key reaches the app.
    fn finish_transition(app: &mut App) {
        for _ in 0..crate::transition::TOTAL_TICKS {
            app.tick_transition();
        }
        assert!(app.transition.is_none());
    }

    #[test]
    fn e_without_harness_sets_notice_and_stays_off() {
        let mut app = App::with_store_root(temp_store_root("e-none"));
        app.attach_harness(&temp_store_root("e-none-dir"));
        assert!(app.enrage.is_none());
        app.on_key(key(KeyCode::Tab)); // Chat -> Agents
        app.on_key(key(KeyCode::Char('e')));
        assert!(!app.enrage_active);
        assert_eq!(app.notice.as_deref(), Some("no harness en este directorio"));
    }

    #[test]
    fn ctrl_e_without_harness_sets_notice() {
        let mut app = App::with_store_root(temp_store_root("ctrl-e-none"));
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(!app.enrage_active);
        assert!(app.notice.is_some());
    }

    #[test]
    fn plain_e_in_chat_types_and_does_not_toggle() {
        let fx = FakeHarness::new("chat-e", HISTORY);
        let mut app = enrage_app("chat-e", &fx);
        type_str(&mut app, "e");
        assert_eq!(app.input, "e");
        assert!(!app.enrage_active);
    }

    #[test]
    fn e_toggles_enrage_with_harness_outside_chat() {
        let fx = FakeHarness::new("toggle", HISTORY);
        let mut app = enrage_app("toggle", &fx);
        app.on_key(key(KeyCode::Tab)); // Chat -> Agents
        app.on_key(key(KeyCode::Char('e')));
        assert!(app.enrage_active);
        finish_transition(&mut app);
        app.on_key(key(KeyCode::Char('E')));
        assert!(!app.enrage_active);
    }

    #[test]
    fn ctrl_e_toggles_enrage_from_chat() {
        let fx = FakeHarness::new("ctrl-e", HISTORY);
        let mut app = enrage_app("ctrl-e", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.enrage_active);
    }

    #[test]
    fn esc_leaves_enrage() {
        let fx = FakeHarness::new("esc", HISTORY);
        let mut app = enrage_app("esc", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        app.on_key(key(KeyCode::Esc));
        assert!(!app.enrage_active);
        assert!(app.enrage.is_some(), "harness state is kept");
    }

    #[test]
    fn enrage_routes_keys_and_swallows_typing() {
        let fx = FakeHarness::new("route", HISTORY);
        let mut pool = RolePool::new();
        pool.spawn(crate::roles::Role::Programador, "claude", "haiku")
            .unwrap();
        pool.spawn(crate::roles::Role::Programador, "claude", "haiku")
            .unwrap();
        let mut app = App::with_store_root(temp_store_root("route"));
        app.enrage = EnrageState::build(fx.path(), &pool);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.enrage_active);
        finish_transition(&mut app);

        type_str(&mut app, "abc");
        assert!(app.input.is_empty(), "chat must not receive keys");

        app.on_key(key(KeyCode::Right));
        assert_eq!(app.enrage.as_ref().unwrap().view.cursor.column, 1);

        app.on_key(key(KeyCode::Tab)); // pipeline -> programador panel
        app.on_key(key(KeyCode::Right));
        let panel = &app.enrage.as_ref().unwrap().role_panels[0];
        assert_eq!(panel.selected_id(), Some("programador-2"));

        app.on_key(key(KeyCode::Tab)); // wraps back to the pipeline
        assert_eq!(app.enrage.as_ref().unwrap().focus, 0);
        assert!(!app.should_quit);
    }

    #[test]
    fn enrage_typing_goes_to_selected_instance_and_e_does_not_toggle() {
        use crate::roles::Role;
        let fx = FakeHarness::new("app-interact", HISTORY);
        let mut app = enrage_app("interact", &fx);
        app.interact.spawn(Role::Programador, "nope", "m1").ok();
        app.interact.pool.get("programador-1").expect("instance");
        let state = EnrageState::build(fx.path(), &app.interact.pool).unwrap();
        app.enrage = Some(state);
        app.enrage_active = true;
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Enter));
        assert!(app.interact.typing);
        app.on_key(key(KeyCode::Char('e')));
        assert!(app.enrage_active, "typing e must not leave Enrage");
        assert_eq!(app.interact.input, "e");
    }

    #[test]
    fn poll_harness_without_watch_is_noop() {
        let mut app = App::with_store_root(temp_store_root("poll"));
        app.poll_harness();
        assert!(app.enrage.is_none());
    }

    #[test]
    fn toggling_enrage_on_starts_enter_transition() {
        let fx = FakeHarness::new("tr-enter", HISTORY);
        let mut app = enrage_app("tr-enter", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.enrage_active);
        let transition = app.transition.expect("entering starts a sweep");
        assert_eq!(transition.direction, Direction::Enter);
    }

    #[test]
    fn toggling_enrage_off_starts_exit_transition() {
        let fx = FakeHarness::new("tr-exit", HISTORY);
        let mut app = enrage_app("tr-exit", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        app.on_key(key(KeyCode::Esc)); // skips the enter sweep; consumed, stays on
        assert!(app.transition.is_none(), "a key skips the sweep");
        assert!(app.enrage_active);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(!app.enrage_active);
        let transition = app.transition.expect("leaving starts a sweep");
        assert_eq!(transition.direction, Direction::Exit);
    }

    #[test]
    fn key_press_skips_enrage_transition_without_toggling() {
        let fx = FakeHarness::new("tr-skip", HISTORY);
        let mut app = enrage_app("tr-skip", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.transition.is_some());
        app.on_key(key(KeyCode::Tab));
        assert!(app.transition.is_none(), "the key skips the sweep");
        assert!(app.enrage_active, "the skipping key does not reach Enrage");
    }

    #[test]
    fn reduced_motion_yields_no_transition() {
        let fx = FakeHarness::new("tr-reduced", HISTORY);
        let mut app = enrage_app("tr-reduced", &fx);
        app.reduced_motion = true;
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.enrage_active, "Enrage still toggles");
        assert!(app.transition.is_none());
    }

    #[test]
    fn reduced_motion_env_value_must_be_one() {
        assert!(reduced_motion_from_env(Some("1")));
        assert!(!reduced_motion_from_env(Some("0")));
        assert!(!reduced_motion_from_env(None));
    }
}
