use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::actions::{self, Action, Launcher, SavePrompt, SaveResult};
use crate::agent::event::AgentEvent;
use crate::blocks::{self, Block, BlockState, HitTarget};
use crate::chat_polish::spinner_frame;
use crate::commands::{self, CommandAction};
use crate::completion;
use crate::config::AppConfig;
use crate::enrage::EnrageState;
use crate::enrage_viewer::{Content, PromptOutcome};
use crate::harness::watcher::{HarnessEvent, HarnessWatcher};
use crate::interact::{self, Interact};
use crate::live::{Hub, LiveMsg};
use crate::orchestrator;
use crate::panels::agents::{AgentInfo, AgentsPanel};
use crate::panels::detail::AgentDetail;
use crate::picker::{Picker, PickerQuestion, PickerResult};
use crate::text_input::{TextInput, is_text_key};
use crate::theme::Status;
use crate::ui;
use crate::viewer::Viewer;

mod lifecycle;
mod queue_ops;

use crate::confirm::ConfirmModal;
use crate::dialog::{DialogResult, NewConversationDialog};
use crate::session::store::{SessionMeta, SessionStore};

use crate::settings::SettingsScreen;
use crate::transition::{Direction, Transition};

/// Lines moved by one PageUp / PageDown press.
pub const PAGE_LINES: u16 = 5;

/// Lines moved by one mouse wheel notch (feature 048).
pub const WHEEL_LINES: u16 = 3;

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
    /// App-generated note (command results): drawn as a dim icon row (067).
    System,
    /// Inter-agent message (tell, ask, round, escalation): not the human's, so
    /// no user header and no user bar (088). Its origin is in `ChatMessage::peer`.
    Peer,
}

/// Kind of an inter-agent chat line (088).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerKind {
    /// `tell` between roles, or a message the orchestrator sends to an agent.
    Tell,
    /// `ask` of a role to the orchestrator.
    Ask,
    /// Patrol round the app sends to the orchestrator (086).
    Round,
    /// Question of an agent the orchestrator passes to the user (085).
    Escalation,
}

/// Origin of an inter-agent message: who sends it and who receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerMsg {
    pub kind: PeerKind,
    pub from: String,
    pub to: String,
}

impl PeerMsg {
    /// Text shown in the chat: the wire text without its routing prefix
    /// (`[de X]`, `[ASK de X]`, `[RONDA]`). The model still gets the prefix.
    pub fn body<'a>(&self, wire: &'a str) -> &'a str {
        let prefix = match self.kind {
            PeerKind::Tell => format!("[de {}]", self.from),
            PeerKind::Ask => format!("[ASK de {}]", self.from),
            PeerKind::Round => "[RONDA]".to_string(),
            PeerKind::Escalation => return wire,
        };
        match wire.strip_prefix(prefix.as_str()) {
            Some(rest) => rest.trim_start(),
            None => wire,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub blocks: Vec<Block>,
    /// Origin of a `Role::Peer` message (088).
    pub peer: Option<PeerMsg>,
}

impl ChatMessage {
    /// Message made of a single text block.
    pub fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            blocks: vec![Block::Text(text.into())],
            peer: None,
        }
    }

    /// Text blocks joined, without tool calls.
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A clickable chat span in screen coordinates, rebuilt on every render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenHit {
    pub rect: Rect,
    pub target: HitTarget,
}

/// Text field that can open the `/` skills or `@` files menu (063, 064): the chat
/// box, or the Enrage input being typed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuField {
    Chat,
    Interact,
}

/// Which dropdown a trigger word opens: `/` lists skills, `@` lists files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKind {
    Skills,
    Files,
}

/// The word before the cursor when it is a menu trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuWord {
    kind: MenuKind,
    /// Byte index where the word starts.
    start: usize,
    /// Text typed after the trigger.
    query: String,
}

pub struct App {
    pub should_quit: bool,
    pub focus: Focus,
    pub messages: Vec<ChatMessage>,
    /// Text being composed in the chat input box. May contain '\n'.
    pub input: TextInput,
    /// Skills cache and `/` dropdown state (feature 047).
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
    /// Reduced motion: no transition is started. On when the env
    /// `DRAGON_REDUCED_MOTION=1` is set or the Ajustes option is on (054).
    pub reduced_motion: bool,
    /// The env override alone; it wins over the Ajustes option.
    reduced_motion_env: bool,
    /// Enrage mode state; `Some` only when a harness was found at startup.
    pub enrage: Option<EnrageState>,
    /// Whether the Enrage view replaces the main area.
    pub enrage_active: bool,
    harness_watcher: Option<HarnessWatcher>,
    /// The harness state comes from a conversation folder, not the process cwd (046).
    conv_harness: bool,
    harness_events: Option<UnboundedReceiver<HarnessEvent>>,
    /// Id of the conversation whose chat is shown in `messages`.
    pub active: Option<String>,
    /// Highlighted row of the Conversaciones panel.
    pub conv_selected: usize,
    /// Chats of conversations that are not the active one.
    chats: HashMap<String, Vec<ChatMessage>>,
    /// Sessions whose last chat message is an agent reply still being streamed.
    streaming: HashSet<String>,
    /// Queued messages of the conversations (feature 071).
    queues: crate::queue::QueueSet,
    /// Selection and edit state of the queue panel of each conversation (072).
    pub queue_uis: HashMap<String, crate::queue_panel::QueueUi>,
    hub: Hub,
    /// Pending agent questions per session. While the active session has one,
    /// the picker takes every key (feature 034).
    pub pickers: HashMap<String, Picker>,
    /// Role pool and live sessions of the Enrage instances (feature 023).
    pub interact: Interact,
    /// Subscription usage monitors (feature 035).
    pub usage_claude: crate::usage::UsageMonitor,
    pub usage_codex: crate::usage::UsageMonitor,
    /// Gemini keeps no quota data locally, so this monitor has no source (feature 089).
    pub usage_gemini: crate::usage::UsageMonitor,
    /// Collapse state and focus of the chat blocks (feature 036).
    pub blocks: BlockState,
    /// Full-screen viewer opened by the Ver button.
    pub viewer: Option<Viewer>,
    /// Folder prompt of the Guardar button.
    pub save_prompt: Option<SavePrompt>,
    /// Opens files and copies to the clipboard; fake in tests.
    pub launcher: Box<dyn Launcher>,
    /// Default folder of Guardar; `None` = the user's Downloads.
    pub save_dir: Option<PathBuf>,
    /// Where agent content is written before opening it.
    pub temp_dir: PathBuf,
    /// Clickable chat spans of the last render.
    pub chat_hits: RefCell<Vec<ScreenHit>>,
    /// Width and height of the chat message area of the last render.
    pub chat_view: Cell<(u16, u16)>,
    /// "ir abajo" button of the chat in the last render; None when it is not shown (082).
    pub jump_button: Cell<Option<Rect>>,
    /// Narrator control of the chat title row in the last render (084); None when hidden.
    pub narrator_button: Cell<Option<Rect>>,
    /// Claude Code narrator, as in `config.json` (feature 084). Shown by the chat control.
    pub narrator: crate::config::Narrator,
    /// Stitch thumbnails of the chat; loaded on worker threads (057).
    pub thumbs: RefCell<crate::stitch::ThumbCache>,
    /// Where thumbnail PNGs come from (`<store_root>/stitch/<id>.png`).
    pub thumb_source: std::sync::Arc<dyn crate::stitch::ImageSource>,
    /// How the terminal shows images; text fallback unless the host sets it.
    pub image_support: crate::stitch::ImageSupport,
    /// Events of the conversation bound as orchestrator, waiting for `drive` (046).
    bound_events: Vec<(String, AgentEvent)>,
    /// Yes/No modal for destructive actions (feature 037); takes every key while open.
    pub confirm: Option<ConfirmModal>,
    /// Sessions whose adapter was closed; their late live events are dropped.
    closed: HashSet<String>,
    /// Skills found for the `/` dropdown, cached per (agent, cwd) (feature 047).
    pub skills: crate::skills::SkillCache,
    /// File list for the `@` dropdown, cached per cwd (feature 064).
    pub files: crate::files::FileCache,
    /// Highlighted row of the open dropdown.
    pub menu_selected: usize,
    /// Field, word start and kind of a menu the user closed with Esc.
    menu_dismissed: Option<(MenuField, usize, MenuKind)>,
}

impl App {
    pub fn new() -> Self {
        Self::with_store_root(SessionStore::default_root())
    }

    /// App that persists sessions under `store_root`, using the real adapters.
    pub fn with_store_root(store_root: PathBuf) -> Self {
        let hub = Hub::with_real_adapters_in(store_root.clone());
        Self::with_hub(store_root, hub)
    }

    /// App with an injected live hub (tests pass fake adapters).
    pub fn with_hub(store_root: PathBuf, hub: Hub) -> Self {
        let interact = Interact::with_real_adapters_in(store_root.clone());
        let stitch_dir = store_root.join("stitch");
        let reduced_motion_env =
            reduced_motion_from_env(std::env::var("DRAGON_REDUCED_MOTION").ok().as_deref());
        let app_config = AppConfig::load(&store_root).0;
        let reduced_motion_config = app_config.reduced_motion;
        let mut interact = interact;
        interact.chat_cfg = app_config.chat;
        interact.orch.patrol_enabled = app_config.patrol;
        interact.orch.autoclear_enabled = app_config.autoclear;
        interact.orch.autoclear_tokens = app_config.autoclear_tokens;
        interact.reduced_motion = reduced_motion_env || app_config.reduced_motion;
        Self {
            should_quit: false,
            focus: Focus::Chat,
            dialog: None,
            conversations: Vec::new(),
            notice: None,
            store_root,
            messages: Vec::new(),
            input: TextInput::new(),
            menu_selected: 0,
            scroll: 0,
            agents: AgentsPanel::new(Vec::new()),
            details: HashMap::new(),
            open_detail: None,
            settings: None,
            transition: None,
            reduced_motion: reduced_motion_env || reduced_motion_config,
            reduced_motion_env,
            enrage: None,
            enrage_active: false,
            harness_watcher: None,
            conv_harness: false,
            harness_events: None,
            active: None,
            conv_selected: 0,
            chats: HashMap::new(),
            streaming: HashSet::new(),
            queues: crate::queue::QueueSet::default(),
            queue_uis: HashMap::new(),
            hub,
            pickers: HashMap::new(),
            interact,
            confirm: None,
            closed: HashSet::new(),
            skills: crate::skills::SkillCache::new(),
            files: crate::files::FileCache::new(),
            menu_dismissed: None,
            usage_claude: crate::usage::UsageMonitor::start(
                std::sync::Arc::new(crate::usage::ClaudeCodeUsageSource::new()),
                crate::usage::REFRESH_INTERVAL,
            ),
            usage_codex: crate::usage::UsageMonitor::start(
                std::sync::Arc::new(crate::usage::CodexUsageSource::new()),
                crate::usage::REFRESH_INTERVAL,
            ),
            usage_gemini: crate::usage::UsageMonitor::fixed(None),
            blocks: BlockState::default(),
            viewer: None,
            save_prompt: None,
            launcher: Box::new(actions::SystemLauncher),
            save_dir: None,
            temp_dir: actions::app_temp_dir(),
            chat_hits: RefCell::new(Vec::new()),
            chat_view: Cell::new((60, 20)),
            jump_button: Cell::new(None),
            narrator_button: Cell::new(None),
            narrator: app_config.narrator,
            thumbs: RefCell::new(crate::stitch::ThumbCache::new()),
            thumb_source: std::sync::Arc::new(crate::stitch::DirSource(stitch_dir)),
            image_support: crate::stitch::ImageSupport::None,
            bound_events: Vec::new(),
        }
    }

    /// Usage for agent kind `agent` (feature 080): Codex agents read the Codex
    /// monitor, other subscription agents the Claude one. `None` for agents
    /// without a subscription, and while the source never had data (old data is
    /// returned marked `stale`).
    pub fn usage_for(&self, agent: &str) -> Option<crate::usage::UsageSnapshot> {
        if !crate::usage::is_subscription_agent(agent) {
            return None;
        }
        if crate::usage::is_gemini_agent(agent) {
            self.usage_gemini.snapshot()
        } else if crate::usage::is_codex_agent(agent) {
            self.usage_codex.snapshot()
        } else {
            self.usage_claude.snapshot()
        }
    }

    /// Usage of the active conversation's agent; `None` unless it is subscription-based.
    pub fn active_usage(&self) -> Option<crate::usage::UsageSnapshot> {
        let id = self.active.as_ref()?;
        let agent = &self.conversations.iter().find(|c| &c.id == id)?.agent;
        self.usage_for(agent)
    }

    fn store(&self) -> SessionStore {
        SessionStore::new(self.store_root.clone())
    }

    /// Drains live events without blocking and applies them. Call once per loop turn.
    pub fn tick(&mut self) {
        self.skills.poll();
        self.files.poll();
        // The loop redraws every turn, so applying loads is all a refresh needs.
        self.thumbs.get_mut().poll();
        if let Some(field) = self.menu_field()
            && let Some(word) = self.menu_word(field)
        {
            match word.kind {
                MenuKind::Skills => {
                    let (agent, cwd) = self.skill_target();
                    self.skills.request(agent, &cwd);
                }
                MenuKind::Files => self.files.request(&self.session_cwd()),
            }
        }
        for (session_id, msg) in self.hub.poll() {
            self.on_live(&session_id, msg);
        }
        let extra = std::mem::take(&mut self.bound_events);
        self.interact.pump_into_with(self.enrage.as_mut(), extra);
        self.flush_orchestrator_outbox();
        self.pump_queues();
        self.settle_finished_turns();
    }

    /// Adapters report no turn-end event, so a `Running` conversation whose hub
    /// session is no longer busy goes back to `Idle` (feature 093).
    fn settle_finished_turns(&mut self) {
        let finished: Vec<String> = self
            .agents
            .agents
            .iter()
            .filter(|a| a.status == Status::Running && !self.hub.is_busy(&a.id))
            .filter(|a| self.conversations.iter().any(|c| c.id == a.id))
            .map(|a| a.id.clone())
            .collect();
        for id in finished {
            self.set_status(&id, Status::Idle);
        }
    }

    /// Hands the orchestrator's messages to the bound conversation's agent (046).
    fn flush_orchestrator_outbox(&mut self) {
        let texts = self.interact.orch.take_outbox();
        if texts.is_empty() {
            return;
        }
        let Some(id) = self.interact.orch.bound().map(str::to_string) else {
            return;
        };
        if !self.conversations.iter().any(|c| c.id == id) {
            self.notice = Some("orquestador: la conversacion ya no existe".into());
            self.interact.orch.requeue(texts);
            return;
        }
        // The queue keeps them in order behind what the user already sent.
        let rest = self.queue_silent(&id, texts);
        if !rest.is_empty() {
            self.notice = Some("orquestador: cola llena, se reintenta".into());
            self.interact.orch.requeue(rest);
        }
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
                if self.interact.bound_orchestrator()
                    && self.interact.orch.bound() == Some(session_id)
                {
                    self.bound_events
                        .push((session_id.to_string(), event.clone()));
                }
                self.on_agent_event(session_id, &event);
                self.apply_to_chat(session_id, &event);
                if let Some(question) = PickerQuestion::from_event(&event) {
                    self.pickers
                        .entry(session_id.to_string())
                        .or_default()
                        .push(question);
                    self.set_status(session_id, Status::Waiting);
                }
            }
            LiveMsg::Sent => self.on_queue_sent(session_id),
            LiveMsg::Error(err) => {
                if self.on_queue_error(session_id, &err) {
                    return;
                }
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

    /// Reflects an agent event in the chat: text chunks of one turn merge into
    /// a single agent message; tool calls become blocks, their results are
    /// matched by id.
    fn apply_to_chat(&mut self, session_id: &str, event: &AgentEvent) {
        match event {
            AgentEvent::ContextCleared => {
                self.chat_mut(session_id).push(ChatMessage::new(
                    Role::System,
                    lifecycle::CONTEXT_CLEARED_LABEL,
                ));
            }
            AgentEvent::Text(text) => {
                self.append_agent_block(session_id, |blocks| match blocks.last_mut() {
                    Some(Block::Text(t)) => t.push_str(text),
                    _ => blocks.push(Block::Text(text.clone())),
                })
            }
            AgentEvent::ToolCall { id, name, args } => {
                self.append_agent_block(session_id, |blocks| {
                    blocks.push(Block::Tool {
                        id: id.clone(),
                        name: name.clone(),
                        args: args.clone(),
                        result: None,
                    })
                })
            }
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
                cost_usd,
                ..
            } => {
                let model = self
                    .agents
                    .agents
                    .iter()
                    .find(|a| a.id == session_id)
                    .map(|a| a.model.clone())
                    .unwrap_or_default();
                // The report belongs to the turn being answered.
                if let Some(last) = self
                    .chat_mut(session_id)
                    .last_mut()
                    .filter(|m| m.role == Role::Agent)
                {
                    blocks::add_usage(
                        &mut last.blocks,
                        &model,
                        *input_tokens,
                        *output_tokens,
                        *cost_usd,
                    );
                }
            }
            AgentEvent::ToolResult {
                id,
                output,
                is_error,
            } => {
                let chat = self.chat_mut(session_id);
                let slot = chat
                    .iter_mut()
                    .rev()
                    .flat_map(|m| m.blocks.iter_mut().rev())
                    .find_map(|b| match b {
                        Block::Tool {
                            id: tid, result, ..
                        } if tid == id => Some(result),
                        _ => None,
                    });
                if let Some(slot) = slot {
                    *slot = Some((output.clone(), *is_error));
                }
            }
            _ => {}
        }
    }

    fn append_agent_block(&mut self, session_id: &str, edit: impl FnOnce(&mut Vec<Block>)) {
        let continuing = self.streaming.contains(session_id);
        let chat = self.chat_mut(session_id);
        match chat.last_mut() {
            Some(last) if continuing && last.role == Role::Agent => edit(&mut last.blocks),
            _ => {
                let mut message = ChatMessage {
                    role: Role::Agent,
                    blocks: Vec::new(),
                    peer: None,
                };
                edit(&mut message.blocks);
                chat.push(message);
            }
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
        let mut info = AgentInfo::new(&meta.id, &meta.title, &model, Status::Idle);
        info.agent = meta.agent.clone();
        info.yolo = AppConfig::load(&self.store_root).0.is_yolo(&meta.agent);
        self.details
            .insert(info.id.clone(), AgentDetail::new(&info));
        self.agents.agents.push(info);
        if let Ok((_, events)) = self.store().load(&meta.id) {
            for event in events {
                self.on_agent_event(&meta.id, &event);
                self.apply_to_chat(&meta.id, &event);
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
        if self.interact.bound_orchestrator() {
            self.leave_enrage();
        }
        if let Some(prev) = self.active.take() {
            let chat = std::mem::take(&mut self.messages);
            self.chats.insert(prev, chat);
        }
        self.messages = self.chats.remove(id).unwrap_or_default();
        self.active = Some(id.to_string());
        self.skills.invalidate();
        self.files.invalidate();

        self.menu_selected = 0;
        self.menu_dismissed = None;
        self.scroll = 0;
        self.blocks.focus = None;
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
        if let Some(events) = self.harness_events.as_mut() {
            while let Ok(event) = events.try_recv() {
                if let Some(enrage) = self.enrage.as_mut() {
                    enrage.apply_harness_event(&event);
                }
            }
        }
        // Feature files the viewer shows are re-read when their mtime moves.
        if let Some(enrage) = self.enrage.as_mut() {
            enrage.refresh_viewer();
        }
    }

    /// Flips Enrage on or off. Turning it on from an active conversation looks
    /// for the harness in that conversation's folder and makes the conversation
    /// the orchestrator (046); without one it uses the harness of the process
    /// directory and launches an orchestrator instance.
    fn toggle_enrage(&mut self) {
        if self.enrage_active {
            self.leave_enrage();
            self.start_transition(Direction::Exit);
            return;
        }
        let meta = self
            .active
            .as_ref()
            .and_then(|id| self.conversations.iter().find(|c| &c.id == id))
            .cloned();
        match meta {
            Some(meta) => {
                if !self.bind_conversation_orchestrator(&meta) {
                    return;
                }
            }
            None => {
                if self.enrage.is_none() {
                    self.notice = Some("no harness en este directorio".into());
                    return;
                }
                self.enrage_active = true;
                self.ensure_orchestrator();
            }
        }
        self.enrage_active = true;
        self.start_transition(Direction::Enter);
    }

    /// Turns Enrage off and releases a conversation bound as orchestrator.
    fn leave_enrage(&mut self) {
        self.enrage_active = false;
        let was_bound = self.interact.bound_orchestrator();
        self.interact.release_conversation();
        if was_bound && self.conv_harness {
            self.restore_process_harness();
        }
    }

    /// Drops a harness taken from a conversation folder (and its watcher) and
    /// detects the one of the process directory again (046).
    fn restore_process_harness(&mut self) {
        self.conv_harness = false;
        self.enrage = None;
        self.harness_watcher = None;
        self.harness_events = None;
        if let Ok(cwd) = std::env::current_dir() {
            self.attach_harness(&cwd);
        }
    }

    /// Detects the harness in the conversation's folder and binds the
    /// conversation as orchestrator. False (with a notice) without a harness.
    fn bind_conversation_orchestrator(&mut self, meta: &SessionMeta) -> bool {
        let dir = self.session_cwd();
        if self.enrage.as_ref().is_none_or(|e| e.dir() != dir) {
            self.attach_harness(&dir);
            self.conv_harness = self.enrage.as_ref().is_some_and(|e| e.dir() == dir);
        }
        if self.enrage.as_ref().is_none_or(|e| e.dir() != dir) {
            self.notice = Some("no harness en este directorio".into());
            return false;
        }
        // One orchestrator only: a launched instance gives way to the conversation.
        let launched: Vec<String> = self
            .interact
            .pool
            .by_role(crate::roles::Role::Orquestador)
            .iter()
            .map(|i| i.id.clone())
            .collect();
        for id in launched {
            if let Err(err) = self.interact.close(&id) {
                self.notice = Some(format!("orquestador: no se pudo cerrar {id}: {err}"));
                return false;
            }
        }
        if let Some(state) = self.enrage.as_mut() {
            state.sync_pool(&self.interact.pool);
        }
        self.interact
            .bind_conversation(&meta.id, &meta.agent, &meta.model, &dir);
        true
    }

    /// Creates and launches the orchestrator when Enrage has none (idempotent).
    /// A launch failure becomes a notice; `r` retries it.
    fn ensure_orchestrator(&mut self) {
        let Some(state) = self.enrage.as_mut() else {
            return;
        };
        let config = crate::config::AppConfig::load(&self.store_root).0;
        let available = |id: &str| {
            crate::orchestrator::executable_of(id)
                .is_none_or(|exe| crate::agent::which::resolve_exe(exe).is_some())
        };
        if let Err(err) =
            crate::orchestrator::ensure(&mut self.interact, state, &config, &available)
        {
            self.notice = Some(format!("orquestador: {err}"));
        }
    }

    /// Keys while Enrage is active: Esc leaves, Tab/BackTab move the focus,
    /// the rest goes to the focused pipeline column or role panel.
    fn on_enrage_key(&mut self, key: KeyEvent) {
        if self.on_menu_key(key) {
            return;
        }
        self.on_enrage_key_inner(key);
        self.after_menu_key();
    }

    fn on_enrage_key_inner(&mut self, key: KeyEvent) {
        if self.on_enrage_block_key(key) {
            return;
        }
        let Some(state) = self.enrage.as_mut() else {
            self.leave_enrage();
            return;
        };
        if state.viewer.prompting() {
            match state.viewer.prompt_key(key) {
                PromptOutcome::Submit(path) => {
                    if let Err(err) = state.open_file(&path) {
                        self.notice = Some(err);
                    }
                }
                PromptOutcome::Pending | PromptOutcome::Cancel => {}
            }
            return;
        }
        let outcome = self.interact.handle_key(key, state);
        if let Some(notice) = outcome.notice {
            self.notice = Some(notice);
        }
        if outcome.confirm.is_some() {
            self.confirm = outcome.confirm;
        }
        if outcome.consumed {
            return;
        }
        match key.code {
            KeyCode::Esc => self.leave_enrage(),
            KeyCode::Tab => state.cycle_focus(true),
            KeyCode::BackTab => state.cycle_focus(false),
            KeyCode::Char('q')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.should_quit = true
            }
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                state.viewer.open_prompt()
            }
            KeyCode::Enter if !state.viewer_focus && state.focus == 0 => {
                let assigned = state.selected_card_id().and_then(|card| {
                    self.interact
                        .pool
                        .list()
                        .iter()
                        .find(|i| i.feature.as_deref() == Some(card.as_str()))
                        .map(|i| i.id.clone())
                });
                match assigned {
                    Some(id) if state.open_instance(&id) => state.focus_viewer(),
                    _ => {
                        if let Some(notice) = state.handle_key(KeyCode::Enter) {
                            self.notice = Some(notice);
                        }
                    }
                }
            }
            code => {
                if let Some(notice) = state.handle_key(code) {
                    self.notice = Some(notice);
                }
            }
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
        self.load_saved_queues();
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

        if let Some(viewer) = self.viewer.as_mut() {
            if viewer.handle_key(key) {
                self.viewer = None;
            }
            return;
        }
        if let Some(prompt) = self.save_prompt.as_mut() {
            match prompt.handle_key(key) {
                SaveResult::Pending => {}
                SaveResult::Cancel => self.save_prompt = None,
                SaveResult::Done(result) => {
                    self.save_prompt = None;
                    self.notice = Some(match result {
                        Ok(path) => format!("guardado: {}", path.display()),
                        Err(err) => err,
                    });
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
            self.settings = Some(SettingsScreen::open(self.store_root.clone()));
            return;
        }

        if ctrl && key.code == KeyCode::Char('n') {
            self.dialog = Some(NewConversationDialog::new());
            return;
        }

        // While typing to an instance or filling the spawn prompt, every key goes there.
        let prompting = self.enrage.as_ref().is_some_and(|e| e.viewer.prompting());
        if self.enrage_active && (self.interact.captures_input() || prompting) {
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

        // Alt+M cycles the Claude Code narrator in a Claude Code conversation (feature 084).
        if alt && key.code == KeyCode::Char('m') && self.active_agent() == Some("claude-code") {
            self.cycle_narrator();
            return;
        }

        if self.on_menu_key(key) {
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

    /// Bracketed paste (feature 070): the text goes into the field that would
    /// take typed keys, at the cursor. Nothing is sent or confirmed; the `/` and
    /// `@` menus refresh with the new text.
    pub fn on_paste(&mut self, text: &str) {
        if self.transition.is_some() || self.confirm.is_some() {
            return;
        }
        let truncated = if let Some(dialog) = self.dialog.as_mut() {
            dialog.paste(text)
        } else if self.viewer.is_some() {
            return;
        } else if let Some(prompt) = self.save_prompt.as_mut() {
            prompt.paste(text)
        } else if let Some(id) = self.active_picker_session() {
            self.pickers
                .get_mut(&id)
                .is_some_and(|picker| picker.paste(text))
        } else if let Some(settings) = self.settings.as_mut() {
            settings.paste(text)
        } else if self.open_detail.is_some() {
            return;
        } else if self.enrage_active {
            self.enrage_paste(text)
        } else if self.focus == Focus::Chat {
            self.input.paste(text)
        } else {
            return;
        };
        if truncated {
            self.notice = Some(format!(
                "pegado recortado a {} caracteres",
                crate::text_input::PASTE_MAX_CHARS
            ));
        }
        self.after_menu_key();
    }

    /// Paste into Enrage: the file path prompt, else the typed line. Other
    /// Enrage views take no text.
    fn enrage_paste(&mut self, text: &str) -> bool {
        let Some(state) = self.enrage.as_mut() else {
            return false;
        };
        if state.viewer.prompting() {
            return state.viewer.paste(text);
        }
        self.interact.paste(text)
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

    /// Reduced motion follows the Ajustes option live (054); the env override
    /// keeps it on whatever the option says.
    fn sync_reduced_motion(&mut self) {
        if let Some(settings) = self.settings.as_ref() {
            self.reduced_motion = self.reduced_motion_env || settings.reduced_motion();
            // The chat options apply live to all three chats (feature 067).
            self.interact.chat_cfg = settings.config.chat;
            self.interact.orch.patrol_enabled = settings.config.patrol;
            self.interact.orch.autoclear_enabled = settings.config.autoclear;
            self.interact.orch.autoclear_tokens = settings.config.autoclear_tokens;
            self.narrator = settings.config.narrator;
        }
        self.interact.reduced_motion = self.reduced_motion;
    }

    /// Agent kind of the active conversation, if any.
    pub fn active_agent(&self) -> Option<&str> {
        let id = self.active.as_deref()?;
        self.conversations
            .iter()
            .find(|meta| meta.id == id)
            .map(|meta| meta.agent.as_str())
    }

    /// Cycles the narrator (automatic, on, off) and saves it to `config.json`.
    /// Only the Claude Code control calls it; the setting is read on every turn.
    fn cycle_narrator(&mut self) {
        let mut config = AppConfig::load(&self.store_root).0;
        config.narrator = config.narrator.step(1);
        self.narrator = config.narrator;
        self.notice = Some(match config.save(&self.store_root) {
            Ok(()) => format!("narrador de Claude: {}", config.narrator.label()),
            Err(err) => format!("no se pudo guardar config.json: {err}"),
        });
    }

    /// Keys while the settings screen is open: Esc or F2 closes it, Up/Down select.
    fn on_settings_key(&mut self, key: KeyEvent) {
        let Some(settings) = self.settings.as_mut() else {
            return;
        };
        if settings.is_editing() {
            settings.edit_key(key);
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::F(2) => self.settings = None,
            KeyCode::Up => settings.select_prev(),
            KeyCode::Down => settings.select_next(),
            KeyCode::Tab => settings.toggle_field(),
            KeyCode::PageUp => settings.page(-1),
            KeyCode::PageDown => settings.page(1),
            KeyCode::Left if settings.arrows_cycle() => settings.step(-1),
            KeyCode::Right if settings.arrows_cycle() => settings.step(1),
            KeyCode::Enter => settings.activate(),
            KeyCode::Char('q')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.should_quit = true
            }
            _ => {}
        }
        self.sync_reduced_motion();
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

    /// Mouse entry point. A left click selects what is under the cursor; the
    /// wheel scrolls the view (feature 048). `screen` is the full terminal area.
    pub fn on_mouse(&mut self, mouse: MouseEvent, screen: Rect) {
        if self.confirm.is_some() || self.dialog.is_some() {
            return;
        }
        let (columns, _) = ui::layout(screen);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => self.on_left_click(mouse, columns),
            MouseEventKind::ScrollUp => self.on_wheel(mouse, columns, true),
            MouseEventKind::ScrollDown => self.on_wheel(mouse, columns, false),
            _ => {}
        }
    }

    /// Left click inside the Agents panel selects the row under the cursor and
    /// focuses the panel.
    fn on_left_click(&mut self, mouse: MouseEvent, columns: [Rect; 3]) {
        if self.enrage_active {
            self.on_enrage_click(mouse, columns);
            return;
        }
        if self.settings.is_some() || self.open_detail.is_some() {
            return;
        }
        // The "ir abajo" button of the chat, as drawn last frame (feature 082).
        if self
            .jump_button
            .get()
            .is_some_and(|rect| rect.contains(Position::new(mouse.column, mouse.row)))
        {
            self.scroll = 0;
            return;
        }
        // The narrator control of the chat title, as drawn last frame (feature 084).
        if self
            .narrator_button
            .get()
            .is_some_and(|rect| rect.contains(Position::new(mouse.column, mouse.row)))
        {
            self.cycle_narrator();
            return;
        }
        if self.on_chat_click(mouse.column, mouse.row) {
            return;
        }
        if !self.modal_open() && self.on_queue_click(mouse.column, mouse.row, columns[1]) {
            return;
        }
        if self.on_chat_input_click(mouse, columns) {
            return;
        }
        self.on_lifecycle_click(mouse, columns);
    }

    /// Mouse wheel (`up` = towards older content, like PageUp). Routed in the
    /// same order as `on_key`: the full-screen viewer, settings, the agent
    /// detail, then the Enrage view under the cursor or else the chat.
    /// Confirm and dialog block it (see `on_mouse`).
    fn on_wheel(&mut self, mouse: MouseEvent, columns: [Rect; 3], up: bool) {
        let lines = usize::from(WHEEL_LINES);
        if let Some(viewer) = self.viewer.as_mut() {
            if up {
                viewer.scroll_up(lines);
            } else {
                viewer.scroll_down(lines);
            }
            return;
        }
        if self.save_prompt.is_some() {
            return;
        }
        if let Some(settings) = self.settings.as_mut() {
            // Scrolls the view; the selection stays where it is (feature 073).
            if !settings.is_editing() {
                let lines = WHEEL_LINES as isize;
                settings.scroll_by(if up { -lines } else { lines });
            }
            return;
        }
        if let Some(id) = self.open_detail.as_ref() {
            if let Some(detail) = self.details.get_mut(id) {
                if up {
                    detail.scroll_reasoning_up(lines);
                } else {
                    detail.scroll_reasoning_down(lines);
                }
            }
            return;
        }
        if self.enrage_active {
            self.on_enrage_wheel(mouse, columns, up);
            return;
        }
        self.scroll_chat(up, WHEEL_LINES);
    }

    /// Wheel in Enrage: scrolls the orchestrator panel when it is under the
    /// cursor, else a pipeline column, else the file or session tab of the viewer. Focus and selection do
    /// not change; nothing moves anywhere else.
    fn on_enrage_wheel(&mut self, mouse: MouseEvent, columns: [Rect; 3], up: bool) {
        if self.interact.prompt.is_some() {
            return;
        }
        let lines = usize::from(WHEEL_LINES);
        let point = ratatui::layout::Position::new(mouse.column, mouse.row);
        if orchestrator_panel(columns).contains(point) {
            // Up = older rows (offset grows); down = newer, never below the tail.
            let id = self.interact.orchestrator_id().unwrap_or_default();
            self.interact.scroll_transcript(&id, up, lines);
            return;
        }
        let Some(state) = self.enrage.as_mut() else {
            return;
        };
        if state.wheel_pipeline(enrage_main(columns), mouse.column, mouse.row, up, lines) {
            return;
        }
        let Some(id) = state.wheel(enrage_main(columns), mouse.column, mouse.row, up, lines) else {
            return;
        };
        // Over the transcript of the session it scrolls the chat, as in the
        // normal one; over the agent detail on top, its reasoning.
        if self
            .enrage_chat_at(columns, point)
            .is_some_and(|(chat_id, _, _)| chat_id == id)
        {
            self.interact.scroll_transcript(&id, up, lines);
            return;
        }
        if let Some(detail) = self.interact.details.get_mut(&id) {
            if up {
                detail.scroll_reasoning_up(lines);
            } else {
                detail.scroll_reasoning_down(lines);
            }
        }
    }

    /// Moves the chat view `lines` towards older messages (`up`) or towards the
    /// newest ones. Never below the bottom.
    fn scroll_chat(&mut self, up: bool, lines: u16) {
        self.scroll = if up {
            self.scroll.saturating_add(lines)
        } else {
            self.scroll.saturating_sub(lines)
        };
    }

    /// Left click on the chat input box (not in Enrage): focuses the chat and puts
    /// the cursor on the clicked cell (feature 050). False when the click is elsewhere.
    fn on_chat_input_click(&mut self, mouse: MouseEvent, columns: [Rect; 3]) -> bool {
        if self.modal_open() {
            return false;
        }
        let text = ui::chat_input_text(self, columns[1]);
        if !text.contains(Position::new(mouse.column, mouse.row)) {
            return false;
        }
        self.focus = Focus::Chat;
        self.input.place_cursor_at(text, mouse.column, mouse.row);
        true
    }

    /// Left click in Enrage (features 048 to 050). Order: a click in the text box
    /// being typed into moves its cursor; any other click leaves typing; the
    /// orchestrator panel focuses itself and types, as `o` does; the pipeline and
    /// the viewer take the click as `EnrageState::click`, and the message box of a
    /// viewer agent tab starts typing to that agent. A spawn prompt ignores clicks
    /// (confirm and dialog never reach here, see `on_mouse`).
    fn on_enrage_click(&mut self, mouse: MouseEvent, columns: [Rect; 3]) {
        if self.interact.prompt.is_some() {
            return;
        }
        let point = Position::new(mouse.column, mouse.row);
        if let Some((id, chat, from_bottom)) = self.enrage_chat_at(columns, point)
            && interact::jump_button_hit(chat, from_bottom, mouse.column, mouse.row)
        {
            self.interact.set_transcript_offset(&id, 0);
            return;
        }
        if self.on_enrage_queue_click(columns, mouse) {
            return;
        }
        if self.interact.typing {
            if self.place_typing_cursor(columns, mouse) {
                return;
            }
            self.interact.stop_typing();
        }
        if let Some((id, chat, from_bottom)) = self.enrage_chat_at(columns, point) {
            let cwd = self.enrage_cwd();
            let layout = self
                .interact
                .transcript_layout(&id, usize::from(chat.width), &cwd);
            if let Some(target) =
                interact::hit_target(&layout, chat, from_bottom, mouse.column, mouse.row)
            {
                self.on_enrage_block_hit(&id, target, &cwd);
                return;
            }
        }
        let Some(state) = self.enrage.as_mut() else {
            return;
        };
        if orchestrator_panel(columns).contains(point) {
            let outcome = self.interact.type_to_orchestrator(state);
            if let Some(notice) = outcome.notice {
                self.notice = Some(notice);
            }
            self.place_typing_cursor(columns, mouse);
            return;
        }
        if !state.click(enrage_main(columns), mouse.column, mouse.row) {
            return;
        }
        let agent_box = self
            .viewer_agent_box(columns)
            .filter(|(_, text)| text.contains(point));
        if let Some((id, _)) = agent_box {
            self.interact.start_typing(Some(id));
            self.place_typing_cursor(columns, mouse);
        }
    }

    /// Moves the cursor of the text being typed into to the clicked cell when the
    /// click is inside its box. False when there is no such box under the cursor.
    fn place_typing_cursor(&mut self, columns: [Rect; 3], mouse: MouseEvent) -> bool {
        let point = Position::new(mouse.column, mouse.row);
        match self.typing_box(columns) {
            Some(text) if text.contains(point) => {
                self.interact
                    .input
                    .place_cursor_at(text, mouse.column, mouse.row);
                true
            }
            _ => false,
        }
    }

    /// Text box of the message being typed to: the orchestrator line when typing
    /// to the orchestrator, else the message box of the viewer's agent tab.
    fn typing_box(&self, columns: [Rect; 3]) -> Option<Rect> {
        let target = self.interact.typing_target()?;
        if self.interact.orchestrator_id().as_deref() == Some(target) {
            return Some(orchestrator::panel_input_text(
                orchestrator_panel(columns),
                &self.interact,
            ));
        }
        self.viewer_agent_box(columns)
            .filter(|(id, _)| id == target)
            .map(|(_, text)| text)
    }

    /// Agent of the viewer's active tab and the area of its session view, when
    /// the tab shows an agent session.
    fn viewer_agent_content(&self, columns: [Rect; 3]) -> Option<(String, Rect)> {
        let state = self.enrage.as_ref()?;
        let [_, _, _, viewer] = crate::enrage::areas(enrage_main(columns));
        let [_, content, _] = crate::enrage_viewer::parts(&state.viewer, viewer);
        match &state.viewer.active_tab()?.content {
            Content::Agent(id) => Some((id.clone(), content)),
            Content::File(_) => None,
        }
    }

    /// Agent of the viewer's active tab and the text box of its message box, when
    /// the tab shows an agent session.
    fn viewer_agent_box(&self, columns: [Rect; 3]) -> Option<(String, Rect)> {
        let (id, content) = self.viewer_agent_content(columns)?;
        let text = interact::session_input_text(content, &self.interact, &id);
        Some((id, text))
    }

    /// Left click on a queue panel of Enrage (the orchestrator's or the viewer's
    /// session): selects the row, double click edits it (feature 072). False
    /// when the click is on no panel.
    fn on_enrage_queue_click(&mut self, columns: [Rect; 3], mouse: MouseEvent) -> bool {
        let orchestrator = self.interact.orchestrator_id().map(|id| {
            let area = orchestrator::panel_queue(orchestrator_panel(columns), &self.interact);
            (id, area, true)
        });
        let viewer = self.viewer_agent_content(columns).map(|(id, content)| {
            let area = interact::session_queue(content, &self.interact, &id);
            (id, area, false)
        });
        for (id, area, is_orchestrator) in orchestrator.into_iter().chain(viewer) {
            let items = self.interact.queue_view(&id);
            let selected = self
                .interact
                .queue_uis
                .get(&id)
                .and_then(|ui| ui.index_in(&items))
                .unwrap_or(0);
            let Some(row) =
                crate::queue_panel::row_at(area, items.len(), selected, mouse.column, mouse.row)
            else {
                continue;
            };
            let Some(state) = self.enrage.as_mut() else {
                return false;
            };
            if is_orchestrator {
                self.interact.type_to_orchestrator(state);
            } else {
                state.click(enrage_main(columns), mouse.column, mouse.row);
            }
            let outcome = self.interact.queue_click(&id, row);
            if outcome.notice.is_some() {
                self.notice = outcome.notice;
            }
            return true;
        }
        false
    }

    /// Directory of the Enrage harness: where Enrage block buttons act.
    fn enrage_cwd(&self) -> PathBuf {
        self.enrage
            .as_ref()
            .map_or_else(|| self.session_cwd(), |state| state.dir().to_path_buf())
    }

    /// Transcript the block keys act on in Enrage: the orchestrator panel when it
    /// has the focus, else the agent of the viewer's active tab (feature 051).
    fn enrage_block_target(&self) -> Option<String> {
        let state = self.enrage.as_ref()?;
        if state.viewer_focus {
            return state.viewer.active_agent().map(str::to_string);
        }
        let slot = state
            .role_panels
            .iter()
            .position(|p| p.role == crate::roles::Role::Orquestador)?;
        if state.focus != slot + 1 {
            return None;
        }
        self.interact.orchestrator_id()
    }

    /// Block keys in Enrage (feature 051), same keys as the chat: Up/Down move
    /// the focus, Enter toggles it, Esc clears it, `+`/`-` expand and collapse all,
    /// and v/g/o/c run the buttons of an expanded block. Never while typing, so
    /// letters always reach the input. False when the key is not a block key.
    fn on_enrage_block_key(&mut self, key: KeyEvent) -> bool {
        if self.interact.typing || self.interact.prompt.is_some() {
            return false;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return false;
        }
        if self.enrage.as_ref().is_none_or(|s| s.viewer.prompting()) {
            return false;
        }
        let Some(id) = self.enrage_block_target() else {
            return false;
        };
        let cwd = self.enrage_cwd();
        let items = blocks::items_for(
            &self.interact.transcript(&id),
            &id,
            &self.interact.chat_cfg,
            &self.interact.blocks,
            false,
        );
        let focused = self
            .interact
            .blocks
            .focus
            .clone()
            .filter(|f| items.iter().any(|(k, _)| k == f));
        match key.code {
            KeyCode::Up if !items.is_empty() => self.step_enrage_focus(&id, &items, -1, &cwd),
            KeyCode::Down if !items.is_empty() => self.step_enrage_focus(&id, &items, 1, &cwd),
            KeyCode::Esc if focused.is_some() => self.interact.blocks.focus = None,
            KeyCode::Enter => match focused {
                Some(key) => self.interact.blocks.toggle(&key),
                None => return false,
            },
            KeyCode::Char(c) => {
                let Some(key) = focused else {
                    return false;
                };
                match c {
                    'j' => self.step_enrage_focus(&id, &items, 1, &cwd),
                    'k' => self.step_enrage_focus(&id, &items, -1, &cwd),
                    '+' | '=' => self
                        .interact
                        .blocks
                        .expand_all(items.iter().map(|(k, _)| k.clone())),
                    '-' => self.interact.blocks.collapse_all(),
                    _ => match Action::from_key(c) {
                        Some(action) if self.interact.blocks.is_expanded(&key) => {
                            if let Some((_, block)) = items.iter().find(|(k, _)| *k == key) {
                                self.run_block_action_in(block, action, &cwd);
                            }
                        }
                        _ => return false,
                    },
                }
            }
            _ => return false,
        }
        true
    }

    /// Moves the block focus by `delta` (from the first or last block when none
    /// is focused) and scrolls the panel so it stays on screen.
    fn step_enrage_focus(&mut self, id: &str, items: &[(String, Block)], delta: isize, cwd: &Path) {
        let current = self
            .interact
            .blocks
            .focus
            .as_ref()
            .and_then(|f| items.iter().position(|(k, _)| k == f));
        let next = match current {
            None if delta < 0 => items.len() - 1,
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, items.len() as isize - 1) as usize,
        };
        self.interact.blocks.focus = Some(items[next].0.clone());
        self.reveal_enrage_focus(id, cwd);
    }

    /// Keeps the focused block row on screen in the orchestrator panel (the only
    /// Enrage transcript with a scroll offset).
    fn reveal_enrage_focus(&mut self, id: &str, cwd: &Path) {
        if self.interact.orchestrator_id().as_deref() != Some(id) {
            return;
        }
        let Some(key) = self.interact.blocks.focus.clone() else {
            return;
        };
        let (width, height) = self.interact.orch_view.get();
        if height == 0 {
            return;
        }
        let layout = self.interact.transcript_layout(id, usize::from(width), cwd);
        let Some(row) = layout
            .block_rows
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, row)| *row)
        else {
            return;
        };
        let visible = usize::from(height);
        let total = layout.lines.len();
        let top = interact::chat_top(total, visible, self.interact.orch_scroll.get());
        let new_top = if row < top {
            row
        } else if row >= top + visible {
            row + 1 - visible
        } else {
            top
        };
        let max = total.saturating_sub(visible);
        self.interact.orch_scroll.set(max - new_top.min(max));
    }

    /// Applies a click on a block row of an Enrage transcript (feature 051).
    fn on_enrage_block_hit(&mut self, id: &str, target: blocks::HitTarget, cwd: &Path) {
        let items = blocks::items(&self.interact.transcript(id), id);
        let key = match &target {
            HitTarget::Toggle(k) | HitTarget::More(k) | HitTarget::Action(k, _) => k.clone(),
        };
        self.interact.blocks.focus = Some(key.clone());
        match target {
            HitTarget::Toggle(_) => self.interact.blocks.toggle(&key),
            HitTarget::More(_) => self.interact.blocks.toggle_full(&key),
            HitTarget::Action(_, action) => {
                if let Some((_, block)) = items.iter().find(|(k, _)| *k == key) {
                    self.run_block_action_in(block, action, cwd);
                }
            }
        }
    }

    /// Transcript under a click in Enrage with its chat rect and the rows skipped
    /// from its tail: the orchestrator panel, or the viewer's active agent tab.
    fn enrage_chat_at(&self, columns: [Rect; 3], point: Position) -> Option<(String, Rect, usize)> {
        let panel = orchestrator_panel(columns);
        if panel.contains(point) {
            let [chat, _] = orchestrator::panel_parts(panel, &self.interact);
            if !chat.contains(point) {
                return None;
            }
            let id = self.interact.orchestrator_id()?;
            return Some((id, chat, self.interact.orch_scroll.get()));
        }
        let state = self.enrage.as_ref()?;
        let id = state.viewer.active_agent()?.to_string();
        let [_, _, _, viewer] = crate::enrage::areas(enrage_main(columns));
        let [_, content, _] = crate::enrage_viewer::parts(&state.viewer, viewer);
        let chat = interact::session_chat_area(content, &self.interact, &id);
        let from_bottom = self.interact.transcript_offset(&id);
        chat.contains(point).then_some((id, chat, from_bottom))
    }

    fn on_chat_key(&mut self, key: KeyEvent) {
        self.on_chat_key_inner(key);
        self.after_menu_key();
    }

    fn on_chat_key_inner(&mut self, key: KeyEvent) {
        if self.on_queue_key(key) {
            return;
        }
        if self.on_block_key(key) {
            return;
        }
        if self.on_queue_esc(key) {
            return;
        }
        if key.code == KeyCode::End && key.modifiers.contains(KeyModifiers::CONTROL) {
            // Ctrl+End: back to the tail and follow the new messages (feature 082).
            self.scroll = 0;
            return;
        }
        let newline = key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT);
        // Ctrl or Alt with arrows and Backspace work by word; Ctrl or Alt with a letter is no text.
        let word = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter if newline => self.input.insert('\n'),
            KeyCode::Enter => self.send(),
            KeyCode::Char(c) if !word || is_text_key(&key).is_some() => self.input.insert(c),
            KeyCode::Backspace if word => self.input.delete_word_back(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left if word => self.input.word_left(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right if word => self.input.word_right(),
            KeyCode::Right => self.input.right(),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Up => self.input.up(),
            KeyCode::Down => self.input.down(),
            KeyCode::PageUp => self.scroll_chat(true, PAGE_LINES),
            KeyCode::PageDown => self.scroll_chat(false, PAGE_LINES),
            _ => {}
        }
    }

    /// Agent whose skills the `/` menu offers, and the folder it scans: the active
    /// conversation's agent (orchestrator chat and Enrage included), else Claude Code.
    fn skill_target(&self) -> (crate::dialog::AgentKind, PathBuf) {
        let agent = self
            .active
            .as_ref()
            .and_then(|id| self.conversations.iter().find(|c| &c.id == id))
            .and_then(|c| crate::skills::agent_from_id(&c.agent))
            .unwrap_or(crate::dialog::AgentKind::ClaudeCode);
        (crate::skills::skill_source(agent), self.session_cwd())
    }

    /// The input that takes the `/` or `@` menu: the chat box when it has focus,
    /// else the Enrage input being typed to (orchestrator or instance).
    fn menu_field(&self) -> Option<MenuField> {
        if self.enrage_active {
            (self.interact.typing && self.interact.prompt.is_none()).then_some(MenuField::Interact)
        } else {
            (self.focus == Focus::Chat).then_some(MenuField::Chat)
        }
    }

    fn menu_text(&self, field: MenuField) -> &TextInput {
        match field {
            MenuField::Chat => &self.input,
            MenuField::Interact => &self.interact.input,
        }
    }

    fn menu_text_mut(&mut self, field: MenuField) -> &mut TextInput {
        match field {
            MenuField::Chat => &mut self.input,
            MenuField::Interact => &mut self.interact.input,
        }
    }

    /// The word before the cursor when it starts with `/` (skills) or `@` (files).
    /// A word has one first character, so at most one menu is open.
    fn menu_word(&self, field: MenuField) -> Option<MenuWord> {
        let before = self.menu_text(field).before_cursor();
        let (kind, (start, query)) = match completion::trigger_query(before, '/') {
            Some(found) => (MenuKind::Skills, found),
            None => (MenuKind::Files, completion::trigger_query(before, '@')?),
        };
        Some(MenuWord {
            kind,
            start,
            query: query.to_string(),
        })
    }

    /// Skills matching the `/` query of `field`, when that field's menu is open.
    pub fn menu_view(&self, field: MenuField) -> Option<crate::skills::MenuView> {
        if self.menu_field() != Some(field) {
            return None;
        }
        let word = self.menu_word(field)?;
        if self.menu_dismissed == Some((field, word.start, word.kind)) {
            return None;
        }
        let (title, noun, loading, rows) = match word.kind {
            MenuKind::Skills => {
                let (agent, cwd) = self.skill_target();
                let cached = self.skills.get(agent, &cwd);
                let skill_prefix = crate::skills::prefix(agent);
                // Commands are TUI-wide, so only the chat box offers them; Enrage
                // keeps the skills-only menu and stays closed for agents without one.
                if field != MenuField::Chat && skill_prefix.is_none() {
                    return None;
                }
                let mut rows = if field == MenuField::Chat {
                    commands::menu_rows(&word.query)
                } else {
                    Vec::new()
                };
                if let Some(prefix) = skill_prefix {
                    let found: Vec<&crate::skills::Skill> = cached
                        .map_or_else(Vec::new, |all| crate::skills::filter(all, &word.query))
                        .into_iter()
                        .filter(|skill| !commands::is_command_name(&skill.name))
                        .collect();
                    rows.extend(crate::skills::skill_rows(prefix, &found));
                }
                ("Skills", "skills", cached.is_none(), rows)
            }
            MenuKind::Files => {
                let cached = self.files.get(&self.session_cwd());
                let found =
                    cached.map_or_else(Vec::new, |all| crate::files::filter(all, &word.query));
                let rows = crate::files::menu_rows(&found);
                ("Archivos", "archivos", cached.is_none(), rows)
            }
        };
        Some(crate::skills::MenuView {
            title,
            noun,
            selected: self.menu_selected.min(rows.len().saturating_sub(1)),
            loading,
            rows,
        })
    }

    /// Box the Enrage `/` menu opens above: the orchestrator's typing row, or the
    /// message box of the viewer's session tab. `None` when the input is not on screen.
    pub fn enrage_menu_anchor(&self, columns: [Rect; 3]) -> Option<Rect> {
        let target = self.interact.typing_target()?;
        if self.interact.orchestrator_id().as_deref() == Some(target) {
            return Some(orchestrator::panel_parts(orchestrator_panel(columns), &self.interact)[1]);
        }
        let state = self.enrage.as_ref()?;
        if state.viewer.active_agent() != Some(target) {
            return None;
        }
        let [_, _, _, viewer] = crate::enrage::areas(enrage_main(columns));
        let [_, content, _] = crate::enrage_viewer::parts(&state.viewer, viewer);
        Some(interact::session_input_box(content, &self.interact, target))
    }

    /// Keys for the open `/` dropdown. True when the key was consumed.
    fn on_menu_key(&mut self, key: KeyEvent) -> bool {
        if key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
        {
            return false;
        }
        let Some(field) = self.menu_field() else {
            return false;
        };
        let Some(view) = self.menu_view(field) else {
            return false;
        };
        let Some(word) = self.menu_word(field) else {
            return false;
        };
        let count = view.rows.len();
        let selected = view.selected;
        match key.code {
            KeyCode::Esc => self.menu_dismissed = Some((field, word.start, word.kind)),
            KeyCode::Down if count > 0 => self.menu_selected = (selected + 1) % count,
            KeyCode::Up if count > 0 => self.menu_selected = (selected + count - 1) % count,
            KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL && count > 0 => {
                self.menu_selected = (selected + 1) % count
            }
            KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL && count > 0 => {
                self.menu_selected = (selected + count - 1) % count
            }
            // A bare `/new` is the command itself: Enter runs it instead of
            // completing the menu row (Tab still completes).
            KeyCode::Enter
                if field == MenuField::Chat && commands::exact(self.input.as_str()).is_some() =>
            {
                return false;
            }
            KeyCode::Enter | KeyCode::Tab => {
                let Some(insert) = view.rows.get(selected).map(|row| row.insert.clone()) else {
                    return false;
                };
                self.menu_text_mut(field)
                    .replace_before_cursor(word.start, &insert);
                self.menu_selected = 0;
            }
            _ => return false,
        }
        true
    }

    /// Runs after each key of a text field: the menu selection starts again, and a
    /// dismissed menu reopens once its word is gone.
    fn after_menu_key(&mut self) {
        self.menu_selected = 0;
        if let Some((field, start, kind)) = self.menu_dismissed
            && self.menu_word(field).map(|w| (w.start, w.kind)) != Some((start, kind))
        {
            self.menu_dismissed = None;
        }
    }

    /// Session id used in block keys.
    fn session_key(&self) -> String {
        self.active.clone().unwrap_or_default()
    }

    /// Working directory of the active session; the process cwd without one.
    pub fn session_cwd(&self) -> PathBuf {
        self.active
            .as_ref()
            .and_then(|id| self.conversations.iter().find(|c| &c.id == id))
            .map(|c| c.cwd.trim())
            .filter(|cwd| !cwd.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// Chat rows and hit-map at `width` columns.
    pub fn chat_layout(&self, width: usize) -> blocks::ChatLayout {
        let agent = self
            .active
            .as_deref()
            .and_then(|id| self.conversations.iter().find(|c| c.id == id))
            .map_or("agente", |meta| meta.agent.as_str());
        let session = self.session_key();
        blocks::layout(&blocks::LayoutInput {
            messages: &self.messages,
            session: &session,
            width,
            agent,
            state: &self.blocks,
            cwd: &self.session_cwd(),
            chat: self.interact.chat_cfg,
            thinking: self
                .active_busy()
                .then(|| spinner_frame(self.reduced_motion)),
        })
    }

    /// True while the active conversation's agent is working on a turn.
    fn active_busy(&self) -> bool {
        self.active.as_deref().is_some_and(|id| {
            self.agents
                .agents
                .iter()
                .any(|a| a.id == id && a.status == Status::Running)
        })
    }

    /// Moves the block focus by `delta` blocks; false when the chat has none.
    fn move_block_focus(&mut self, delta: isize) -> bool {
        let session = self.session_key();
        let keys: Vec<String> = blocks::items_for(
            &self.messages,
            &session,
            &self.interact.chat_cfg,
            &self.blocks,
            false,
        )
        .into_iter()
        .map(|(key, _)| key)
        .collect();
        if keys.is_empty() {
            return false;
        }
        let current = self
            .blocks
            .focus
            .as_ref()
            .and_then(|f| keys.iter().position(|k| k == f));
        let next = match current {
            None if delta < 0 => keys.len() - 1,
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, keys.len() as isize - 1) as usize,
        };
        self.blocks.focus = Some(keys[next].clone());
        self.reveal_focus();
        true
    }

    /// Scrolls the chat so the focused block's row is on screen.
    fn reveal_focus(&mut self) {
        let (width, height) = self.chat_view.get();
        let Some(key) = self.blocks.focus.clone() else {
            return;
        };
        let layout = self.chat_layout(width as usize);
        let Some(row) = layout
            .block_rows
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, row)| *row)
        else {
            return;
        };
        let visible = (height as usize).max(1);
        let max_scroll = layout.lines.len().saturating_sub(visible);
        let top = interact::chat_top(layout.lines.len(), visible, self.scroll as usize);
        let new_top = if row < top {
            row
        } else if row >= top + visible {
            row + 1 - visible
        } else {
            top
        };
        self.scroll = u16::try_from(max_scroll - new_top.min(max_scroll)).unwrap_or(u16::MAX);
    }

    fn expand_all_blocks(&mut self) {
        let session = self.session_key();
        let keys = blocks::items_for(
            &self.messages,
            &session,
            &self.interact.chat_cfg,
            &self.blocks,
            true,
        )
        .into_iter()
        .map(|(key, _)| key);
        self.blocks.expand_all(keys);
    }

    /// Keys that act on chat blocks: Up/Down (also with Ctrl) move the focus,
    /// Enter toggles it, `+`/`-` expand/collapse all, v/g/o/c run the buttons,
    /// j/k move like Down/Up. Everything but Up/Down needs a focused block and
    /// an empty input so typing is never swallowed.
    fn on_block_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let idle = self.input.is_empty();
        let focused = self.blocks.focus.clone();
        match key.code {
            KeyCode::Up if idle && !alt => self.move_block_focus(-1),
            KeyCode::Down if idle && !alt => self.move_block_focus(1),
            KeyCode::Esc if focused.is_some() => {
                self.blocks.focus = None;
                true
            }
            KeyCode::Enter if idle && !alt && !shift => match focused {
                Some(key) => {
                    self.blocks.toggle(&key);
                    true
                }
                None => false,
            },
            KeyCode::Char(c) if idle && !ctrl && !alt => {
                let Some(key) = focused else {
                    return false;
                };
                match c {
                    'j' => self.move_block_focus(1),
                    'k' => self.move_block_focus(-1),
                    '+' | '=' => {
                        self.expand_all_blocks();
                        true
                    }
                    '-' => {
                        self.blocks.collapse_all();
                        true
                    }
                    _ => match Action::from_key(c) {
                        Some(action) if self.blocks.is_expanded(&key) => {
                            self.run_block_action(&key, action);
                            true
                        }
                        _ => false,
                    },
                }
            }
            _ => false,
        }
    }

    /// Runs a block button; failures become a notice.
    fn run_block_action(&mut self, key: &str, action: Action) {
        let session = self.session_key();
        let Some((_, block)) = blocks::items(&self.messages, &session)
            .into_iter()
            .find(|(k, _)| k == key)
        else {
            return;
        };
        let cwd = self.session_cwd();
        self.run_block_action_in(&block, action, &cwd);
    }

    /// Runs `action` on `block`, paths relative to `cwd`; a button that does not
    /// apply becomes a notice (shared by the chat and Enrage, feature 051).
    fn run_block_action_in(&mut self, block: &Block, action: Action, cwd: &Path) {
        if !actions::available(block, cwd).contains(&action) {
            self.notice = Some(format!("{} no disponible en este bloque", action.label()));
            return;
        }
        let ctx = actions::Ctx {
            cwd,
            temp_dir: &self.temp_dir,
            launcher: self.launcher.as_ref(),
            save_dir: self.save_dir.as_deref(),
        };
        match actions::run(action, block, &ctx) {
            Ok(actions::Outcome::View { title, text }) => {
                match self.enrage.as_mut().filter(|_| self.enrage_active) {
                    Some(enrage) => enrage.open_text(&title, &text),
                    None => self.viewer = Some(Viewer::new(&title, &text)),
                }
            }
            Ok(actions::Outcome::Notice(text)) => self.notice = Some(text),
            Ok(actions::Outcome::Save(prompt)) => self.save_prompt = Some(prompt),
            Err(err) => self.notice = Some(err),
        }
    }

    fn modal_open(&self) -> bool {
        self.dialog.is_some()
            || self.viewer.is_some()
            || self.save_prompt.is_some()
            || self.settings.is_some()
            || self.open_detail.is_some()
            || self.active_picker().is_some()
    }

    /// Left click on a chat block row, "ver mas" or button. True when handled.
    fn on_chat_click(&mut self, column: u16, row: u16) -> bool {
        if self.modal_open() {
            return false;
        }
        let target = self
            .chat_hits
            .borrow()
            .iter()
            .rev()
            .find(|h| {
                column >= h.rect.x
                    && column < h.rect.right()
                    && row >= h.rect.y
                    && row < h.rect.bottom()
            })
            .map(|h| h.target.clone());
        match target {
            Some(HitTarget::Toggle(key)) => {
                self.blocks.toggle(&key);
                self.blocks.focus = Some(key);
            }
            Some(HitTarget::More(key)) => self.blocks.toggle_full(&key),
            Some(HitTarget::Action(key, action)) => {
                self.blocks.focus = Some(key.clone());
                self.run_block_action(&key, action);
            }
            None => return false,
        }
        self.focus = Focus::Chat;
        true
    }

    /// Moves the input into the chat and hands it to the active conversation's
    /// adapter. Blank input is ignored; without a conversation a notice is shown.
    fn send(&mut self) {
        if self.input.as_str().trim().is_empty() {
            return;
        }
        // TUI commands run before anything else: nothing is sent, stored or queued.
        if let Some(action) = commands::exact(self.input.as_str()) {
            self.input.clear();
            // A queued message being edited stays as it was.
            if let Some(id) = self.active.clone() {
                self.with_queue_ui(&id, |ui, _| ui.cancel_edit());
            }
            self.run_command(action);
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
        if self.finish_queue_edit(&meta.id) {
            return;
        }
        if self.queue_blocks_send(&meta.id) {
            return;
        }
        let text = self.input.take();
        self.send_user_text(&meta, text);
    }

    /// Runs a TUI command typed in the chat box.
    fn run_command(&mut self, action: CommandAction) {
        match action {
            CommandAction::NewConversation => self.dialog = Some(NewConversationDialog::new()),
            CommandAction::ClearContext => self.clear_context(),
        }
    }

    /// Adds `text` to the chat of `meta` as a user message and hands it to its
    /// adapter, through the message queue unless "enviar directo" is on (071).
    fn send_user_text(&mut self, meta: &SessionMeta, text: String) {
        self.submit_text(meta, text);
    }

    /// Hands `text` to the adapter of `meta` without touching the visible chat.
    fn dispatch_text(&mut self, meta: &SessionMeta, text: String) -> bool {
        self.streaming.remove(&meta.id);
        self.closed.remove(&meta.id);
        self.restore_agent_row(meta);
        self.notice = None;
        self.set_status(&meta.id, Status::Running);
        if let Err(err) = self.hub.send(meta, text) {
            self.set_status(&meta.id, Status::Error);
            self.notice = Some(format!("{}: {err}", meta.title));
            return false;
        }
        true
    }
}

#[cfg(test)]
impl App {
    /// Test-only: the three mock agents (with fake detail events) and two fake messages.
    pub fn seeded() -> Self {
        let mut app = Self::new();
        app.messages = vec![
            ChatMessage::new(Role::User, "revisa el adaptador de Codex"),
            ChatMessage::new(
                Role::Agent,
                "El evento ToolCall llega sin id, lo arreglo.\nListo: 2 tests nuevos en verde.",
            ),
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

/// Main area of the Enrage mode (all three columns).
fn enrage_main(columns: [Rect; 3]) -> Rect {
    Rect::new(
        columns[0].x,
        columns[0].y,
        columns[2].right() - columns[0].x,
        columns[0].height,
    )
}

/// Orchestrator panel of the Enrage view: below the pipeline, left column.
fn orchestrator_panel(columns: [Rect; 3]) -> Rect {
    crate::enrage::areas(enrage_main(columns))[2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrage::test_support::{FakeHarness, HISTORY};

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
    fn usage_for_picks_the_source_by_agent_kind() {
        use crate::usage::{UsageMonitor, UsageSnapshot, UsageWindow};
        let snap = |pct: f32| UsageSnapshot {
            windows: vec![UsageWindow {
                label: "5h".into(),
                percent: pct,
                resets_in: None,
                cap_percent: None,
            }],
            ..Default::default()
        };
        let mut app = App::new();
        app.usage_claude = UsageMonitor::fixed(Some(snap(40.0)));
        app.usage_codex = UsageMonitor::fixed(Some(snap(70.0)));
        assert_eq!(app.usage_for("claude-code"), Some(snap(40.0)));
        assert_eq!(app.usage_for("codex"), Some(snap(70.0)));
        for agent in ["strata", "opencode", "pi", ""] {
            assert_eq!(app.usage_for(agent), None, "{agent}");
        }
        // No data from one source means no bar there; the other source is unaffected.
        app.usage_codex = UsageMonitor::fixed(None);
        assert_eq!(app.usage_for("codex"), None);
        assert_eq!(app.usage_for("claude-code"), Some(snap(40.0)));
    }

    #[test]
    fn q_types_into_chat_input() {
        let mut app = App::new();
        assert_eq!(app.focus, Focus::Chat);
        app.on_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        assert_eq!(app.input.as_str(), "q");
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
        assert_eq!(app.input.as_str(), "hola");
    }

    #[test]
    fn arrows_move_the_cursor_and_typing_goes_there() {
        let mut app = App::new();
        type_str(&mut app, "abcdef");
        for _ in 0..3 {
            app.on_key(key(KeyCode::Left));
        }
        app.on_key(key(KeyCode::Char('X')));
        assert_eq!(app.input.as_str(), "abcXdef");
        app.on_key(key(KeyCode::Home));
        app.on_key(key(KeyCode::Delete));
        assert_eq!(app.input.as_str(), "bcXdef");
        app.on_key(key(KeyCode::End));
        app.on_key(key(KeyCode::Backspace));
        assert_eq!(app.input.as_str(), "bcXde");
    }

    #[test]
    fn ctrl_left_moves_by_word_and_ctrl_backspace_removes_it() {
        let mut app = App::new();
        type_str(&mut app, "uno dos");
        app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        app.on_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(app.input.as_str(), "uno Xdos");
        app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert_eq!(
            app.input.as_str(),
            "uno dos",
            "removes the typed X back to the word start"
        );
    }

    #[test]
    fn up_and_down_move_between_rows_of_a_multiline_input() {
        let mut app = App::new();
        type_str(&mut app, "uno");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        type_str(&mut app, "dos");
        app.on_key(key(KeyCode::Up));
        app.on_key(key(KeyCode::Char('X')));
        assert_eq!(app.input.as_str(), "unoX\ndos");
    }

    #[test]
    fn backspace_deletes_last_char() {
        let mut app = App::new();
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Backspace));
        assert_eq!(app.input.as_str(), "hol");
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Backspace)); // extra presses on empty input are harmless
        assert_eq!(app.input.as_str(), "");
    }

    #[test]
    fn shift_enter_and_alt_enter_insert_newline() {
        let mut app = App::new();
        type_str(&mut app, "a");
        app.on_key(with_mods(KeyCode::Enter, KeyModifiers::SHIFT));
        type_str(&mut app, "b");
        app.on_key(with_mods(KeyCode::Enter, KeyModifiers::ALT));
        type_str(&mut app, "c");
        assert_eq!(app.input.as_str(), "a\nb\nc");
        assert!(app.messages.is_empty(), "newline must not send");
    }

    #[test]
    fn altgr_chars_are_typed_into_chat_input() {
        let mut app = App::new();
        app.on_key(with_mods(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ));
        app.on_key(with_mods(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert_eq!(app.input.as_str(), "@A");
    }

    #[test]
    fn ctrl_or_alt_alone_with_a_letter_is_not_typed_into_chat_input() {
        let mut app = App::new();
        type_str(&mut app, "x");
        app.on_key(with_mods(KeyCode::Char('a'), KeyModifiers::CONTROL));
        app.on_key(with_mods(KeyCode::Char('b'), KeyModifiers::ALT));
        assert_eq!(app.input.as_str(), "x");
    }

    #[test]
    fn enter_without_conversation_sets_notice_and_keeps_input() {
        let mut app = App::new();
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.input.as_str(), "hola");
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
        assert_eq!(app.input.as_str(), "");
        assert_eq!(app.messages.len(), 1);
        let last = app.messages.last().unwrap();
        assert_eq!(last.role, Role::User);
        assert_eq!(last.text(), "hola");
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
            row: 7,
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

    fn wheel_screen() -> Rect {
        Rect::new(0, 0, 120, 40)
    }

    /// One wheel notch at (`x`, `y`): `up` = ScrollUp, else ScrollDown.
    fn turn(app: &mut App, up: bool, x: u16, y: u16) {
        let kind = if up {
            MouseEventKind::ScrollUp
        } else {
            MouseEventKind::ScrollDown
        };
        let mouse = MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(mouse, wheel_screen());
    }

    #[test]
    fn wheel_scrolls_chat_up_and_never_below_bottom() {
        let mut app = App::new();
        turn(&mut app, true, 60, 10);
        assert_eq!(app.scroll, WHEEL_LINES);
        turn(&mut app, true, 60, 10);
        assert_eq!(app.scroll, WHEEL_LINES * 2);
        turn(&mut app, false, 60, 10);
        assert_eq!(app.scroll, WHEEL_LINES);
        for _ in 0..3 {
            turn(&mut app, false, 60, 10);
        }
        assert_eq!(app.scroll, 0, "scroll never goes below the bottom");
    }

    #[test]
    fn ctrl_end_returns_the_chat_to_the_bottom() {
        let mut app = App::new();
        turn(&mut app, true, 60, 10);
        assert!(app.scroll > 0);
        app.on_key(with_mods(KeyCode::End, KeyModifiers::CONTROL));
        assert_eq!(app.scroll, 0, "Ctrl+End follows the newest rows again");
    }

    #[test]
    fn clicking_the_jump_button_returns_the_chat_to_the_bottom() {
        let mut app = App::new();
        for i in 0..60 {
            app.messages
                .push(ChatMessage::new(Role::User, format!("mensaje {i}")));
        }
        app.scroll = 5;
        // Draw once so the button rect of this frame is stored.
        let _ = draw_text(&app);
        let button = app.jump_button.get().expect("scrolled up: button drawn");
        left_click(&mut app, button.x, button.y);
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn wheel_moves_full_screen_viewer_within_both_ends() {
        let mut app = App::new();
        let text = (0..30)
            .map(|i| format!("linea {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.viewer = Some(Viewer::new("notas", &text));
        // 30 lines and 20 rows shown: the last page starts at line 10.
        for _ in 0..10 {
            turn(&mut app, false, 60, 10);
        }
        assert_eq!(
            app.viewer.as_ref().unwrap().scroll,
            10,
            "clamped at the end"
        );
        for _ in 0..10 {
            turn(&mut app, true, 60, 10);
        }
        assert_eq!(app.viewer.as_ref().unwrap().scroll, 0, "clamped at the top");
        assert_eq!(app.scroll, 0, "chat untouched while the viewer is open");
    }

    #[test]
    fn wheel_moves_open_agent_detail_reasoning() {
        let mut app = App::seeded();
        app.open_detail = Some("claude-1".into());
        turn(&mut app, true, 60, 10);
        assert_eq!(
            app.details["claude-1"].reasoning_scroll,
            usize::from(WHEEL_LINES)
        );
        for _ in 0..3 {
            turn(&mut app, false, 60, 10);
        }
        assert_eq!(app.details["claude-1"].reasoning_scroll, 0);
        assert_eq!(app.scroll, 0, "chat untouched while the detail is open");
    }

    #[test]
    fn wheel_scrolls_settings_view_and_keeps_selection() {
        let root = temp_store_root("wheel-settings");
        let mut app = App::new();
        app.settings = Some(SettingsScreen::open(root.clone()));
        turn(&mut app, false, 60, 10);
        let settings = app.settings.as_ref().unwrap();
        assert_eq!(settings.selected, 0, "wheel does not select");
        assert_eq!(settings.scroll_offset(), usize::from(WHEEL_LINES));
        turn(&mut app, true, 60, 10);
        assert_eq!(app.settings.as_ref().unwrap().scroll_offset(), 0);
        turn(&mut app, true, 60, 10);
        assert_eq!(
            app.settings.as_ref().unwrap().scroll_offset(),
            0,
            "not below the top"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn wheel_is_blocked_by_confirm_and_dialog() {
        let mut app = App::new();
        app.dialog = Some(NewConversationDialog::new());
        turn(&mut app, true, 60, 10);
        assert_eq!(app.scroll, 0);
        app.dialog = None;
        app.confirm = Some(ConfirmModal::new(
            crate::confirm::ConfirmAction::DeleteAgent("x".into()),
            "Borrar",
            "¿seguro?",
        ));
        turn(&mut app, true, 60, 10);
        assert_eq!(app.scroll, 0);
        assert!(app.confirm.is_some(), "the wheel does not answer the modal");
    }

    #[test]
    fn wheel_in_enrage_scrolls_only_the_viewer_under_the_cursor() {
        let fx = FakeHarness::new("wheel-enrage", HISTORY);
        let mut app = enrage_app("wheel-enrage", &fx);
        app.interact
            .spawn(crate::roles::Role::Programador, "claude", "haiku")
            .unwrap();
        app.enrage = EnrageState::build(fx.path(), &app.interact.pool);
        app.enrage_active = true;

        let (columns, _) = ui::layout(wheel_screen());
        let [_, pipeline, _, viewer] = crate::enrage::areas(enrage_main(columns));
        let on_pipeline = (pipeline.x + 1, pipeline.y + 1);
        let on_viewer = (viewer.x + 1, viewer.y + 1);

        let text = (0..60)
            .map(|i| format!("fila {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.enrage.as_mut().unwrap().open_text("doc.txt", &text);
        let doc_scroll = |app: &App| match &app.enrage.as_ref().unwrap().viewer.tabs[0].content {
            crate::enrage_viewer::Content::File(doc) => doc.scroll,
            crate::enrage_viewer::Content::Agent(_) => panic!("expected a file tab"),
        };
        let focus_before = app.enrage.as_ref().unwrap().focus;

        turn(&mut app, false, on_pipeline.0, on_pipeline.1);
        assert_eq!(doc_scroll(&app), 0, "pipeline has no scroll");

        turn(&mut app, false, on_viewer.0, on_viewer.1);
        assert_eq!(doc_scroll(&app), usize::from(WHEEL_LINES));
        turn(&mut app, true, on_viewer.0, on_viewer.1);
        assert_eq!(doc_scroll(&app), 0);
        assert_eq!(app.scroll, 0, "chat is not shown in Enrage");
        assert_eq!(
            app.enrage.as_ref().unwrap().focus,
            focus_before,
            "focus kept"
        );

        // An agent tab scrolls its session reasoning instead.
        app.enrage.as_mut().unwrap().open_instance("programador-1");
        app.enrage.as_mut().unwrap().focus_viewer();
        let info = AgentInfo::new("programador-1", "programador-1", "haiku", Status::Idle);
        app.interact
            .details
            .insert("programador-1".into(), AgentDetail::new(&info));
        turn(&mut app, true, on_viewer.0, on_viewer.1);
        assert_eq!(
            app.interact.details["programador-1"].reasoning_scroll,
            usize::from(WHEEL_LINES)
        );
    }

    #[test]
    fn wheel_over_orchestrator_panel_moves_only_its_offset() {
        let fx = FakeHarness::new("wheel-orch", HISTORY);
        let mut app = enrage_app("wheel-orch", &fx);
        app.enrage = EnrageState::build(fx.path(), &app.interact.pool);
        app.enrage_active = true;

        let (columns, _) = ui::layout(wheel_screen());
        let panel = orchestrator_panel(columns);
        let on_panel = (panel.x + 1, panel.y + 1);
        let [_, pipeline, _, viewer] = crate::enrage::areas(enrage_main(columns));
        let offset = |app: &App| app.interact.orch_scroll.get();

        turn(&mut app, true, on_panel.0, on_panel.1);
        assert_eq!(offset(&app), usize::from(WHEEL_LINES), "up = older");
        turn(&mut app, true, on_panel.0, on_panel.1);
        assert_eq!(offset(&app), usize::from(WHEEL_LINES) * 2);
        turn(&mut app, false, on_panel.0, on_panel.1);
        assert_eq!(offset(&app), usize::from(WHEEL_LINES), "down = newer");
        for _ in 0..3 {
            turn(&mut app, false, on_panel.0, on_panel.1);
        }
        assert_eq!(offset(&app), 0, "never below the tail");

        turn(&mut app, true, pipeline.x + 1, pipeline.y + 1);
        turn(&mut app, true, viewer.x + 1, viewer.y + 1);
        assert_eq!(offset(&app), 0, "wheel elsewhere does not move the panel");
        assert_eq!(app.scroll, 0, "chat untouched");
    }

    #[test]
    fn wheel_over_pipeline_column_scrolls_only_that_column() {
        use crate::roles::Role as R;
        let cards: String = (0..12)
            .map(|i| format!("{i:03}|slug|PENDING|backend||\n"))
            .collect();
        let history = format!("id|slug|state|role|commit|commit_url\n{cards}");
        let (mut app, _fx) = enrage_app_with(
            "wheel-pipe-074",
            &history,
            vec![R::Orquestador, R::Programador],
        );
        let (pipeline, viewer, panel) = enrage_areas();
        let columns = crate::pipeline::column_areas(pipeline);
        let on_first = (columns[0].x + 1, columns[0].y + 1);
        let on_second = (columns[1].x + 1, columns[1].y + 1);

        let text = (0..60)
            .map(|i| format!("fila {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.enrage.as_mut().unwrap().open_text("doc.txt", &text);
        let cursor = |app: &App| app.enrage.as_ref().unwrap().view.cursor.clone();
        let doc_scroll = |app: &App| match &app.enrage.as_ref().unwrap().viewer.tabs[0].content {
            crate::enrage_viewer::Content::File(doc) => doc.scroll,
            crate::enrage_viewer::Content::Agent(_) => panic!("expected a file tab"),
        };
        let before = cursor(&app);
        let focus_before = app.enrage.as_ref().unwrap().focus;

        // One notch = one card (WHEEL_LINES is less than a card height).
        turn(&mut app, false, on_first.0, on_first.1);
        turn(&mut app, false, on_first.0, on_first.1);
        assert_eq!(cursor(&app).scroll[0], 2, "two notches down");
        assert_eq!(cursor(&app).rows, before.rows, "selection not moved");
        assert_eq!(cursor(&app).column, before.column, "column not changed");
        assert_eq!(
            app.enrage.as_ref().unwrap().focus,
            focus_before,
            "focus kept"
        );
        turn(&mut app, true, on_first.0, on_first.1);
        assert_eq!(cursor(&app).scroll[0], 1, "up = towards the first card");

        turn(&mut app, false, on_second.0, on_second.1);
        assert_eq!(cursor(&app).scroll[0], 1, "other column untouched");
        assert_eq!(
            cursor(&app).scroll[1],
            0,
            "empty column has nothing to scroll"
        );

        let doc_before = doc_scroll(&app);
        turn(&mut app, false, viewer.x + 1, viewer.y + 1);
        assert_eq!(doc_scroll(&app), doc_before + usize::from(WHEEL_LINES));
        assert_eq!(
            cursor(&app).scroll[0],
            1,
            "viewer wheel leaves the pipeline"
        );

        let offset = |app: &App| app.interact.orch_scroll.get();
        let orch_before = offset(&app);
        turn(&mut app, true, panel.x + 1, panel.y + 1);
        assert_ne!(offset(&app), orch_before, "orchestrator panel scrolled");
        assert_eq!(
            cursor(&app).scroll[0],
            1,
            "orchestrator wheel leaves the pipeline"
        );
    }

    #[test]
    fn enrage_pipeline_home_and_end_keys_move_the_card_cursor() {
        let cards: String = (0..12)
            .map(|i| format!("{i:03}|slug|PENDING|backend||\n"))
            .collect();
        let history = format!("id|slug|state|role|commit|commit_url\n{cards}");
        let (mut app, _fx) = enrage_app_with("keys-pipe-074", &history, vec![]);
        let row = |app: &App| app.enrage.as_ref().unwrap().view.cursor.rows[0];

        app.on_key(key(KeyCode::End));
        assert_eq!(row(&app), 11, "End goes to the last card");
        app.on_key(key(KeyCode::Home));
        assert_eq!(row(&app), 0, "Home goes to the first card");
        app.on_key(key(KeyCode::PageDown));
        assert!(row(&app) > 0, "PageDown moves the pipeline cursor");
        assert!(
            app.enrage.as_ref().unwrap().focus == 0,
            "pipeline keeps focus"
        );
    }

    /// Left click at (`x`, `y`) on the screen of the wheel tests.
    fn left_click(app: &mut App, x: u16, y: u16) {
        app.on_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            },
            wheel_screen(),
        );
    }

    /// Three pending features: one pipeline column holds all of them.
    const PIPELINE_CARDS: &str = "id|slug|state|role|commit|commit_url\n\
        001|alfa|PENDING|backend||\n\
        002|bravo|PENDING|backend||\n\
        003|charlie|PENDING|frontend||\n";

    /// Enrage over `history` with one instance spawned per role in `roles`.
    fn enrage_app_with(
        tag: &str,
        history: &str,
        roles: Vec<crate::roles::Role>,
    ) -> (App, FakeHarness) {
        let fx = FakeHarness::new(tag, history);
        let mut app = enrage_app(tag, &fx);
        for role in roles {
            app.interact.spawn(role, "claude", "haiku").unwrap();
        }
        app.enrage = EnrageState::build(fx.path(), &app.interact.pool);
        app.enrage_active = true;
        (app, fx)
    }

    /// Pipeline, viewer and orchestrator-panel areas of the wheel screen.
    fn enrage_areas() -> (Rect, Rect, Rect) {
        let (columns, _) = ui::layout(wheel_screen());
        let [_, pipeline, _, viewer] = crate::enrage::areas(enrage_main(columns));
        (pipeline, viewer, orchestrator_panel(columns))
    }

    #[test]
    fn enrage_orchestrator_panel_shows_the_queue_and_takes_clicks_and_keys() {
        use crate::roles::Role as R;
        let (mut app, _fx) = enrage_app_with("queue-072", PIPELINE_CARDS, vec![R::Orquestador]);
        app.interact.chat_cfg.queue_send = crate::queue::QueueSend::Manual;
        let orch = app.interact.orchestrator_id().unwrap();
        for t in ["uno", "dos", "tres"] {
            app.interact.send(&orch, t).unwrap();
        }
        let screen = wheel_screen();
        let (columns, _) = ui::layout(screen);
        let panel = orchestrator_panel(columns);
        let area = orchestrator::panel_queue(panel, &app.interact);
        assert_eq!(area.height, 5, "three rows and the border");
        let [chat, input] = orchestrator::panel_parts(panel, &app.interact);
        assert!(chat.bottom() <= area.y && area.bottom() == input.y);

        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(
            screen.width,
            screen.height,
        ))
        .unwrap();
        terminal.draw(|f| ui::draw(f, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Cola (3)"));
        assert!(text.contains("manual: Alt+N"));

        let inner = crate::queue_panel::rows_area(area);
        let click = |app: &mut App| {
            app.on_mouse(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: inner.x + 2,
                    row: inner.y + 1,
                    modifiers: KeyModifiers::NONE,
                },
                screen,
            )
        };
        click(&mut app);
        assert!(app.interact.typing && app.interact.queue_focused(&orch));
        assert!(app.interact.input.is_empty());
        click(&mut app);
        assert_eq!(app.interact.input.as_str(), "dos", "double click edits");

        // Keys: the panel again, then `x` opens the confirmation.
        app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        app.interact.input.clear();
        app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::ALT));
        app.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert!(matches!(
            app.confirm.as_ref().map(|m| &m.action),
            Some(crate::confirm::ConfirmAction::ClearQueue(id)) if *id == orch
        ));
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(app.interact.queue_items(&orch).is_empty());
    }

    #[test]
    fn enrage_layout_viewer_right_orchestrator_below_pipeline() {
        let (mut app, _fx) = enrage_app_with(
            "layout-066",
            PIPELINE_CARDS,
            vec![crate::roles::Role::Orquestador],
        );
        app.enrage
            .as_mut()
            .unwrap()
            .open_text("doc.txt", "uno\ndos");
        let (columns, _) = ui::layout(wheel_screen());
        let main = enrage_main(columns);
        let (pipeline, viewer, panel) = enrage_areas();

        // Left column: pipeline on top, orchestrator below it. Right: the viewer, full height.
        assert_eq!(pipeline.x, main.x);
        assert_eq!(pipeline.y, main.y + 1, "one header row above");
        assert_eq!(panel.x, pipeline.x, "orchestrator in the left column");
        assert_eq!(
            panel.y,
            pipeline.bottom(),
            "orchestrator below the pipeline"
        );
        assert!(panel.height > 0 && panel.right() <= pipeline.right());
        assert!(viewer.x >= pipeline.right(), "viewer right of the pipeline");
        assert_eq!((viewer.y, viewer.height), (main.y, main.height));

        // A click in each zone focuses that zone.
        let cols = crate::pipeline::column_areas(pipeline);
        left_click(&mut app, cols[0].x + 2, cols[0].y + 1);
        let state = app.enrage.as_ref().unwrap();
        assert!(!state.viewer_focus);
        assert_eq!(state.focus, 0, "pipeline focused");

        left_click(&mut app, viewer.x + 2, viewer.y + 1);
        assert!(app.enrage.as_ref().unwrap().viewer_focus, "viewer focused");

        left_click(&mut app, panel.x + 3, panel.y + 1);
        let orch = app.interact.orchestrator_id();
        assert!(app.interact.typing, "orchestrator panel types");
        assert_eq!(app.interact.typing_target(), orch.as_deref());
        assert!(!app.enrage.as_ref().unwrap().viewer_focus);
    }

    #[test]
    fn click_selects_pipeline_column_and_card() {
        let (mut app, _fx) = enrage_app_with("click-pipe", PIPELINE_CARDS, vec![]);
        let (pipeline, _, _) = enrage_areas();
        let cols = crate::pipeline::column_areas(pipeline);

        // Header of an empty column: only the column changes.
        left_click(&mut app, cols[2].x + 2, cols[2].y + 1);
        let state = app.enrage.as_ref().unwrap();
        assert_eq!(state.view.cursor.column, 2);
        assert!(!state.viewer_focus);
        assert_eq!(state.focus, 0);

        // The second card (its rows are 4 tall, below the header) of the column with three.
        let column = state
            .view
            .columns
            .iter()
            .position(|c| c.len() >= 2)
            .unwrap();
        let card_top = cols[column].y + 2;
        left_click(&mut app, cols[column].x + 2, card_top + 4 + 1);
        let state = app.enrage.as_ref().unwrap();
        assert_eq!(state.view.cursor.column, column);
        assert_eq!(state.view.cursor.rows[column], 1);
        assert_eq!(state.selected_card_id().as_deref(), Some("002"));
    }

    #[test]
    fn click_on_orchestrator_panel_focuses_it_and_types() {
        let (mut app, _fx) = enrage_app_with(
            "click-orch",
            PIPELINE_CARDS,
            vec![crate::roles::Role::Orquestador],
        );
        let (_, _, panel) = enrage_areas();
        left_click(&mut app, panel.x + 3, panel.y + 1);

        let orch = app.interact.orchestrator_id();
        assert!(orch.is_some());
        assert!(app.interact.typing);
        assert_eq!(app.interact.typing_target(), orch.as_deref());
        let state = app.enrage.as_ref().unwrap();
        assert_eq!(state.selected_instance_id(), orch, "same as pressing o");
        assert!(!state.viewer_focus);
    }

    #[test]
    fn click_on_orchestrator_panel_without_orchestrator_only_warns() {
        let (mut app, _fx) = enrage_app_with("click-orch-none", PIPELINE_CARDS, vec![]);
        let (_, _, panel) = enrage_areas();
        left_click(&mut app, panel.x + 3, panel.y + 1);
        assert!(!app.interact.typing);
        assert_eq!(app.notice.as_deref(), Some("no hay orquestador"));
    }

    #[test]
    fn click_in_typing_line_moves_cursor_and_outside_leaves_typing() {
        let (mut app, _fx) = enrage_app_with(
            "click-typing",
            PIPELINE_CARDS,
            vec![crate::roles::Role::Orquestador],
        );
        let (pipeline, _, panel) = enrage_areas();
        left_click(&mut app, panel.x + 3, panel.y + 1);
        app.interact.input.set("uno dos");

        let line = crate::orchestrator::panel_input_text(panel, &app.interact);
        left_click(&mut app, line.x + 1, line.y);
        assert!(app.interact.typing, "a click inside keeps typing");
        assert_eq!(app.interact.input.cursor(), 1);
        assert_eq!(app.interact.input.as_str(), "uno dos", "text untouched");

        // Outside the box: typing ends and the click is applied to the pipeline.
        let cols = crate::pipeline::column_areas(pipeline);
        left_click(&mut app, cols[0].x + 2, cols[0].y + 1);
        assert!(!app.interact.typing);
        let state = app.enrage.as_ref().unwrap();
        assert_eq!(state.view.cursor.column, 0);
        assert!(!state.viewer_focus);
    }

    #[test]
    fn click_in_agent_message_box_types_to_that_agent() {
        let (mut app, _fx) = enrage_app_with(
            "click-agent",
            PIPELINE_CARDS,
            vec![crate::roles::Role::Programador],
        );
        app.enrage.as_mut().unwrap().open_instance("programador-1");
        app.enrage.as_mut().unwrap().focus_viewer();
        let (_, viewer, _) = enrage_areas();
        let [_, content, _] =
            crate::enrage_viewer::parts(&app.enrage.as_ref().unwrap().viewer, viewer);
        let text = crate::interact::session_input_text(content, &app.interact, "programador-1");
        app.interact.input.set("hola");

        left_click(&mut app, text.x + 2, text.y);
        assert!(app.interact.typing);
        assert_eq!(app.interact.typing_target(), Some("programador-1"));
        assert_eq!(app.interact.input.cursor(), 2);
    }

    #[test]
    fn click_while_spawn_prompt_is_open_is_ignored() {
        let (mut app, _fx) = enrage_app_with("click-prompt", PIPELINE_CARDS, vec![]);
        app.on_key(key(KeyCode::Char('n')));
        assert!(app.interact.prompt.is_some(), "n opens the prompt");
        let (pipeline, _, _) = enrage_areas();
        let cols = crate::pipeline::column_areas(pipeline);
        left_click(&mut app, cols[2].x + 2, cols[2].y + 1);
        assert_eq!(app.enrage.as_ref().unwrap().view.cursor.column, 0);
    }

    #[test]
    fn click_with_confirm_open_is_ignored() {
        let (mut app, _fx) = enrage_app_with("click-confirm", PIPELINE_CARDS, vec![]);
        app.confirm = Some(crate::confirm::ConfirmModal::new(
            crate::confirm::ConfirmAction::DeleteAgent("x".into()),
            "Borrar",
            "¿seguro?",
        ));
        let (pipeline, _, _) = enrage_areas();
        let cols = crate::pipeline::column_areas(pipeline);
        left_click(&mut app, cols[2].x + 2, cols[2].y + 1);
        assert_eq!(app.enrage.as_ref().unwrap().view.cursor.column, 0);
        assert!(app.confirm.is_some());
    }

    #[test]
    fn click_in_chat_input_focuses_chat_and_places_cursor() {
        let mut app = App::new();
        app.focus = Focus::Agents;
        app.input.set("hola mundo");
        let (columns, _) = ui::layout(wheel_screen());
        let text = ui::chat_input_text(&app, columns[1]);
        left_click(&mut app, text.x + 4, text.y);
        assert_eq!(app.focus, Focus::Chat);
        assert_eq!(app.input.cursor(), 4);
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

    /// App with one conversation of `agent` whose adapter records what it is sent.
    fn recording_app(tag: &str, agent: &str) -> (App, Arc<std::sync::Mutex<Vec<String>>>, PathBuf) {
        let root = temp_store_root(tag);
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let factory = RecordingFactory {
            events: Vec::new(),
            sent: sent.clone(),
        };
        let mut app = App::with_hub(root.clone(), Hub::new(Arc::new(factory)));
        app.add_conversation(SessionMeta {
            id: "s1".into(),
            title: "demo".into(),
            agent: agent.into(),
            model: String::new(),
            cwd: root.to_string_lossy().into_owned(),
            created_at: 1,
        });
        app.skills = crate::skills::SkillCache::with_home(None);
        (app, sent, root)
    }

    #[test]
    fn new_command_opens_dialog_and_nothing_reaches_the_agent() {
        let (mut app, sent, root) = recording_app("cmd-new", "claude-code");
        type_str(&mut app, "/new");
        app.on_key(key(KeyCode::Enter));
        assert!(app.dialog.is_some());
        assert!(app.input.is_empty());
        for _ in 0..20 {
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(sent.lock().unwrap().is_empty());
        assert!(app.messages.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn new_command_works_without_an_active_conversation() {
        let mut app = App::with_store_root(temp_store_root("cmd-bare"));
        type_str(&mut app, " /new ");
        app.on_key(key(KeyCode::Enter));
        assert!(app.dialog.is_some());
        assert!(app.notice.is_none(), "no 'sin conversacion' notice");
    }

    #[test]
    fn new_with_arguments_or_longer_name_is_sent_as_text() {
        for text in ["/new x", "/newfoo"] {
            let (mut app, sent, root) = recording_app("cmd-text", "claude-code");
            type_str(&mut app, text);
            app.on_key(key(KeyCode::Enter));
            assert!(app.dialog.is_none(), "{text} is not the command");
            tick_until(&mut app, |_| !sent.lock().unwrap().is_empty());
            assert_eq!(*sent.lock().unwrap(), vec![text.to_string()]);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// Factory whose adapters count builds, record what they are sent and report
    /// `busy` as their turn state.
    struct ClearFactory {
        builds: Arc<std::sync::atomic::AtomicUsize>,
        sent: Arc<std::sync::Mutex<Vec<String>>>,
        busy: Arc<std::sync::atomic::AtomicBool>,
    }

    impl AdapterFactory for ClearFactory {
        fn build(&self, _meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String> {
            self.builds
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::new(ClearAdapter {
                sent: self.sent.clone(),
                busy: self.busy.clone(),
            }))
        }
    }

    struct ClearAdapter {
        sent: Arc<std::sync::Mutex<Vec<String>>>,
        busy: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait::async_trait]
    impl AgentAdapter for ClearAdapter {
        async fn start(&mut self) -> Result<crate::agent::adapter::EventStream, String> {
            Ok(Box::pin(futures::stream::empty()))
        }
        async fn send(&mut self, message: String) -> Result<(), String> {
            self.sent.lock().unwrap().push(message);
            Ok(())
        }
        async fn stop(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn is_busy(&mut self) -> bool {
            self.busy.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    type ClearParts = (
        App,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::Mutex<Vec<String>>>,
        Arc<std::sync::atomic::AtomicBool>,
        PathBuf,
    );

    /// App with one conversation `s1` on the fake adapter of `ClearFactory`.
    fn clear_app(tag: &str, busy: bool) -> ClearParts {
        let root = temp_store_root(tag);
        let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(busy));
        let factory = ClearFactory {
            builds: builds.clone(),
            sent: sent.clone(),
            busy: busy.clone(),
        };
        let mut app = App::with_hub(root.clone(), Hub::new(Arc::new(factory)));
        app.add_conversation(SessionMeta {
            id: "s1".into(),
            title: "demo".into(),
            agent: "claude-code".into(),
            model: String::new(),
            cwd: root.to_string_lossy().into_owned(),
            created_at: 1,
        });
        (app, builds, sent, busy, root)
    }

    fn has_separator(app: &App) -> bool {
        app.messages
            .iter()
            .any(|m| m.role == Role::System && m.text() == "contexto limpiado")
    }

    #[test]
    fn clear_makes_the_next_send_start_a_new_adapter() {
        let (mut app, builds, sent, _busy, root) = clear_app("clear-new", false);
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        let first = sent.clone();
        tick_until(&mut app, |_| !first.lock().unwrap().is_empty());
        tick_until(&mut app, |a| a.queues.len("s1") == 0);
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 1);

        type_str(&mut app, "/clear");
        app.on_key(key(KeyCode::Enter));
        assert!(has_separator(&app));
        type_str(&mut app, "adios");
        app.on_key(key(KeyCode::Enter));
        tick_until(&mut app, |_| sent.lock().unwrap().len() == 2);

        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(*sent.lock().unwrap(), vec!["hola", "adios"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clear_separator_is_stored_reloaded_and_never_sent() {
        let (mut app, _builds, sent, _busy, root) = clear_app("clear-store", false);
        type_str(&mut app, "/clear");
        app.on_key(key(KeyCode::Enter));
        assert!(has_separator(&app));
        assert!(sent.lock().unwrap().is_empty());

        let (_, events) = SessionStore::new(root.clone()).load("s1").expect("load");
        assert_eq!(
            events
                .iter()
                .filter(|e| **e == AgentEvent::ContextCleared)
                .count(),
            1
        );

        // Reopening the conversation shows the separator again.
        let mut reopened = App::with_store_root(root.clone());
        reopened.conversations.push(SessionMeta {
            id: "s1".into(),
            title: "demo".into(),
            agent: "claude-code".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 1,
        });
        reopened.activate("s1");
        assert!(has_separator(&reopened));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clear_is_refused_while_the_agent_is_busy() {
        let (mut app, builds, sent, busy, root) = clear_app("clear-busy", false);
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        let first = sent.clone();
        tick_until(&mut app, |_| !first.lock().unwrap().is_empty());
        tick_until(&mut app, |a| a.queues.len("s1") == 0);
        // The turn is still running on the adapter; the session task polls it.
        busy.store(true, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(400));
        app.tick();

        type_str(&mut app, "/clear");
        app.on_key(key(KeyCode::Enter));
        assert!(!has_separator(&app));
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("ocupado")));
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn status_goes_idle_when_the_turn_ends() {
        let (mut app, _builds, sent, busy, root) = clear_app("turn-end", true);
        type_str(&mut app, "hola");
        app.on_key(key(KeyCode::Enter));
        let first = sent.clone();
        tick_until(&mut app, |_| !first.lock().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(400));
        app.tick();
        assert_eq!(app.agents.agents[0].status, Status::Running);
        assert!(app.active_busy());

        busy.store(false, std::sync::atomic::Ordering::SeqCst);
        tick_until(&mut app, |a| !a.active_busy());
        assert_eq!(app.agents.agents[0].status, Status::Idle);
        assert_eq!(app.details["s1"].status, Status::Idle);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_idle_hub_does_not_overwrite_waiting_or_error() {
        let (mut app, _builds, _sent, _busy, root) = clear_app("turn-keep", false);
        app.restore_agent_row(&app.conversations[0].clone());
        for status in [Status::Waiting, Status::Error, Status::Stopped] {
            app.set_status("s1", status);
            app.tick();
            assert_eq!(app.agents.agents[0].status, status);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clear_is_refused_while_the_queue_has_messages() {
        let (mut app, builds, _sent, _busy, root) = clear_app("clear-queue", false);
        app.queues
            .entry("s1", 10)
            .push("pendiente", false)
            .expect("queue has room");
        type_str(&mut app, "/clear");
        app.on_key(key(KeyCode::Enter));
        assert!(!has_separator(&app));
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("cola")));
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn clear_without_active_conversation_only_notices() {
        let mut app = App::with_store_root(temp_store_root("clear-bare"));
        type_str(&mut app, "/clear");
        app.on_key(key(KeyCode::Enter));
        assert!(app.input.is_empty());
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("sin conversacion"))
        );
    }

    #[test]
    fn clear_with_arguments_or_longer_name_is_sent_as_text() {
        for text in ["/clear x", "/clearfoo"] {
            let (mut app, _builds, sent, _busy, root) = clear_app("clear-text", false);
            type_str(&mut app, text);
            app.on_key(key(KeyCode::Enter));
            let sink = sent.clone();
            tick_until(&mut app, |_| !sink.lock().unwrap().is_empty());
            assert_eq!(*sent.lock().unwrap(), vec![text.to_string()]);
            assert!(!has_separator(&app), "{text} is not the command");
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn cancelling_new_dialog_returns_to_empty_chat_input() {
        let (mut app, sent, root) = recording_app("cmd-cancel", "claude-code");
        type_str(&mut app, "/new");
        app.on_key(key(KeyCode::Enter));
        assert!(app.dialog.is_some());
        app.on_key(key(KeyCode::Esc));
        assert!(app.dialog.is_none());
        assert!(app.input.is_empty());
        assert_eq!(app.focus, Focus::Chat);
        assert!(sent.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn slash_menu_lists_new_for_any_agent_and_skill_named_new_is_hidden() {
        let root = temp_store_root("cmd-menu");
        for name in ["new", "deploy"] {
            let dir = root.join(".claude/skills").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: skill {name}\n---\n"),
            )
            .unwrap();
        }
        let mut app = live_app(&root, vec![], None);
        app.conversations[0].agent = "claude-code".into();
        app.conversations[0].cwd = root.to_string_lossy().into_owned();
        app.skills = crate::skills::SkillCache::with_home(None);
        type_str(&mut app, "/");
        // Commands show even before the skills have loaded.
        let first = app.menu_view(MenuField::Chat).unwrap().rows[0].clone();
        assert_eq!((first.label.as_str(), first.tag.as_str()), ("/new", "tui"));
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Chat).is_some_and(|m| !m.loading)
        });
        let rows = app.menu_view(MenuField::Chat).unwrap().rows;
        assert_eq!(rows.iter().filter(|r| r.label == "/new").count(), 1);
        assert!(rows.iter().any(|r| r.label == "/deploy"));
        assert!(
            rows.iter().all(|r| r.label != "/new" || r.tag == "tui"),
            "the skill named new is hidden"
        );

        // Codex has `$` for skills, but the command is still listed.
        app.conversations[0].agent = "codex".into();
        app.input.set("/ne");
        let codex = app.menu_view(MenuField::Chat).unwrap();
        assert_eq!(codex.rows[0].label, "/new");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn skill_menu_filters_inserts_and_dismisses() {
        let root = temp_store_root("skills-menu");
        let skill = root.join(".claude/skills/deploy");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: deploy\ndescription: ship code\n---\n",
        )
        .unwrap();
        let other = root.join(".claude/skills/debug");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("SKILL.md"),
            "---\nname: debug\ndescription: diagnose\n---\n",
        )
        .unwrap();
        let mut app = live_app(&root, vec![], None);
        app.conversations[0].agent = "claude-code".into();
        app.conversations[0].cwd = root.to_string_lossy().into_owned();
        app.skills = crate::skills::SkillCache::with_home(None);
        type_str(&mut app, "/");
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Chat).is_some_and(|m| !m.loading)
        });
        app.on_key(with_mods(KeyCode::Char('j'), KeyModifiers::CONTROL));
        assert_eq!(app.menu_view(MenuField::Chat).unwrap().selected, 1);
        app.on_key(with_mods(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert_eq!(app.menu_view(MenuField::Chat).unwrap().selected, 0);
        app.on_key(key(KeyCode::Char('j')));
        assert_eq!(app.input.as_str(), "/j");
        app.input.clear();
        type_str(&mut app, "/dep");
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Chat).is_some_and(|m| !m.loading)
        });
        assert_eq!(
            app.menu_view(MenuField::Chat).unwrap().rows[0].label,
            "/deploy"
        );
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.input.as_str(), "/deploy ");
        assert!(app.menu_view(MenuField::Chat).is_none());
        app.input.clear();
        type_str(&mut app, "/");
        app.on_key(key(KeyCode::Esc));
        assert_eq!(app.input.as_str(), "/");
        assert!(app.menu_view(MenuField::Chat).is_none());
        app.on_key(key(KeyCode::Backspace));
        type_str(&mut app, "/dep");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.input.as_str(), "/deploy ");
        app.input.set("/nomatch");
        assert!(app.menu_view(MenuField::Chat).unwrap().rows.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Writes a `deploy` skill under `home/<folder>` for the `/` menu tests.
    fn write_deploy_skill(home: &std::path::Path, folder: &str) {
        let skill = home.join(folder).join("deploy");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: deploy\ndescription: ship code\n---\n",
        )
        .unwrap();
    }

    #[test]
    fn strata_menu_offers_claude_skills_with_slash() {
        let root = temp_store_root("skills-strata");
        write_deploy_skill(&root, ".claude/skills");
        let mut app = live_app(&root, vec![], None);
        app.conversations[0].agent = "strata".into();
        app.conversations[0].cwd = root.to_string_lossy().into_owned();
        app.skills = crate::skills::SkillCache::with_home(None);
        type_str(&mut app, "/");
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Chat).is_some_and(|m| !m.loading)
        });
        let menu = app.menu_view(MenuField::Chat).unwrap();
        // The TUI commands come first, the skill after them.
        assert_eq!(menu.rows[0].label, "/new");
        assert_eq!(menu.rows[1].label, "/clear");
        assert_eq!(menu.rows[2].label, "/deploy");
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.input.as_str(), "/deploy ");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn codex_conversation_menu_inserts_dollar_prefix() {
        let root = temp_store_root("skills-codex");
        write_deploy_skill(&root, ".codex/skills");
        let mut app = live_app(&root, vec![], None);
        app.conversations[0].agent = "codex".into();
        app.conversations[0].cwd = root.to_string_lossy().into_owned();
        app.skills = crate::skills::SkillCache::with_home(None);
        type_str(&mut app, "/");
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Chat).is_some_and(|m| !m.loading)
        });
        app.on_key(key(KeyCode::Down)); // past /new
        app.on_key(key(KeyCode::Down)); // past /clear
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.input.as_str(), "$deploy ");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Project with `src/app.rs` and `README.md` for the `@` menu tests.
    fn file_menu_root(tag: &str) -> PathBuf {
        let root = temp_store_root(tag);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/app.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("README.md"), "# readme").unwrap();
        root
    }

    #[test]
    fn at_after_text_opens_file_menu_and_replaces_only_that_word() {
        let root = file_menu_root("files-word");
        let mut app = live_app(&root, vec![], None);
        app.conversations[0].agent = "strata".into();
        app.conversations[0].cwd = root.to_string_lossy().into_owned();
        type_str(&mut app, "mira ");
        assert!(app.menu_view(MenuField::Chat).is_none(), "no word, no menu");
        type_str(&mut app, "@app tail");
        for _ in 0..5 {
            app.on_key(key(KeyCode::Left));
        }
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Chat).is_some_and(|m| !m.loading)
        });
        let menu = app.menu_view(MenuField::Chat).unwrap();
        assert_eq!(menu.title, "Archivos");
        assert_eq!(menu.rows[0].label, "@src/app.rs");
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.input.as_str(), "mira @src/app.rs  tail");
        assert!(app.menu_view(MenuField::Chat).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn slash_word_opens_skills_never_files() {
        let root = file_menu_root("files-slash");
        let mut app = live_app(&root, vec![], None);
        app.conversations[0].agent = "claude-code".into();
        app.conversations[0].cwd = root.to_string_lossy().into_owned();
        type_str(&mut app, "/app");
        assert_eq!(app.menu_view(MenuField::Chat).unwrap().title, "Skills");
        app.input.set("ver@app");
        assert!(app.menu_view(MenuField::Chat).is_none(), "@ inside a word");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn enrage_orchestrator_input_opens_the_file_menu() {
        let fx = FakeHarness::new("files-orch", HISTORY);
        let mut app = enrage_app("files-orch", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        app.on_key(key(KeyCode::Char('o')));
        assert!(app.interact.typing);
        type_str(&mut app, "mira @REA");
        let view = app.menu_view(MenuField::Interact).expect("menu in Enrage");
        assert_eq!(view.title, "Archivos");
    }

    #[test]
    fn slash_after_text_opens_menu_and_replaces_only_that_word() {
        let root = temp_store_root("skills-word");
        write_deploy_skill(&root, ".claude/skills");
        let mut app = live_app(&root, vec![], None);
        app.conversations[0].agent = "claude-code".into();
        app.conversations[0].cwd = root.to_string_lossy().into_owned();
        app.skills = crate::skills::SkillCache::with_home(None);
        type_str(&mut app, "usa ");
        assert!(app.menu_view(MenuField::Chat).is_none(), "no word, no menu");
        type_str(&mut app, "/dep tail");
        for _ in 0..5 {
            app.on_key(key(KeyCode::Left));
        }
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Chat).is_some_and(|m| !m.loading)
        });
        assert_eq!(
            app.menu_view(MenuField::Chat).unwrap().rows[0].label,
            "/deploy"
        );
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.input.as_str(), "usa /deploy  tail");
        assert!(app.menu_view(MenuField::Chat).is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn enrage_orchestrator_input_opens_the_menu() {
        let home = temp_store_root("skills-orch-home");
        write_deploy_skill(&home, ".claude/skills");
        let fx = FakeHarness::new("skills-orch", HISTORY);
        let mut app = enrage_app("skills-orch", &fx);
        app.skills = crate::skills::SkillCache::with_home(Some(home.clone()));
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        app.on_key(key(KeyCode::Char('o')));
        assert!(app.interact.typing);
        assert_eq!(
            app.interact.typing_target(),
            app.interact.orchestrator_id().as_deref()
        );
        type_str(&mut app, "hola /dep");
        assert!(
            app.menu_view(MenuField::Chat).is_none(),
            "chat stays closed"
        );
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Interact).is_some_and(|m| !m.loading)
        });
        let (columns, _) = ui::layout(wheel_screen());
        assert!(app.enrage_menu_anchor(columns).is_some());
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.interact.input.as_str(), "hola /deploy ");
        assert!(
            app.interact.typing,
            "Tab completes, it does not leave typing"
        );
        assert!(app.enrage_active);
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn enrage_instance_input_menu_esc_closes_without_leaving() {
        use crate::roles::Role;
        let fx = FakeHarness::new("skills-inst", HISTORY);
        let mut app = enrage_app("skills-inst", &fx);
        app.interact.spawn(Role::Programador, "nope", "m1").ok();
        let state = EnrageState::build(fx.path(), &app.interact.pool).unwrap();
        app.enrage = Some(state);
        app.enrage_active = true;
        app.on_key(key(KeyCode::Char(']')));
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Enter));
        assert!(app.interact.typing);
        type_str(&mut app, "/");
        assert!(app.menu_view(MenuField::Interact).is_some());
        app.on_key(key(KeyCode::Esc));
        assert!(app.menu_view(MenuField::Interact).is_none());
        assert!(app.enrage_active, "Esc closes the menu, not Enrage");
        assert!(app.interact.typing);
        type_str(&mut app, "x");
        assert!(
            app.menu_view(MenuField::Interact).is_none(),
            "a dismissed word stays closed"
        );
        assert_eq!(app.interact.input.as_str(), "/x");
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
                    cache_read_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: None,
                    off_context: false,
                },
            ],
            None,
        );
        assert_eq!(app.agents.agents.len(), 1);
        type_str(&mut app, "ping");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.messages[0].role, Role::User);
        assert_eq!(app.messages[0].text(), "ping");

        tick_until(&mut app, |a| a.agents.agents[0].output_tokens == 3);
        assert_eq!(app.messages.len(), 2, "chunks merge into one message");
        assert_eq!(app.messages[1].role, Role::Agent);
        assert_eq!(app.messages[1].text(), "hola mundo");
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
        let texts: Vec<String> = app.messages.iter().map(|m| m.text()).collect();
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
                    cache_read_tokens: 0,
                    cache_creation_tokens: 0,
                    cost_usd: None,
                    off_context: false,
                },
            )
            .expect("append");

        let mut app = App::with_store_root(root.clone());
        app.load_conversations();
        app.on_key(key(KeyCode::BackTab)); // Chat -> Conversations
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.active.as_deref(), Some("old"));
        assert_eq!(app.messages.len(), 1);
        assert_eq!(app.messages[0].text(), "antes");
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
        assert_eq!(app.messages.last().unwrap().text(), "Base: SQLite");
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
        assert_eq!(app.messages.last().unwrap().text(), "Base: PG, SQLite");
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
        assert_eq!(app.input.as_str(), "", "keys must not reach the chat input");
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.settings.as_ref().unwrap().selected, 2);
        app.on_key(key(KeyCode::Up));
        assert_eq!(app.settings.as_ref().unwrap().selected, 1);
    }

    #[test]
    fn settings_keyboard_cycles_permission_and_persists() {
        let root = temp_store_root("settings-cycle");
        let mut app = App::with_store_root(root.clone());
        app.on_key(key(KeyCode::F(2)));
        app.on_key(key(KeyCode::Down)); // Claude Code, default Default
        app.on_key(key(KeyCode::Left)); // Default -> Yolo (wraps)
        app.on_key(key(KeyCode::Left)); // Yolo -> Plan
        assert_eq!(
            AppConfig::load(&root).0.mode("claude-code"),
            crate::config::PermissionMode::Plan
        );
        app.on_key(key(KeyCode::Enter)); // Plan -> Yolo
        assert_eq!(
            AppConfig::load(&root).0.mode("claude-code"),
            crate::config::PermissionMode::Yolo
        );
        // Editing args swallows 'q' instead of quitting.
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Enter));
        app.on_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn yolo_agent_gets_badge_when_loaded() {
        let root = temp_store_root("yolo-badge");
        let mut cfg = AppConfig::default();
        cfg.set_mode("claude-code", crate::config::PermissionMode::Yolo);
        cfg.save(&root).unwrap();
        let mut app = App::with_store_root(root.clone());
        app.ensure_agent(&SessionMeta {
            id: "s1".into(),
            title: "t".into(),
            agent: "claude-code".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 1,
        });
        assert!(app.agents.agents.iter().any(|a| a.yolo));
        std::fs::remove_dir_all(&root).ok();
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
        assert_eq!(
            app.input.as_str(),
            "",
            "the skipping key must not reach the chat"
        );
    }

    #[test]
    fn ctrl_c_still_quits_during_transition() {
        let mut app = App::new();
        app.start_transition(Direction::Enter);
        app.on_key(with_mods(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
    }

    struct NullFactory;

    impl crate::roles::pool::AdapterFactory for NullFactory {
        fn make(&self, _kind: &str, _model: &str) -> Box<dyn crate::agent::adapter::AgentAdapter> {
            Box::new(crate::agent::adapter::FakeAdapter::new(Vec::new()))
        }
    }

    fn fake_interact() -> Interact {
        Interact::new(std::sync::Arc::new(NullFactory))
    }

    fn enrage_app(tag: &str, harness: &FakeHarness) -> App {
        let mut app = App::with_store_root(temp_store_root(tag));
        app.interact = fake_interact();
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
    fn attach_harness_on_an_orchestrator_folder_loads_every_repo() {
        let root = temp_store_root("ws-root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("AGENTS.md"), "# orquestador\n").unwrap();
        for (repo, row) in [
            ("srv-a", "001|uno|PENDING|backend||\n"),
            ("srv-b", "001|dos|ENDED|frontend||\n"),
        ] {
            let claude = root.join(repo).join(".claude");
            std::fs::create_dir_all(&claude).unwrap();
            std::fs::write(claude.join("history.md"), row).unwrap();
        }
        let mut app = App::with_store_root(temp_store_root("ws-app"));
        app.interact = fake_interact();
        app.attach_harness(&root);
        let enrage = app.enrage.as_ref().expect("workspace harness attached");
        let ids: Vec<&str> = enrage
            .harness
            .features
            .iter()
            .map(|f| f.id.as_str())
            .collect();
        assert_eq!(ids, ["a:001", "b:001"]);
        assert!(app.harness_watcher.is_some());
        let _ = std::fs::remove_dir_all(&root);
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
        assert_eq!(app.input.as_str(), "e");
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

    fn conv_in(app: &mut App, dir: &std::path::Path) {
        app.add_conversation(SessionMeta {
            id: "c1".into(),
            title: "conv".into(),
            agent: "claude-code".into(),
            model: "sonnet".into(),
            cwd: dir.to_string_lossy().into_owned(),
            created_at: 1,
        });
        assert_eq!(app.active.as_deref(), Some("c1"));
    }

    #[test]
    fn e_in_conversation_detects_harness_in_its_cwd_and_binds_it() {
        let fx = FakeHarness::new("046-bind", HISTORY);
        // Process-cwd detection found nothing: the harness only exists in the conversation folder.
        let mut app = App::with_store_root(temp_store_root("046-bind"));
        app.interact = fake_interact();
        assert!(app.enrage.is_none());
        conv_in(&mut app, fx.path());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.enrage_active);
        assert_eq!(app.enrage.as_ref().unwrap().dir(), fx.path());
        assert!(
            app.interact
                .pool
                .by_role(crate::roles::Role::Orquestador)
                .is_empty(),
            "no orchestrator instance is launched"
        );
        assert_eq!(app.interact.orchestrator_id().as_deref(), Some("c1"));
        assert!(app.interact.bound_orchestrator());
        assert_eq!(app.interact.orch.root.as_deref(), Some(fx.path()));
    }

    #[test]
    fn e_in_conversation_without_harness_notices_and_stays_off() {
        let dir = temp_store_root("046-none");
        std::fs::create_dir_all(&dir).unwrap();
        let mut app = App::with_store_root(temp_store_root("046-none-root"));
        app.interact = fake_interact();
        conv_in(&mut app, &dir);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(!app.enrage_active);
        assert_eq!(app.notice.as_deref(), Some("no harness en este directorio"));
        assert!(app.interact.orchestrator_id().is_none());
    }

    #[test]
    fn toggling_off_unbinds_the_conversation() {
        let fx = FakeHarness::new("046-off", HISTORY);
        let mut app = App::with_store_root(temp_store_root("046-off"));
        app.interact = fake_interact();
        conv_in(&mut app, fx.path());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        assert!(app.interact.bound_orchestrator());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(!app.enrage_active);
        assert!(app.interact.orchestrator_id().is_none());
        assert!(!app.interact.bound_orchestrator());
    }

    #[test]
    fn bound_conversation_text_drives_commands_and_feedback_is_queued() {
        let fx = FakeHarness::new("046-drive", HISTORY);
        let mut app = App::with_store_root(temp_store_root("046-drive"));
        app.interact = fake_interact();
        app.interact.orch.settle = Duration::ZERO;
        conv_in(&mut app, fx.path());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        let block = "```dragon\n{\"cmd\":\"close\",\"instance\":\"nadie-9\"}\n```\n";
        app.on_live("c1", LiveMsg::Event(AgentEvent::Text(block.into())));
        let extra = std::mem::take(&mut app.bound_events);
        assert_eq!(
            extra.len(),
            1,
            "the conversation text reaches the orchestrator logic"
        );
        app.interact.pump_into_with(app.enrage.as_mut(), extra);
        app.interact.pump_into_with(app.enrage.as_mut(), Vec::new());
        let sent = app.interact.orch.take_outbox().join("\n");
        assert!(sent.contains("resultados de comandos"), "{sent}");
        assert!(sent.contains("ERR"), "{sent}");
        let chat = app.interact.orchestrator_chat().expect("orchestrator chat");
        assert!(chat.iter().any(|l| l.text.contains("dragon")));
    }

    #[test]
    fn esc_without_enrage_state_releases_binding() {
        let fx = FakeHarness::new("046-esc", HISTORY);
        let mut app = App::with_store_root(temp_store_root("046-esc"));
        app.interact = fake_interact();
        conv_in(&mut app, fx.path());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        app.enrage = None;
        app.on_key(key(KeyCode::Esc));
        assert!(!app.enrage_active);
        assert!(!app.interact.bound_orchestrator());
    }

    #[test]
    fn leaving_conversation_enrage_restores_process_cwd_harness() {
        let fx = FakeHarness::new("046-stale", HISTORY);
        let mut app = App::with_store_root(temp_store_root("046-stale"));
        app.interact = fake_interact();
        conv_in(&mut app, fx.path());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        assert_eq!(app.enrage.as_ref().unwrap().dir(), fx.path());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        let cwd = std::env::current_dir().unwrap();
        let expected = crate::harness::detect(&cwd).map(|_| cwd.clone());
        assert_eq!(
            app.enrage.as_ref().map(|e| e.dir().to_path_buf()),
            expected,
            "the conversation folder must not linger"
        );
    }

    #[test]
    fn undeliverable_outbox_is_requeued_with_notice() {
        let fx = FakeHarness::new("046-lost", HISTORY);
        let mut app = App::with_store_root(temp_store_root("046-lost"));
        app.interact = fake_interact();
        conv_in(&mut app, fx.path());
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        app.interact.orch.queue("uno");
        app.interact.orch.queue("dos");
        app.conversations.clear();
        app.flush_orchestrator_outbox();
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("orquestador"))
        );
        assert_eq!(app.interact.orch.take_outbox(), ["uno", "dos"]);
    }

    #[test]
    fn switching_conversation_releases_the_binding() {
        let fx = FakeHarness::new("046-switch", HISTORY);
        let mut app = App::with_store_root(temp_store_root("046-switch"));
        app.interact = fake_interact();
        conv_in(&mut app, fx.path());
        app.add_conversation(SessionMeta {
            id: "c2".into(),
            title: "otra".into(),
            agent: "claude-code".into(),
            model: "sonnet".into(),
            cwd: String::new(),
            created_at: 2,
        });
        app.activate("c1");
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        assert!(app.interact.bound_orchestrator());
        app.activate("c2");
        assert!(!app.enrage_active);
        assert!(!app.interact.bound_orchestrator());
    }

    #[test]
    fn bound_intro_has_no_executable_fences() {
        let intro = crate::orchestrator::bound_intro_prompt();
        assert!(!intro.contains("```"));
        assert!(intro.contains("\"cmd\":\"spawn\""));
        assert!(
            crate::roles::Role::Orquestador
                .prompt()
                .contains("```dragon")
        );
        assert!(
            crate::orchestrator::BlockParser::new()
                .feed(&intro)
                .is_empty(),
            "quoting the intro runs nothing"
        );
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
        let mut app = App::with_store_root(temp_store_root("route"));
        app.interact = fake_interact();
        for _ in 0..2 {
            app.interact
                .spawn(crate::roles::Role::Programador, "claude", "haiku")
                .unwrap();
        }
        app.enrage = EnrageState::build(fx.path(), &app.interact.pool);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.enrage_active);
        finish_transition(&mut app);

        type_str(&mut app, "abc");
        assert!(app.input.is_empty(), "chat must not receive keys");

        app.on_key(key(KeyCode::Right));
        assert_eq!(app.enrage.as_ref().unwrap().view.cursor.column, 1);

        app.on_key(key(KeyCode::Char(']'))); // pipeline: opens the first agent tab
        app.on_key(key(KeyCode::Char(']')));
        app.on_key(key(KeyCode::Tab)); // pipeline -> viewer
        let state = app.enrage.as_ref().unwrap();
        assert!(state.viewer_focus);
        assert_eq!(
            state.selected_instance_id().as_deref(),
            Some("programador-2")
        );
        app.on_key(key(KeyCode::Char('w')));
        assert_eq!(app.enrage.as_ref().unwrap().viewer.tabs.len(), 1);

        // Tab walks viewer -> (orchestrator) -> pipeline.
        for _ in 0..2 {
            app.on_key(key(KeyCode::Tab));
            let state = app.enrage.as_ref().unwrap();
            if !state.viewer_focus && state.focus == 0 {
                break;
            }
        }
        let state = app.enrage.as_ref().unwrap();
        assert!(!state.viewer_focus && state.focus == 0);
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
        app.on_key(key(KeyCode::Char(']'))); // opens the agent tab
        app.on_key(key(KeyCode::Tab)); // viewer
        app.on_key(key(KeyCode::Enter));
        assert!(app.interact.typing);
        app.on_key(key(KeyCode::Char('e')));
        assert!(app.enrage_active, "typing e must not leave Enrage");
        assert_eq!(app.interact.input.as_str(), "e");
    }

    #[test]
    fn entering_enrage_creates_orchestrator_once_and_o_esc_work() {
        let fx = FakeHarness::new("orch-keys", HISTORY);
        let mut app = enrage_app("orch-keys", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        assert_eq!(
            app.interact
                .pool
                .by_role(crate::roles::Role::Orquestador)
                .len(),
            1
        );
        app.on_key(key(KeyCode::Esc)); // leaves Enrage
        assert!(!app.enrage_active);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        assert_eq!(
            app.interact
                .pool
                .by_role(crate::roles::Role::Orquestador)
                .len(),
            1
        );
        assert_eq!(app.enrage.as_ref().unwrap().focus, 0);

        app.on_key(key(KeyCode::Char('o')));
        assert!(app.interact.typing);
        assert_eq!(
            app.enrage
                .as_ref()
                .unwrap()
                .selected_instance_id()
                .as_deref(),
            Some("orquestador-1")
        );
        type_str(&mut app, "hola");
        assert_eq!(app.interact.input.as_str(), "hola");
        app.on_key(key(KeyCode::Esc));
        assert!(!app.interact.typing);
        assert_eq!(
            app.enrage.as_ref().unwrap().focus,
            0,
            "Esc returns to the pipeline"
        );
        assert!(app.enrage_active);
    }

    #[test]
    fn orchestrator_panel_is_visible_in_enrage() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let fx = FakeHarness::new("orch-ui", HISTORY);
        let mut app = enrage_app("orch-ui", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("o para escribir al orquestador"));
    }

    /// Draws the whole app on a 140x40 screen and returns the buffer text.
    fn draw_text(app: &App) -> String {
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    fn alt_enter() -> KeyEvent {
        with_mods(KeyCode::Enter, KeyModifiers::ALT)
    }

    /// Enrage with a launched orchestrator, typing to it (068).
    fn enrage_typing_orchestrator(tag: &str) -> (App, FakeHarness) {
        let (mut app, fx) =
            enrage_app_with(tag, PIPELINE_CARDS, vec![crate::roles::Role::Orquestador]);
        app.on_key(key(KeyCode::Char('o')));
        assert!(app.interact.typing);
        (app, fx)
    }

    #[test]
    fn enrage_orchestrator_input_is_a_titled_box_with_placeholder() {
        let (app, _fx) = enrage_app_with(
            "box-orch",
            PIPELINE_CARDS,
            vec![crate::roles::Role::Orquestador],
        );
        let text = draw_text(&app);
        assert!(text.contains("Mensaje"), "title of the box");
        assert!(text.contains("o para escribir al orquestador"));
        let (_, _, panel) = enrage_areas();
        let [_, input] = orchestrator::panel_parts(panel, &app.interact);
        assert_eq!(input.height, 3, "bordered box with one text row");
    }

    #[test]
    fn enrage_orchestrator_input_grows_with_lines_up_to_the_configured_maximum() {
        let (mut app, _fx) = enrage_typing_orchestrator("grow-orch");
        let (_, _, panel) = enrage_areas();
        let height = |app: &App| orchestrator::panel_parts(panel, &app.interact)[1].height;
        assert_eq!(height(&app), 3);
        type_str(&mut app, "uno");
        app.on_key(alt_enter());
        type_str(&mut app, "dos");
        app.on_key(alt_enter());
        type_str(&mut app, "tres");
        assert_eq!(app.interact.input.as_str(), "uno\ndos\ntres");
        assert_eq!(height(&app), 5);
        let text = draw_text(&app);
        assert!(text.contains("uno") && text.contains("tres"));
        for _ in 0..10 {
            app.on_key(alt_enter());
        }
        assert_eq!(height(&app), 7, "default maximum of 5 rows plus border");
        app.interact.chat_cfg.input_max_lines = 12;
        assert!(height(&app) > 7, "the maximum is read live from the config");
        app.interact.chat_cfg.input_max_lines = 3;
        assert_eq!(height(&app), 5);
    }

    #[test]
    fn enrage_line_style_is_one_row_for_orchestrator_and_session() {
        let (mut app, _fx) = enrage_typing_orchestrator("line-orch");
        app.interact.chat_cfg.input_style = crate::config::InputStyle::Line;
        type_str(&mut app, "a");
        app.on_key(alt_enter());
        type_str(&mut app, "b");
        let (_, viewer, panel) = enrage_areas();
        assert_eq!(orchestrator::panel_parts(panel, &app.interact)[1].height, 1);
        let text = draw_text(&app);
        assert!(!text.contains("Mensaje"), "no box title in line style");
        assert!(text.contains("> "));
        let [_, content, _] =
            crate::enrage_viewer::parts(&app.enrage.as_ref().unwrap().viewer, viewer);
        assert_eq!(
            interact::session_input_box(content, &app.interact, "programador-1").height,
            1
        );
    }

    #[test]
    fn enrage_input_keys_newline_cancel_and_send() {
        let (mut app, _fx) = enrage_typing_orchestrator("keys-orch");
        type_str(&mut app, "a");
        app.on_key(with_mods(KeyCode::Enter, KeyModifiers::SHIFT));
        type_str(&mut app, "b");
        assert_eq!(app.interact.input.as_str(), "a\nb");
        app.on_key(key(KeyCode::Esc));
        assert!(!app.interact.typing, "Esc stops typing");
        assert_eq!(app.interact.input.as_str(), "a\nb", "text is kept");
        app.on_key(key(KeyCode::Char('o')));
        assert!(app.interact.typing);
        app.on_key(key(KeyCode::Enter));
        assert!(app.interact.input.is_empty(), "Enter sends the text");
    }

    #[test]
    fn enrage_session_message_box_grows_and_shows_text() {
        let (mut app, _fx) = enrage_app_with(
            "box-session",
            PIPELINE_CARDS,
            vec![crate::roles::Role::Programador],
        );
        app.enrage.as_mut().unwrap().open_instance("programador-1");
        app.enrage.as_mut().unwrap().focus_viewer();
        assert!(draw_text(&app).contains("Enter para escribir"));
        app.interact.start_typing(Some("programador-1".into()));
        type_str(&mut app, "x");
        app.on_key(alt_enter());
        type_str(&mut app, "y");
        let (_, viewer, _) = enrage_areas();
        let [_, content, _] =
            crate::enrage_viewer::parts(&app.enrage.as_ref().unwrap().viewer, viewer);
        let boxed = interact::session_input_box(content, &app.interact, "programador-1");
        assert_eq!(boxed.height, 4, "two text rows plus the border");
        let text = draw_text(&app);
        assert!(text.contains("Mensaje") && text.contains('y'));
    }

    #[test]
    fn click_on_second_row_of_multiline_enrage_input_places_the_cursor_there() {
        let (mut app, _fx) = enrage_typing_orchestrator("click-multi");
        app.interact.input.set("uno\ndos");
        let (_, _, panel) = enrage_areas();
        let text = orchestrator::panel_input_text(panel, &app.interact);
        assert_eq!(text.height, 2);
        // The text must have been drawn once so the click uses its scroll.
        let _ = draw_text(&app);
        left_click(&mut app, text.x + 1, text.y + 1);
        assert!(app.interact.typing);
        assert_eq!(app.interact.input.cursor(), 5, "second row, one column in");
    }

    #[test]
    fn page_keys_scroll_the_orchestrator_and_session_transcripts_while_typing() {
        let (mut app, _fx) = enrage_typing_orchestrator("pages-orch");
        let orch = app.interact.orchestrator_id().unwrap();
        app.on_key(key(KeyCode::PageUp));
        assert_eq!(
            app.interact.transcript_offset(&orch),
            usize::from(PAGE_LINES)
        );
        app.on_key(key(KeyCode::PageDown));
        assert_eq!(app.interact.transcript_offset(&orch), 0);
        app.on_key(key(KeyCode::PageDown));
        assert_eq!(
            app.interact.transcript_offset(&orch),
            0,
            "never below the tail"
        );

        app.interact.start_typing(Some("programador-1".into()));
        app.on_key(key(KeyCode::PageUp));
        assert_eq!(
            app.interact.transcript_offset("programador-1"),
            usize::from(PAGE_LINES)
        );
        assert_eq!(
            app.interact.transcript_offset(&orch),
            0,
            "orchestrator untouched"
        );
    }

    #[test]
    fn wheel_over_session_transcript_scrolls_it_not_the_reasoning() {
        let (mut app, _fx) = enrage_app_with(
            "wheel-session",
            PIPELINE_CARDS,
            vec![crate::roles::Role::Programador],
        );
        app.enrage.as_mut().unwrap().open_instance("programador-1");
        let (columns, _) = ui::layout(wheel_screen());
        let chat = app.enrage_chat_at(columns, ratatui::layout::Position::new(0, 0));
        assert!(chat.is_none());
        let (_, viewer, _) = enrage_areas();
        let [_, content, _] =
            crate::enrage_viewer::parts(&app.enrage.as_ref().unwrap().viewer, viewer);
        let chat_area = interact::session_chat_area(content, &app.interact, "programador-1");
        turn(&mut app, true, chat_area.x + 1, chat_area.y + 1);
        assert_eq!(
            app.interact.transcript_offset("programador-1"),
            usize::from(WHEEL_LINES)
        );
    }

    #[test]
    fn enrage_menus_render_for_slash_and_at() {
        let home = temp_store_root("menus-render-home");
        write_deploy_skill(&home, ".claude/skills");
        let (mut app, _fx) = enrage_typing_orchestrator("menus-render");
        app.skills = crate::skills::SkillCache::with_home(Some(home.clone()));
        type_str(&mut app, "/dep");
        tick_until(&mut app, |a| {
            a.menu_view(MenuField::Interact).is_some_and(|m| !m.loading)
        });
        let text = draw_text(&app);
        assert!(
            text.contains("Skills") && text.contains("/deploy"),
            "slash menu"
        );
        app.interact.input.clear();
        type_str(&mut app, "@REA");
        assert_eq!(
            app.menu_view(MenuField::Interact).map(|m| m.title),
            Some("Archivos")
        );
        assert!(draw_text(&app).contains("Archivos"), "file menu is drawn");
        let _ = std::fs::remove_dir_all(home);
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
    fn settings_toggle_turns_transition_off_and_persists() {
        let fx = FakeHarness::new("tr-setting", HISTORY);
        let mut app = enrage_app("tr-setting", &fx);
        let root = app.store_root.clone();
        let general = crate::settings::GENERAL_ROW;
        let toggle = |app: &mut App| {
            app.on_key(key(KeyCode::F(2)));
            for _ in 0..general {
                app.on_key(key(KeyCode::Down));
            }
            app.on_key(key(KeyCode::Enter));
            app.on_key(key(KeyCode::Esc));
        };
        toggle(&mut app);
        assert!(app.reduced_motion, "option turned on");
        assert!(AppConfig::load(&root).0.reduced_motion, "persisted");
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.enrage_active, "Enrage still toggles");
        assert!(app.transition.is_none(), "no sweep with the option on");
        assert!(App::with_store_root(root.clone()).reduced_motion, "reloads");
        toggle(&mut app);
        assert!(!app.reduced_motion, "option turned off");
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert!(app.transition.is_some(), "sweep back with the option off");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn env_override_keeps_reduced_motion_whatever_the_option() {
        let fx = FakeHarness::new("tr-env", HISTORY);
        let mut app = enrage_app("tr-env", &fx);
        app.reduced_motion_env = true;
        app.reduced_motion = true;
        app.settings = Some(SettingsScreen::open(app.store_root.clone()));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Enter));
        assert!(app.reduced_motion, "env still forces it on");
        std::fs::remove_dir_all(&app.store_root).ok();
    }

    #[test]
    fn reduced_motion_env_value_must_be_one() {
        assert!(reduced_motion_from_env(Some("1")));
        assert!(!reduced_motion_from_env(Some("0")));
        assert!(!reduced_motion_from_env(None));
    }

    // ---- feature 036: collapsible blocks ----------------------------------

    use crate::actions::test_support::{FakeLauncher, temp_dir};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use serde_json::json;

    const SCREEN_W: u16 = 120;
    const SCREEN_H: u16 = 30;

    struct Fx {
        app: App,
        root: PathBuf,
        launcher: FakeLauncher,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).ok();
        }
    }

    #[test]
    fn alt_m_cycles_the_narrator_only_in_claude_conversations() {
        use crate::config::Narrator;
        let mut fx = fixture("narrator-key");
        fx.app.focus = Focus::Chat;
        fx.app
            .on_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT));
        assert_eq!(fx.app.narrator, Narrator::On);
        let saved = AppConfig::load(&fx.root.join("store")).0;
        assert_eq!(saved.narrator, Narrator::On, "persisted");
        fx.app.conversations[0].agent = "codex".into();
        fx.app
            .on_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT));
        assert_eq!(fx.app.narrator, Narrator::On, "no control for codex");
    }

    fn fixture(tag: &str) -> Fx {
        let root = temp_dir(tag);
        let cwd = root.join("proj");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("a.txt"), "contenido actual\nsegunda").unwrap();
        std::fs::write(root.join("fuera.txt"), "secreto").unwrap();
        let meta = SessionMeta {
            id: "s1".into(),
            title: "t".into(),
            agent: "claude-code".into(),
            model: String::new(),
            cwd: cwd.to_string_lossy().into_owned(),
            created_at: 1,
        };
        let mut app = App::with_store_root(root.join("store"));
        // These tests click single tool rows; grouping has its own tests.
        app.interact.chat_cfg.group_tools = false;
        SessionStore::new(root.join("store")).create(&meta).unwrap();
        app.conversations.push(meta);
        app.active = Some("s1".into());
        let launcher = FakeLauncher::default();
        app.launcher = Box::new(launcher.clone());
        app.save_dir = Some(root.join("descargas"));
        app.temp_dir = root.join("tmp");
        Fx {
            app,
            root,
            launcher,
        }
    }

    fn live(app: &mut App, event: AgentEvent) {
        app.on_live("s1", LiveMsg::Event(event));
    }

    fn call(id: &str, name: &str, args: serde_json::Value) -> AgentEvent {
        AgentEvent::ToolCall {
            id: id.into(),
            name: name.into(),
            args,
        }
    }

    fn result(id: &str, output: &str, is_error: bool) -> AgentEvent {
        AgentEvent::ToolResult {
            id: id.into(),
            output: output.into(),
            is_error,
        }
    }

    /// Edit on a.txt, Bash, then text with a rust fence.
    fn feed_scenario(app: &mut App) {
        live(app, AgentEvent::Text("voy a editar".into()));
        live(
            app,
            call(
                "e1",
                "Edit",
                json!({"file_path":"a.txt","old_string":"x","new_string":"y\nz"}),
            ),
        );
        live(app, call("b1", "Bash", json!({"command":"ls -la"})));
        live(app, result("b1", "total 0", false));
        live(app, result("e1", "ok", false));
        live(
            app,
            AgentEvent::Text("mira:\n```rust\nfn a() {}\n```".into()),
        );
    }

    fn screen(app: &App) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(SCREEN_W, SCREEN_H)).unwrap();
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn row_text(buf: &Buffer, y: u16) -> String {
        (0..SCREEN_W).map(|x| buf[(x, y)].symbol()).collect()
    }

    fn find_row(buf: &Buffer, needle: &str) -> Option<u16> {
        (0..SCREEN_H).find(|y| row_text(buf, *y).contains(needle))
    }

    fn all_text(app: &App) -> String {
        let buf = screen(app);
        (0..SCREEN_H)
            .map(|y| row_text(&buf, y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn click(app: &mut App, x: u16, y: u16) {
        app.on_mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            },
            Rect::new(0, 0, SCREEN_W, SCREEN_H),
        );
    }

    fn keys_of(app: &App) -> Vec<String> {
        blocks::items(&app.messages, "s1")
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    }

    #[test]
    fn events_become_ordered_blocks_with_results_matched_by_id() {
        let mut fx = fixture("ev");
        feed_scenario(&mut fx.app);
        assert_eq!(fx.app.messages.len(), 1, "one agent turn");
        let blocks = &fx.app.messages[0].blocks;
        assert_eq!(blocks.len(), 4);
        assert!(matches!(&blocks[0], Block::Text(t) if t == "voy a editar"));
        assert!(
            matches!(&blocks[1], Block::Tool { id, result: Some((o, false)), .. } if id == "e1" && o == "ok")
        );
        assert!(
            matches!(&blocks[2], Block::Tool { id, result: Some((o, _)), .. } if id == "b1" && o == "total 0")
        );
        assert!(matches!(&blocks[3], Block::Text(t) if t.contains("```rust")));
        assert_eq!(keys_of(&fx.app).len(), 3, "edit, bash and the rust fence");
    }

    #[test]
    fn blocks_render_collapsed_with_summary_rows() {
        let mut fx = fixture("collapsed");
        feed_scenario(&mut fx.app);
        let text = all_text(&fx.app);
        assert!(text.contains("a.txt"), "edit path in summary");
        assert!(
            text.contains("Archivos listados"),
            "listing outcome in summary"
        );
        assert!(text.contains("rust") && text.contains("1 lineas"));
        assert!(text.contains("+2") && text.contains("-1"), "line counts");
        assert!(!text.contains("fn a()"), "code body hidden while collapsed");
        assert!(!text.contains("total 0"), "result hidden while collapsed");
        assert!(!text.contains("Guardar"));
    }

    #[test]
    fn click_on_row_toggles_block_and_shows_buttons() {
        let mut fx = fixture("click");
        feed_scenario(&mut fx.app);
        let buf = screen(&fx.app);
        let y = find_row(&buf, "Archivos listados").expect("listing row");
        click(&mut fx.app, 40, y);
        let text = all_text(&fx.app);
        assert!(text.contains("total 0"), "result visible once expanded");
        assert!(text.contains("Copiar"));
        assert!(!text.contains("Guardar"), "Bash has no file buttons");
        assert_eq!(fx.app.focus, Focus::Chat);
        click(&mut fx.app, 40, y);
        assert!(
            !all_text(&fx.app).contains("total 0"),
            "second click collapses"
        );
    }

    #[test]
    fn edit_block_offers_all_buttons_and_click_runs_view() {
        let mut fx = fixture("btn");
        feed_scenario(&mut fx.app);
        let buf = screen(&fx.app);
        let y = find_row(&buf, "a.txt").unwrap();
        click(&mut fx.app, 40, y);
        let buf = screen(&fx.app);
        let by = find_row(&buf, "Ver (v)").expect("button row");
        let line = row_text(&buf, by);
        for label in ["Ver", "Guardar", "Abrir", "Copiar"] {
            assert!(line.contains(label), "{label} missing: {line}");
        }
        let byte = line.find("Ver (v)").unwrap();
        let col = line[..byte].chars().count() as u16;
        click(&mut fx.app, col, by);
        let viewer = fx.app.viewer.as_ref().expect("viewer open");
        assert_eq!(viewer.lines[0], "contenido actual");
        assert!(all_text(&fx.app).contains("contenido actual"));
        fx.app.on_key(key(KeyCode::Esc));
        assert!(fx.app.viewer.is_none());
    }

    #[test]
    fn keyboard_focus_enter_and_expand_all() {
        let mut fx = fixture("kbd");
        feed_scenario(&mut fx.app);
        let keys = keys_of(&fx.app);
        fx.app.on_key(key(KeyCode::Up));
        assert_eq!(
            fx.app.blocks.focus.as_deref(),
            Some(keys[2].as_str()),
            "Up starts at the last block"
        );
        fx.app.on_key(key(KeyCode::Up));
        fx.app.on_key(with_mods(KeyCode::Up, KeyModifiers::CONTROL));
        assert_eq!(fx.app.blocks.focus.as_deref(), Some(keys[0].as_str()));
        fx.app.on_key(key(KeyCode::Down));
        assert_eq!(fx.app.blocks.focus.as_deref(), Some(keys[1].as_str()));
        fx.app.on_key(key(KeyCode::Enter));
        assert!(fx.app.blocks.is_expanded(&keys[1]));
        assert!(
            fx.app.messages.last().unwrap().role == Role::Agent,
            "Enter did not send"
        );
        fx.app.on_key(key(KeyCode::Enter));
        assert!(!fx.app.blocks.is_expanded(&keys[1]));
        fx.app.on_key(key(KeyCode::Char('+')));
        assert!(keys.iter().all(|k| fx.app.blocks.is_expanded(k)));
        fx.app.on_key(key(KeyCode::Char('-')));
        assert!(fx.app.blocks.expanded.is_empty());
        fx.app.on_key(key(KeyCode::Char('j')));
        assert_eq!(fx.app.blocks.focus.as_deref(), Some(keys[2].as_str()));
        fx.app.on_key(key(KeyCode::Esc));
        assert!(fx.app.blocks.focus.is_none());
        assert!(fx.app.input.is_empty());
    }

    #[test]
    fn typing_is_not_swallowed_by_block_keys() {
        let mut fx = fixture("typing");
        feed_scenario(&mut fx.app);
        type_str(&mut fx.app, "hola");
        fx.app.on_key(key(KeyCode::Up));
        assert!(fx.app.blocks.focus.is_none());
        assert_eq!(fx.app.input.as_str(), "hola");
    }

    #[test]
    fn shortcuts_view_save_open_copy_with_fake_launcher() {
        let mut fx = fixture("short");
        feed_scenario(&mut fx.app);
        let keys = keys_of(&fx.app);
        // Edit block: expand, then v / g / o.
        fx.app.on_key(key(KeyCode::Up));
        fx.app.on_key(key(KeyCode::Up));
        fx.app.on_key(key(KeyCode::Up));
        fx.app.on_key(key(KeyCode::Enter));
        fx.app.on_key(key(KeyCode::Char('v')));
        assert!(fx.app.viewer.is_some(), "{:?}", fx.app.notice);
        fx.app.on_key(key(KeyCode::Esc));

        fx.app.on_key(key(KeyCode::Char('g')));
        let prompt = fx.app.save_prompt.as_ref().expect("save prompt");
        assert!(prompt.dir.ends_with("descargas"));
        fx.app.on_key(key(KeyCode::Enter));
        assert!(fx.app.save_prompt.is_none());
        let saved = fx.root.join("descargas").join("a.txt");
        assert_eq!(
            std::fs::read_to_string(&saved).unwrap(),
            "contenido actual\nsegunda"
        );
        assert!(fx.app.notice.as_deref().unwrap().contains("guardado"));
        // Saving again must not overwrite silently.
        fx.app.on_key(key(KeyCode::Char('g')));
        fx.app.on_key(key(KeyCode::Enter));
        assert!(fx.app.save_prompt.is_some(), "asks before overwriting");
        fx.app.on_key(key(KeyCode::Enter));
        assert!(fx.root.join("descargas").join("a (1).txt").exists());

        fx.app.on_key(key(KeyCode::Char('o')));
        let opened = fx.launcher.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 1);
        assert!(opened[0].ends_with("a.txt"));

        // Code block: copy and open (written to the temp dir first).
        fx.app.blocks.focus = Some(keys[2].clone());
        fx.app.blocks.expanded.insert(keys[2].clone());
        fx.app.on_key(key(KeyCode::Char('c')));
        assert_eq!(fx.launcher.copied.lock().unwrap().as_slice(), ["fn a() {}"]);
        fx.app.on_key(key(KeyCode::Char('o')));
        let opened = fx.launcher.opened.lock().unwrap().clone();
        assert_eq!(opened.len(), 2);
        assert!(opened[1].starts_with(&fx.app.temp_dir));
        assert_eq!(std::fs::read_to_string(&opened[1]).unwrap(), "fn a() {}");
    }

    #[test]
    fn paths_outside_the_session_cwd_are_never_read_or_opened() {
        let mut fx = fixture("outside");
        live(
            &mut fx.app,
            call("r1", "Read", json!({"file_path":"../fuera.txt"})),
        );
        let key0 = keys_of(&fx.app)[0].clone();
        fx.app.blocks.focus = Some(key0.clone());
        fx.app.blocks.expanded.insert(key0);
        let text = all_text(&fx.app);
        assert!(!text.contains("Ver (v)"), "no buttons for an outside path");
        fx.app.on_key(key(KeyCode::Char('v')));
        assert!(fx.app.viewer.is_none());
        fx.app.on_key(key(KeyCode::Char('o')));
        assert!(fx.launcher.opened.lock().unwrap().is_empty());
        assert!(fx.app.notice.is_some(), "error becomes a notice");

        // The agent's own Write content may still be viewed, never the real file.
        live(
            &mut fx.app,
            call(
                "w1",
                "Write",
                json!({"file_path":"../fuera.txt","content":"mio"}),
            ),
        );
        let k = keys_of(&fx.app)[1].clone();
        fx.app.blocks.focus = Some(k.clone());
        fx.app.blocks.expanded.insert(k);
        fx.app.on_key(key(KeyCode::Char('v')));
        assert_eq!(fx.app.viewer.as_ref().unwrap().lines, vec!["mio"]);
    }

    #[test]
    fn ver_opens_a_viewer_tab_while_enrage_is_active() {
        let mut fx = fixture("ver-enrage");
        let harness = FakeHarness::new("ver-enrage", HISTORY);
        live(
            &mut fx.app,
            call(
                "w1",
                "Write",
                json!({"file_path":"nota.txt","content":"hola visor"}),
            ),
        );
        let k = keys_of(&fx.app)[0].clone();
        fx.app.blocks.expanded.insert(k.clone());
        fx.app.enrage = EnrageState::build(harness.path(), &fx.app.interact.pool);
        fx.app.enrage_active = true;
        fx.app.run_block_action(&k, Action::View);
        assert!(fx.app.viewer.is_none(), "no full-screen viewer in Enrage");
        let state = fx.app.enrage.as_ref().unwrap();
        assert!(state.viewer_focus);
        assert_eq!(state.viewer.tabs.len(), 1);
        assert_eq!(state.viewer.tabs[0].title, "nota.txt");
    }

    #[test]
    fn ctrl_o_prompts_for_a_path_and_opens_it_inside_the_project() {
        let fx = FakeHarness::new("ctrl-o", HISTORY);
        let mut app = enrage_app("ctrl-o", &fx);
        app.on_key(with_mods(KeyCode::Char('e'), KeyModifiers::CONTROL));
        finish_transition(&mut app);
        app.on_key(with_mods(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert!(app.enrage.as_ref().unwrap().viewer.prompting());
        type_str(&mut app, "e"); // swallowed by the prompt, Enrage stays on
        assert!(app.enrage_active);
        app.on_key(key(KeyCode::Backspace));
        type_str(&mut app, ".claude/history.md");
        app.on_key(key(KeyCode::Enter));
        let state = app.enrage.as_ref().unwrap();
        assert!(!state.viewer.prompting());
        assert_eq!(state.viewer.tabs[0].title, "history.md");

        app.on_key(with_mods(KeyCode::Char('o'), KeyModifiers::CONTROL));
        type_str(&mut app, "../fuera.txt");
        app.on_key(key(KeyCode::Enter));
        assert!(app.notice.is_some(), "outside path rejected with a notice");
        assert_eq!(app.enrage.as_ref().unwrap().viewer.tabs.len(), 1);
    }

    #[test]
    fn enter_on_an_assigned_card_opens_its_agent_tab() {
        use crate::roles::Role;
        let fx = FakeHarness::new("enter-card", HISTORY);
        let mut app = enrage_app("enter-card", &fx);
        app.interact.spawn(Role::Programador, "nope", "m1").ok();
        app.enrage = EnrageState::build(fx.path(), &app.interact.pool);
        app.enrage_active = true;
        app.enrage.as_mut().unwrap().view.select_column(1); // 002 IN_PROCESS
        app.interact
            .pool
            .assign_feature("programador-1", "002")
            .unwrap();
        app.on_key(key(KeyCode::Enter));
        let state = app.enrage.as_ref().unwrap();
        assert!(state.viewer_focus);
        assert_eq!(state.viewer.active_agent(), Some("programador-1"));
    }

    #[test]
    fn expanded_body_is_capped_and_ver_mas_reveals_the_rest() {
        let mut fx = fixture("cap");
        let body = (0..40)
            .map(|i| format!("fila{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        live(
            &mut fx.app,
            AgentEvent::Text(format!("```txt\n{body}\n```")),
        );
        let k = keys_of(&fx.app)[0].clone();
        fx.app.blocks.toggle(&k);
        let text = all_text(&fx.app);
        assert!(text.contains("fila0") && text.contains("fila11"));
        assert!(!text.contains("fila12"), "capped at 12 rows");
        assert!(text.contains("ver mas"));
        let buf = screen(&fx.app);
        let y = find_row(&buf, "ver mas").unwrap();
        click(&mut fx.app, 34, y);
        assert!(fx.app.blocks.full.contains(&k));
        fx.app.scroll = 0;
        assert!(all_text(&fx.app).contains("fila39"));
    }

    #[test]
    fn ascii_mode_renders_block_rows_without_unicode_glyphs() {
        let mut fx = fixture("ascii");
        feed_scenario(&mut fx.app);
        let k = keys_of(&fx.app)[0].clone();
        fx.app.blocks.toggle(&k);
        crate::icons::with_ascii(true, || {
            let buf = screen(&fx.app);
            let y = find_row(&buf, "a.txt").unwrap();
            let chat: String = (28..88).map(|x| buf[(x, y)].symbol()).collect();
            assert!(chat.is_ascii(), "{chat:?}");
            assert!(find_row(&buf, "Ver (v)").is_some());
        });
    }

    #[test]
    fn collapse_state_persists_across_conversation_switch() {
        let mut fx = fixture("persist");
        feed_scenario(&mut fx.app);
        let k = keys_of(&fx.app)[0].clone();
        fx.app.blocks.toggle(&k);
        let other = SessionMeta {
            id: "s2".into(),
            title: "otra".into(),
            agent: "codex".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 2,
        };
        fx.app.conversations.push(other);
        fx.app.activate("s2");
        fx.app.activate("s1");
        assert!(fx.app.blocks.is_expanded(&k));
    }

    /// Orchestrator with a finished tool call in its panel (feature 051): the
    /// app, the orchestrator id and the key of the tool block.
    fn enrage_with_orchestrator_tool(tag: &str) -> (App, FakeHarness, String, String) {
        use crate::roles::Role;
        let (mut app, fx) = enrage_app_with(tag, PIPELINE_CARDS, vec![Role::Orquestador]);
        let id = app.interact.orchestrator_id().expect("orchestrator");
        app.interact
            .chats
            .entry(id.clone())
            .or_default()
            .push(crate::interact::ChatLine {
                user: false,
                system: false,
                text: String::new(),
                peer: None,
                block: Some(Block::Tool {
                    id: "t1".into(),
                    name: "Bash".into(),
                    args: serde_json::json!({"command": "cargo test"}),
                    result: Some(("ok".into(), false)),
                }),
            });
        let key = blocks::items(&app.interact.transcript(&id), &id)
            .pop()
            .expect("the tool block")
            .0;
        (app, fx, id, key)
    }

    #[test]
    fn click_on_a_block_row_of_the_orchestrator_panel_toggles_it() {
        let (mut app, _fx, _id, key) = enrage_with_orchestrator_tool("block-click");
        let (_, _, panel) = enrage_areas();
        let [chat, _] = orchestrator::panel_parts(panel, &app.interact);
        let layout = app
            .interact
            .panel_layout(usize::from(chat.width), Path::new("."));
        let row = layout.block_rows.iter().find(|(k, _)| *k == key).unwrap().1;
        let top = interact::chat_top(layout.lines.len(), usize::from(chat.height), 0);
        let y = chat.y + (row - top) as u16;
        left_click(&mut app, chat.x + 1, y);
        assert!(
            app.interact.blocks.is_expanded(&key),
            "click opens the block"
        );
        assert_eq!(app.interact.blocks.focus.as_deref(), Some(key.as_str()));
        left_click(&mut app, chat.x + 1, y);
        assert!(
            !app.interact.blocks.is_expanded(&key),
            "second click folds it"
        );
    }

    #[test]
    fn block_keys_act_on_the_focused_block_when_not_typing() {
        let (mut app, _fx, _id, key) = enrage_with_orchestrator_tool("block-keys");
        app.enrage
            .as_mut()
            .expect("enrage")
            .focus_role(crate::roles::Role::Orquestador);
        app.on_enrage_key(KeyEvent::from(KeyCode::Down));
        assert_eq!(app.interact.blocks.focus.as_deref(), Some(key.as_str()));
        app.on_enrage_key(KeyEvent::from(KeyCode::Enter));
        assert!(app.interact.blocks.is_expanded(&key));
        app.on_enrage_key(KeyEvent::from(KeyCode::Char('-')));
        assert!(!app.interact.blocks.is_expanded(&key));
        app.on_enrage_key(KeyEvent::from(KeyCode::Char('+')));
        assert!(app.interact.blocks.is_expanded(&key));
        assert!(!app.interact.typing, "block keys never start typing");
    }

    #[test]
    fn block_keys_do_not_steal_letters_while_typing() {
        let (mut app, _fx, id, key) = enrage_with_orchestrator_tool("block-typing");
        app.interact.blocks.focus = Some(key.clone());
        app.interact.start_typing(Some(id.clone()));
        for c in ['j', 'k', '+', '-', 'o', 'v', 'c', 'g'] {
            app.on_enrage_key(KeyEvent::from(KeyCode::Char(c)));
        }
        assert_eq!(app.interact.input.as_str(), "jk+-ovcg");
        assert!(!app.interact.blocks.is_expanded(&key));
        assert_eq!(app.interact.blocks.focus.as_deref(), Some(key.as_str()));
    }

    #[test]
    fn chat_option_in_settings_reaches_all_chats_live() {
        let fx = FakeHarness::new("chat-live", HISTORY);
        let mut app = enrage_app("chat-live", &fx);
        let root = app.store_root.clone();
        app.on_key(key(KeyCode::F(2)));
        for _ in 0..crate::settings::CHAT_ROW {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Right));
        assert_eq!(
            app.interact.chat_cfg.headers,
            crate::config::HeaderStyle::Compact
        );
        assert_eq!(app.chat_layout(40).lines.len(), 0);
        assert_eq!(
            AppConfig::load(&root).0.chat.headers,
            crate::config::HeaderStyle::Compact
        );
        assert_eq!(
            App::with_store_root(root.clone()).interact.chat_cfg.headers,
            crate::config::HeaderStyle::Compact,
            "reloads"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    fn usage_event(input: u64, output: u64, cost: Option<f64>) -> AgentEvent {
        AgentEvent::Usage {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: cost,
            off_context: false,
        }
    }

    #[test]
    fn usage_events_become_one_footer_per_turn_in_the_chat() {
        let mut fx = fixture("footer");
        let app = &mut fx.app;
        app.agents
            .agents
            .push(AgentInfo::new("s1", "t", "sonnet-x", Status::Running));
        live(app, AgentEvent::Text("respuesta".into()));
        live(app, usage_event(1200, 300, Some(0.01)));
        live(app, usage_event(100, 50, Some(0.02)));
        let usage: Vec<&Block> = app
            .messages
            .iter()
            .flat_map(|m| m.blocks.iter())
            .filter(|b| matches!(b, Block::Usage { .. }))
            .collect();
        assert_eq!(usage.len(), 1, "summed in one block");
        let text = all_text(app);
        assert!(text.contains("sonnet-x"), "{text}");
        assert!(text.contains("1.3k ent / 350 sal"), "{text}");
        assert!(text.contains("$0.0300"), "{text}");
        app.interact.chat_cfg.turn_footer = false;
        assert!(!all_text(app).contains("1.3k ent"));
    }

    #[test]
    fn usage_without_an_agent_message_is_ignored_in_the_chat() {
        let mut fx = fixture("footer-none");
        live(&mut fx.app, usage_event(5, 5, None));
        assert!(fx.app.messages.is_empty());
    }

    #[test]
    fn grouped_tools_are_one_focus_stop_and_expand_with_enter() {
        let mut fx = fixture("group-focus");
        let app = &mut fx.app;
        app.interact.chat_cfg.group_tools = true;
        for i in 0..3 {
            live(
                app,
                call(
                    &format!("t{i}"),
                    "Bash",
                    serde_json::json!({"command": "ls"}),
                ),
            );
        }
        let text = all_text(app);
        assert!(text.contains("3 herramientas"), "{text}");
        app.on_key(key(KeyCode::Up));
        assert_eq!(app.blocks.focus.as_deref(), Some("s1/0/0/g"));
        app.on_key(key(KeyCode::Enter));
        assert!(app.blocks.is_expanded("s1/0/0/g"));
        app.on_key(key(KeyCode::Down));
        assert_eq!(
            app.blocks.focus.as_deref(),
            Some("s1/0/0/0"),
            "calls reachable once open"
        );
        app.on_key(key(KeyCode::Char('-')));
        assert!(app.blocks.expanded.is_empty());
        app.on_key(key(KeyCode::Char('+')));
        assert!(app.blocks.is_expanded("s1/0/0/g") && app.blocks.is_expanded("s1/0/2/0"));
    }

    #[test]
    fn thinking_row_shows_while_the_agent_runs_and_obeys_the_option() {
        let mut fx = fixture("thinking");
        let app = &mut fx.app;
        app.agents
            .agents
            .push(AgentInfo::new("s1", "t", "m", Status::Running));
        app.messages.push(ChatMessage::new(Role::User, "hola"));
        assert!(
            app.chat_layout(40)
                .lines
                .iter()
                .any(|l| l.to_string().contains("pensando"))
        );
        app.interact.chat_cfg.thinking_indicator = crate::config::ThinkingIndicator::Hidden;
        assert!(
            !app.chat_layout(40)
                .lines
                .iter()
                .any(|l| l.to_string().contains("pensando"))
        );
        app.interact.chat_cfg.thinking_indicator = crate::config::ThinkingIndicator::Animated;
        app.agents.agents[0].status = Status::Idle;
        assert!(
            !app.chat_layout(40)
                .lines
                .iter()
                .any(|l| l.to_string().contains("pensando"))
        );
    }

    #[test]
    fn reduced_motion_freezes_the_spinner() {
        let mut fx = fixture("thinking-still");
        let app = &mut fx.app;
        app.agents
            .agents
            .push(AgentInfo::new("s1", "t", "m", Status::Running));
        app.messages.push(ChatMessage::new(Role::User, "hola"));
        app.reduced_motion = true;
        let a = app.chat_layout(40).lines.last().unwrap().to_string();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let b = app.chat_layout(40).lines.last().unwrap().to_string();
        assert_eq!(a, b);
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    #[test]
    fn chat_multiline_paste_inserts_whole_text_and_never_sends() {
        let mut app = App::seeded();
        app.focus = Focus::Chat;
        let before = app.messages.len();
        app.on_paste("uno\r\ndos\rtres");
        assert_eq!(app.input.as_str(), "uno\ndos\ntres");
        assert_eq!(app.messages.len(), before, "nothing was sent");
        assert!(app.notice.is_none());
    }

    #[test]
    fn chat_paste_over_the_cap_is_cut_with_notice() {
        let mut app = App::seeded();
        app.focus = Focus::Chat;
        app.on_paste(&"a".repeat(crate::text_input::PASTE_MAX_CHARS + 1));
        assert_eq!(app.input.as_str().len(), crate::text_input::PASTE_MAX_CHARS);
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("recortado"))
        );
    }

    #[test]
    fn paste_outside_text_fields_is_ignored() {
        let mut app = App::seeded();
        app.focus = Focus::Agents;
        app.on_paste("texto\nsuelto");
        assert!(app.input.is_empty());
    }
}
