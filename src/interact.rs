//! Interaction with harness agent instances (feature 023): select any
//! instance of the role pool, watch its live session and talk to it.
//!
//! `Interact` owns the shared `RolePool`, the adapters' event channel keyed
//! by instance id and the per-instance session views. Selection itself lives
//! in the Enrage role panels (`EnrageState::selected_instance_id`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::StreamExt;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Clear, Paragraph};
use tokio::runtime::{Handle, Runtime};
use tokio::task::JoinHandle;

use crate::agent::adapter::{AgentAdapter, EventStream, TURN_BUSY};
use crate::agent::event::AgentEvent;
use crate::app::{ChatMessage, PAGE_LINES, PeerMsg, Role as ChatRole};
use crate::blocks::{self, Block, BlockState, ChatLayout, HitTarget, LayoutInput, ThumbSlot};
use crate::chat_filter;
use crate::config::{AppConfig, ChatConfig, LaunchOverride};
use crate::dialog::AgentKind;
use crate::enrage::EnrageState;
use crate::icons::Icon;
use crate::input_box;
use crate::live::{self, RealFactory};
use crate::orchestrator::{self, OrchState};
use crate::panels::agents::AgentInfo;
use crate::panels::detail::{self, AgentDetail};
use crate::panels::roles::label;
use crate::queue::{self, QueueItem, QueueMode, QueueSet, UserLine};
use crate::queue_panel::{self, EditEnd, Global, QueueHost, QueueUi};
use crate::roles::Role;
use crate::roles::pool::{AdapterFactory, RolePool};
use crate::session::store::SessionMeta;
use crate::stitch::StitchRef;
use crate::text_input::{TextInput, is_text_key};
use crate::theme::{self, Status};

const ROLES: [Role; 5] = [
    Role::Orquestador,
    Role::Refinador,
    Role::Programador,
    Role::Tester,
    Role::Desplegador,
];

/// Adapter whose `start` always fails; stands in when the real one cannot be built.
struct FailedAdapter(String);

#[async_trait]
impl AgentAdapter for FailedAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        Err(self.0.clone())
    }
    async fn send(&mut self, _message: String) -> Result<(), String> {
        Err(self.0.clone())
    }
    async fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// Pool factory on top of the live factory (real adapters by agent id).
struct LiveBridge(Arc<dyn live::AdapterFactory>);

impl AdapterFactory for LiveBridge {
    fn make(&self, agent_kind: &str, model: &str) -> Box<dyn AgentAdapter> {
        self.make_with(agent_kind, model, None)
    }

    fn make_with(
        &self,
        agent_kind: &str,
        model: &str,
        launch: Option<&LaunchOverride>,
    ) -> Box<dyn AgentAdapter> {
        let meta = SessionMeta {
            id: String::new(),
            title: String::new(),
            agent: agent_kind.to_string(),
            model: model.to_string(),
            cwd: String::new(),
            created_at: 0,
        };
        match self.0.build_with(&meta, launch) {
            Ok(adapter) => adapter,
            Err(err) => Box::new(FailedAdapter(err)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptField {
    Role,
    Kind,
    Model,
}

/// Tiny prompt of `n`: role, agent kind and model of the new instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnPrompt {
    role: usize,
    kind: usize,
    model: String,
    field: PromptField,
}

impl SpawnPrompt {
    fn new() -> Self {
        Self {
            role: 2,
            kind: 0,
            model: String::new(),
            field: PromptField::Role,
        }
    }

    pub fn role(&self) -> Role {
        ROLES[self.role]
    }

    fn step(&mut self, forward: bool) {
        let len = match self.field {
            PromptField::Role => ROLES.len(),
            PromptField::Kind => AgentKind::ALL.len(),
            PromptField::Model => return,
        };
        let slot = match self.field {
            PromptField::Role => &mut self.role,
            _ => &mut self.kind,
        };
        *slot = if forward {
            (*slot + 1) % len
        } else {
            (*slot + len - 1) % len
        };
    }

    fn move_field(&mut self, forward: bool) {
        use PromptField::{Kind, Model, Role};
        self.field = match (self.field, forward) {
            (Role, true) | (Model, false) => Kind,
            (Kind, true) | (Role, false) => Model,
            (Model, true) | (Kind, false) => Role,
        };
    }
}

/// One line of an instance's chat transcript. A tool call is a line with a
/// `block` (feature 051) and no text; its result is filled in by id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub user: bool,
    /// App-generated note (command results), neither user nor agent.
    pub system: bool,
    pub text: String,
    pub block: Option<Block>,
    /// Set on inter-agent messages (088): `text` keeps the wire prefix, the
    /// chat shows `PeerMsg::body`.
    pub peer: Option<PeerMsg>,
}

impl UserLine for ChatLine {
    fn user_text(&self) -> Option<&str> {
        (self.user && !self.system && self.block.is_none()).then_some(self.text.as_str())
    }

    fn set_user_text(&mut self, text: String) {
        self.text = text;
    }
}

/// What `Interact::handle_key` did with a key.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KeyOutcome {
    pub consumed: bool,
    pub notice: Option<String>,
    /// Modal the app must open (emptying a queue, feature 072).
    pub confirm: Option<crate::confirm::ConfirmModal>,
}

impl QueueHost for Interact {
    fn queue_items(&self, id: &str) -> Vec<QueueItem> {
        Interact::queue_items(self, id)
    }
    fn queue_edit(&mut self, id: &str, item: u64, text: &str) -> bool {
        Interact::queue_edit(self, id, item, text)
    }
    fn queue_remove(&mut self, id: &str, item: u64) -> bool {
        Interact::queue_remove(self, id, item)
    }
    fn queue_move(&mut self, id: &str, item: u64, delta: isize) -> bool {
        Interact::queue_move(self, id, item, delta)
    }
    fn queue_send_now(&mut self, id: &str, item: u64) -> Result<(), String> {
        Interact::queue_send_now(self, id, item)
    }
}

impl KeyOutcome {
    fn done() -> Self {
        Self {
            consumed: true,
            ..Self::default()
        }
    }

    fn notice(msg: impl Into<String>) -> Self {
        Self {
            consumed: true,
            notice: Some(msg.into()),
            ..Self::default()
        }
    }

    fn from(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::done(),
            Err(err) => Self::notice(err),
        }
    }
}

pub struct Interact {
    pub pool: RolePool,
    factory: Arc<dyn AdapterFactory>,
    runtime: Option<Runtime>,
    tx: Sender<(String, AgentEvent)>,
    rx: Receiver<(String, AgentEvent)>,
    forwards: HashMap<String, JoinHandle<()>>,
    stopped: HashSet<String>,
    /// Messages waiting for the running turn of an instance to end (features
    /// 060 and 071; the same `MessageQueue` as the normal chat).
    queues: QueueSet,
    /// Selection and edit state of the queue panel of each chat (feature 072).
    pub queue_uis: HashMap<String, QueueUi>,
    pub details: HashMap<String, AgentDetail>,
    pub chats: HashMap<String, Vec<ChatLine>>,
    pub input: TextInput,
    pub typing: bool,
    /// Instance the typed line goes to while `typing`.
    typing_for: Option<String>,
    pub prompt: Option<SpawnPrompt>,
    /// Link with the orchestrator instance (feature 041).
    pub orch: OrchState,
    /// Directory of `config.json`, read fresh when the orchestrator relaunches
    /// (feature 043). `None` = no config (tests): instances keep their values.
    config_dir: Option<std::path::PathBuf>,
    /// Rows the orchestrator panel is scrolled up from its tail (0 = follow the
    /// newest output). Set by the wheel; clamped to the rows that exist by the
    /// render (feature 048).
    pub orch_scroll: Cell<usize>,
    /// Collapse and focus state of the transcript blocks (feature 051).
    pub blocks: BlockState,
    /// Size of the orchestrator panel's chat area at the last render (feature 051).
    pub orch_view: Cell<(u16, u16)>,
    /// Rows each agent session transcript is scrolled up from its tail (the
    /// orchestrator uses `orch_scroll`), as in the normal chat (feature 068).
    session_scroll: RefCell<HashMap<String, usize>>,
    /// Look of every chat, from Ajustes > Chat (feature 067).
    pub chat_cfg: ChatConfig,
    /// Motion reduced (054): the thinking spinner stays still (feature 069).
    pub reduced_motion: bool,
    /// Stitch thumbnails of the Enrage chats painted this frame, drawn by the
    /// UI over their reserved rows (feature 067).
    pub thumb_draws: std::cell::RefCell<Vec<(Rect, StitchRef)>>,
}

impl Interact {
    pub fn new(factory: Arc<dyn AdapterFactory>) -> Self {
        let (tx, rx) = channel();
        Self {
            pool: RolePool::new(),
            factory,
            runtime: None,
            tx,
            rx,
            forwards: HashMap::new(),
            stopped: HashSet::new(),
            queues: QueueSet::default(),
            queue_uis: HashMap::new(),
            details: HashMap::new(),
            chats: HashMap::new(),
            input: TextInput::new(),
            typing: false,
            typing_for: None,
            prompt: None,
            orch: OrchState::default(),
            config_dir: None,
            orch_scroll: Cell::new(0),
            blocks: BlockState::default(),
            orch_view: Cell::new((0, 0)),
            session_scroll: RefCell::new(HashMap::new()),
            chat_cfg: ChatConfig::default(),
            reduced_motion: false,
            thumb_draws: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// Makes conversation `id` the orchestrator without launching an instance:
    /// its events arrive via the app (`bound_events`), what is sent to it goes
    /// out through `OrchState::take_outbox` (feature 046).
    pub fn bind_conversation(
        &mut self,
        id: &str,
        agent: &str,
        model: &str,
        root: &std::path::Path,
    ) {
        self.chats.remove(id);
        self.orch.root = Some(root.to_path_buf());
        self.orch.session_agent = Some((agent.to_string(), model.to_string()));
        self.orch.bind(id);
    }

    /// Releases the bound conversation: it returns to normal chat (046).
    pub fn release_conversation(&mut self) {
        if !self.bound_orchestrator() {
            return;
        }
        if let Some(id) = self.orch.bound().map(str::to_string) {
            self.chats.remove(&id);
        }
        self.orch.session_agent = None;
        self.orch.unbind();
    }

    /// Transcript of instance `id` as the chat model that is painted (051, 067).
    pub fn transcript(&self, id: &str) -> Vec<ChatMessage> {
        let hide_noise = self.orchestrator_id().as_deref() == Some(id);
        let chat = self.chats.get(id).map_or(&[][..], Vec::as_slice);
        chat_messages(chat, hide_noise)
    }

    /// Agent kind of instance `id` (`None` when unknown): the pool's kind, or the
    /// session agent of the orchestrator.
    pub fn agent_kind_of(&self, id: &str) -> Option<String> {
        if let Some(instance) = self.pool.get(id) {
            return Some(instance.agent_kind.clone());
        }
        match &self.orch.session_agent {
            Some((agent, _)) if self.orchestrator_id().as_deref() == Some(id) => {
                Some(agent.clone())
            }
            _ => None,
        }
    }

    /// Name shown in the header of the agent messages of instance `id`.
    fn agent_name(&self, id: &str) -> String {
        self.agent_kind_of(id)
            .unwrap_or_else(|| "agente".to_string())
    }

    /// Rows and hit-map of instance `id` at `width` columns: the same builder
    /// as the normal chat (feature 067).
    pub fn transcript_layout(&self, id: &str, width: usize, cwd: &std::path::Path) -> ChatLayout {
        blocks::layout(&LayoutInput {
            messages: &self.transcript(id),
            session: id,
            width,
            agent: &self.agent_name(id),
            state: &self.blocks,
            cwd,
            chat: self.chat_cfg,
            thinking: self.thinking_frame(id),
        })
    }

    /// Spinner frame while instance `id` works on a turn (feature 069).
    fn thinking_frame(&self, id: &str) -> Option<usize> {
        self.details
            .get(id)
            .is_some_and(|d| d.status == crate::theme::Status::Running)
            .then(|| crate::chat_polish::spinner_frame(self.reduced_motion))
    }

    /// Rows and hit-map of the orchestrator panel at `width`; empty without one.
    pub fn panel_layout(&self, width: usize, cwd: &std::path::Path) -> ChatLayout {
        match self.orchestrator_id() {
            Some(id) => self.transcript_layout(&id, width, cwd),
            None => blocks::layout(&LayoutInput {
                messages: &[],
                session: "",
                width,
                agent: "agente",
                state: &self.blocks,
                cwd,
                chat: self.chat_cfg,
                thinking: None,
            }),
        }
    }

    /// Paints a transcript layout in `area` and queues its Stitch thumbnails.
    /// Returns the offset from the bottom actually used (see `render_chat`).
    pub fn paint_layout(
        &self,
        frame: &mut Frame,
        area: Rect,
        layout: ChatLayout,
        from_bottom: usize,
    ) -> usize {
        let used = from_bottom.min(layout.lines.len().saturating_sub(area.height as usize));
        let top = chat_top(layout.lines.len(), area.height as usize, used);
        self.thumb_draws
            .borrow_mut()
            .extend(thumb_rects(&layout.thumbs, area, top));
        render_chat(frame, area, layout.lines, from_bottom)
    }

    /// Rows the transcript of `id` is scrolled up from its tail.
    pub fn transcript_offset(&self, id: &str) -> usize {
        if self.is_orchestrator_chat(id) {
            return self.orch_scroll.get();
        }
        self.session_scroll.borrow().get(id).copied().unwrap_or(0)
    }

    /// The orchestrator panel's transcript (also when there is no orchestrator
    /// yet: `id` empty), which keeps its own offset.
    fn is_orchestrator_chat(&self, id: &str) -> bool {
        match self.orchestrator_id() {
            Some(orch) => orch == id,
            None => id.is_empty(),
        }
    }

    /// Stores the (clamped) scroll of the transcript of `id`.
    pub fn set_transcript_offset(&self, id: &str, offset: usize) {
        if self.is_orchestrator_chat(id) {
            self.orch_scroll.set(offset);
        } else {
            self.session_scroll
                .borrow_mut()
                .insert(id.to_string(), offset);
        }
    }

    /// Scrolls the transcript of `id` towards older rows (`up`) or the newest;
    /// never below the tail. The render clamps the upper end.
    pub fn scroll_transcript(&self, id: &str, up: bool, lines: usize) {
        let offset = self.transcript_offset(id);
        self.set_transcript_offset(
            id,
            if up {
                offset.saturating_add(lines)
            } else {
                offset.saturating_sub(lines)
            },
        );
    }

    /// Text rows of the message box of chat `id` drawn in a column `width` wide:
    /// the typed text when typing to `id`, else the one row of the placeholder.
    pub fn input_rows(&self, id: &str, width: u16) -> usize {
        if self.typing && self.typing_target() == Some(id) {
            self.input.rows(input_box::text_width(width)).len()
        } else {
            1
        }
    }

    /// The typed text when it goes to `id` (None while idle: placeholder only).
    pub fn input_for(&self, id: &str) -> Option<&TextInput> {
        (self.typing && self.typing_target() == Some(id)).then_some(&self.input)
    }

    /// Instance that receives the line being typed.
    pub fn typing_target(&self) -> Option<&str> {
        self.typing_for.as_deref()
    }

    /// Id of the orchestrator: the launched instance, else the session bound
    /// as orchestrator without one (feature 046).
    pub fn orchestrator_id(&self) -> Option<String> {
        self.pool
            .by_role(Role::Orquestador)
            .first()
            .map(|i| i.id.clone())
            .or_else(|| self.orch.bound().map(str::to_string))
    }

    /// True when the orchestrator is a session bound without an instance (046).
    pub fn bound_orchestrator(&self) -> bool {
        self.pool.by_role(Role::Orquestador).is_empty() && self.orch.bound().is_some()
    }

    /// Transcript of the orchestrator: the instance chat, or the one of the
    /// bound session when it acts as orchestrator without an instance (046).
    #[cfg(test)]
    pub fn orchestrator_chat(&self) -> Option<&Vec<ChatLine>> {
        self.orchestrator_id()
            .as_deref()
            .and_then(|id| self.chats.get(id))
    }

    /// Adds an app note to the transcript of `id`.
    pub fn system_line(&mut self, id: &str, text: &str) {
        self.chats
            .entry(id.to_string())
            .or_default()
            .push(ChatLine {
                user: false,
                system: true,
                text: text.to_string(),
                peer: None,
                block: None,
            });
    }

    /// Real adapters reading `config.json` from `config_dir`.
    pub fn with_real_adapters_in(config_dir: std::path::PathBuf) -> Self {
        let mut it = Self::new(Arc::new(LiveBridge(Arc::new(RealFactory::new(
            config_dir.clone(),
        )))));
        it.config_dir = Some(config_dir);
        it
    }

    /// Pasted text for the open prompt or the typed line, following the key
    /// routing of `handle_key` (feature 070). Never sends. True when truncated.
    pub fn paste(&mut self, text: &str) -> bool {
        if let Some(prompt) = self.prompt.as_mut() {
            return prompt.field == PromptField::Model
                && crate::text_input::paste_line(&mut prompt.model, text);
        }
        self.typing && self.input.paste(text)
    }

    /// True while keys must reach `handle_key` untouched (typing or prompt open).
    pub fn captures_input(&self) -> bool {
        self.typing || self.prompt.is_some()
    }

    pub fn is_stopped(&self, id: &str) -> bool {
        self.stopped.contains(id)
    }

    fn handle(&mut self) -> Result<Handle, String> {
        if self.runtime.is_none() {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| format!("no se pudo crear el runtime: {e}"))?;
            self.runtime = Some(runtime);
        }
        self.runtime
            .as_ref()
            .map(|r| r.handle().clone())
            .ok_or_else(|| "runtime no disponible".to_string())
    }

    /// Creates an instance and launches its adapter. The orchestrator
    /// singleton rule comes back as an `Err`. A launch failure keeps the
    /// instance (stopped) so it can be resumed.
    pub fn spawn(&mut self, role: Role, kind: &str, model: &str) -> Result<String, String> {
        self.spawn_with(role, kind, model, None)
    }

    /// `spawn` with launch overrides (the orchestrator's config, feature 043).
    pub fn spawn_with(
        &mut self,
        role: Role,
        kind: &str,
        model: &str,
        launch: Option<LaunchOverride>,
    ) -> Result<String, String> {
        let id = self.pool.spawn(role, kind, model)?;
        if launch.is_some() {
            self.pool.set_launch(&id, kind, model, launch)?;
        }
        let info = AgentInfo::new(&id, &id, model, Status::Idle);
        self.details.insert(id.clone(), AgentDetail::new(&info));
        self.chats.entry(id.clone()).or_default();
        if let Err(err) = self.launch(&id) {
            self.stopped.insert(id.clone());
            return Err(format!("{id}: {err}"));
        }
        Ok(id)
    }

    fn launch(&mut self, id: &str) -> Result<(), String> {
        let handle = self.handle()?;
        let factory = self.factory.clone();
        let stream = handle.block_on(self.pool.launch(id, &*factory))?;
        let tx = self.tx.clone();
        let key = id.to_string();
        let task = handle.spawn(async move {
            let mut stream = stream;
            while let Some(event) = stream.next().await {
                if tx.send((key.clone(), event)).is_err() {
                    break;
                }
            }
        });
        if let Some(old) = self.forwards.insert(id.to_string(), task) {
            old.abort();
        }
        self.stopped.remove(id);
        self.set_status(id, Status::Running);
        Ok(())
    }

    fn set_status(&mut self, id: &str, status: Status) {
        if let Some(detail) = self.details.get_mut(id) {
            detail.status = status;
        }
    }

    /// Sends `text` to the adapter of `id` only. Typed by the user, so it shows in
    /// the chat; while the agent works it waits in the queue, marked "en cola".
    pub fn send(&mut self, id: &str, text: &str) -> Result<(), String> {
        self.submit(id, text, false, None)
    }

    /// `send` of an inter-agent message (088): the chat shows it as a peer line
    /// from `peer.from`, the adapter gets `text` with its routing prefix.
    pub fn send_peer(&mut self, id: &str, text: &str, peer: PeerMsg) -> Result<(), String> {
        self.submit(id, text, false, Some(peer))
    }

    /// Adds an inter-agent line to the transcript of `id` without sending it
    /// (patrol rounds and escalation notices, 086/085).
    pub(crate) fn peer_line(&mut self, id: &str, text: &str, peer: PeerMsg) {
        self.chats
            .entry(id.to_string())
            .or_default()
            .push(ChatLine {
                user: false,
                system: false,
                text: text.to_string(),
                block: None,
                peer: Some(peer),
            });
    }

    /// Sends `text` to `id` without adding it to the transcript. Always goes
    /// through the queue, whatever the queue mode: app feedback must not be lost.
    pub(crate) fn send_raw(&mut self, id: &str, text: &str) -> Result<(), String> {
        self.submit(id, text, true, None)
    }

    fn submit(
        &mut self,
        id: &str,
        text: &str,
        silent: bool,
        peer: Option<PeerMsg>,
    ) -> Result<(), String> {
        if self.pool.get(id).is_none() {
            if self.orch.bound() == Some(id) {
                self.orch.queue(text);
                if !silent {
                    self.push_user_line(id, text.to_string(), peer);
                }
                return Ok(());
            }
            return Err(format!("no existe la instancia {id}"));
        }
        if !self.pool.is_launched(id) {
            return Err(format!("{id} esta detenido: r para reanudar"));
        }
        if !silent && self.chat_cfg.queue_mode == QueueMode::Direct {
            let handle = self.handle()?;
            handle.block_on(self.pool.send(id, text.to_string()))?;
            self.push_user_line(id, text.to_string(), peer);
            return Ok(());
        }
        let item = self
            .queues
            .entry(id, self.chat_cfg.queue_cap())
            .push(text, silent)
            .map_err(|e| format!("{id}: {e}"))?;
        if !silent {
            self.push_user_line(id, queue::marked(text), peer);
        }
        match self.deliver_next(id) {
            Some((failed, err)) if failed == item => Err(err),
            Some((_, err)) => {
                self.note_failure(id, &err);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn push_user_line(&mut self, id: &str, text: String, peer: Option<PeerMsg>) {
        self.chats
            .entry(id.to_string())
            .or_default()
            .push(ChatLine {
                user: true,
                system: false,
                text,
                peer,
                block: None,
            });
    }

    /// Tells the user, in the chat of `id`, that a queued message was lost.
    fn note_failure(&mut self, id: &str, err: &str) {
        self.chats
            .entry(id.to_string())
            .or_default()
            .push(ChatLine {
                user: false,
                system: true,
                text: format!("no se pudo entregar un mensaje de la cola: {err}"),
                peer: None,
                block: None,
            });
    }

    /// Hands the next ready queued message of `id` to its adapter. One message
    /// per call: a delivered one starts a turn, the next waits for it to end.
    /// A busy adapter keeps the message queued; any other error drops only that
    /// message and is returned with its item id.
    fn deliver_next(&mut self, id: &str) -> Option<(u64, String)> {
        if !self.pool.is_launched(id) {
            return None;
        }
        let auto = self.chat_cfg.queue_send.is_auto();
        let item = self.queues.get_mut(id)?.begin_send(auto)?;
        let sent = match self.handle() {
            Ok(handle) => handle.block_on(self.pool.send(id, item.text.clone())),
            Err(err) => Err(err),
        };
        let queue = self.queues.get_mut(id)?;
        match sent {
            Ok(()) => {
                queue.confirm_inflight();
                if !item.silent {
                    let chat = self.chats.entry(id.to_string()).or_default();
                    queue::clear_mark(chat, &item.text);
                }
                None
            }
            Err(err) if err == TURN_BUSY => {
                queue.fail_inflight();
                None
            }
            Err(err) => {
                queue.drop_inflight();
                if !item.silent {
                    let chat = self.chats.entry(id.to_string()).or_default();
                    queue::remove_marked(chat, &item.text);
                }
                Some((item.id, err))
            }
        }
    }

    /// Messages of `id` still waiting for its turn to end.
    pub fn queued_len(&self, id: &str) -> usize {
        self.queues.get(id).map_or(0, |q| q.len())
    }

    /// Delivers the oldest queued message of each instance once its turn ended
    /// (the adapter stops answering busy). Other errors drop that message only.
    fn flush_queues(&mut self) {
        for id in self.queues.pending_ids() {
            if let Some((_, err)) = self.deliver_next(&id) {
                self.note_failure(&id, &err);
            }
        }
    }

    /// Queued messages of `id`, for the management UI (feature 072).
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
        let Some(queue) = self.queues.get_mut(id) else {
            return false;
        };
        if !queue.edit(item, text) {
            return false;
        }
        if !old.silent {
            let chat = self.chats.entry(id.to_string()).or_default();
            queue::rewrite_marked(chat, &old.text, text);
        }
        true
    }

    /// Removes a waiting message from the queue and the chat.
    pub fn queue_remove(&mut self, id: &str, item: u64) -> bool {
        let Some(removed) = self.queues.get_mut(id).and_then(|q| q.remove(item)) else {
            return false;
        };
        if !removed.silent {
            let chat = self.chats.entry(id.to_string()).or_default();
            queue::remove_marked(chat, &removed.text);
        }
        true
    }

    /// Moves a waiting message `delta` places (negative = earlier).
    pub fn queue_move(&mut self, id: &str, item: u64, delta: isize) -> bool {
        self.queues
            .get_mut(id)
            .is_some_and(|q| q.move_by(item, delta))
    }

    /// Drops every waiting message of `id`; returns how many.
    pub fn queue_clear(&mut self, id: &str) -> usize {
        let gone = self
            .queues
            .get_mut(id)
            .map(|q| q.clear())
            .unwrap_or_default();
        let chat = self.chats.entry(id.to_string()).or_default();
        for item in gone.iter().filter(|i| !i.silent) {
            queue::remove_marked(chat, &item.text);
        }
        gone.len()
    }

    /// Releases a waiting message now, even in manual mode and ahead of the
    /// others. It leaves as soon as the adapter accepts it.
    pub fn queue_send_now(&mut self, id: &str, item: u64) -> Result<(), String> {
        if !self.queues.get_mut(id).is_some_and(|q| q.send_now(item)) {
            return Err(format!("{id}: el mensaje ya no esta en la cola"));
        }
        match self.deliver_next(id) {
            Some((_, err)) => Err(err),
            None => Ok(()),
        }
    }

    /// True when `id` is an instance whose queue lives here (a session bound as
    /// orchestrator keeps its queue in the normal chat).
    pub fn queue_hosted(&self, id: &str) -> bool {
        self.pool.get(id).is_some()
    }

    /// Messages of `id` the queue panel lists.
    pub fn queue_view(&self, id: &str) -> Vec<QueueItem> {
        if self.queue_hosted(id) {
            queue_panel::visible(self.queue_items(id))
        } else {
            Vec::new()
        }
    }

    /// Rows the queue panel of `id` takes when `avail` rows are free.
    pub fn queue_rows(&self, id: Option<&str>, avail: u16) -> u16 {
        match id {
            Some(id) if self.queue_hosted(id) => {
                queue_panel::height(&self.chat_cfg, self.queue_view(id).len(), avail)
            }
            _ => 0,
        }
    }

    /// Runs `f` on the panel state of `id` and on `self` (the host).
    fn with_queue_ui<R>(&mut self, id: &str, f: impl FnOnce(&mut QueueUi, &mut Self) -> R) -> R {
        let mut ui = self.queue_uis.remove(id).unwrap_or_default();
        let out = f(&mut ui, self);
        self.queue_uis.insert(id.to_string(), ui);
        out
    }

    /// True while the queue panel of `id` has the keys.
    pub fn queue_focused(&self, id: &str) -> bool {
        self.queue_uis.get(id).is_some_and(|ui| ui.focused)
    }

    /// Turns a panel result into what the input and the app must do.
    fn queue_result(&mut self, id: &str, out: queue_panel::Outcome) -> KeyOutcome {
        use queue_panel::Outcome;
        match out {
            Outcome::Done => KeyOutcome::done(),
            Outcome::Notice(msg) => KeyOutcome::notice(msg),
            Outcome::Edit { text, .. } => {
                self.input.set(&text);
                KeyOutcome::done()
            }
            Outcome::ConfirmClear(count) => KeyOutcome {
                consumed: true,
                confirm: Some(crate::confirm::ConfirmModal::new(
                    crate::confirm::ConfirmAction::ClearQueue(id.to_string()),
                    "Vaciar cola",
                    &format!("Se borran {count} mensajes en espera. Seguro?"),
                )),
                ..KeyOutcome::default()
            },
        }
    }

    /// Queue keys while typing to `id`: the focused panel takes every key; Alt+Q
    /// and Alt+N and Esc work from the input. Default outcome = not a queue key.
    fn queue_key(&mut self, id: &str, key: KeyEvent) -> KeyOutcome {
        if !self.queue_hosted(id) {
            return KeyOutcome::default();
        }
        if self.queue_focused(id) {
            let out = self.with_queue_ui(id, |ui, host| ui.key(host, id, key));
            return self.queue_result(id, out);
        }
        match queue_panel::global_key(&key) {
            Some(Global::Focus) => {
                let out = self.with_queue_ui(id, |ui, host| ui.focus(host, id));
                return self.queue_result(id, out);
            }
            Some(Global::SendNext) => {
                let out = self.with_queue_ui(id, |ui, host| ui.send_next(host, id));
                return self.queue_result(id, out);
            }
            None => {}
        }
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            if self.with_queue_ui(id, |ui, _| ui.cancel_edit()) {
                self.input.clear();
                return KeyOutcome::done();
            }
            if self.input.is_empty()
                && let Some(text) = self.with_queue_ui(id, |ui, host| ui.pull_back(host, id))
            {
                self.input.set(&text);
                return KeyOutcome::done();
            }
        }
        KeyOutcome::default()
    }

    /// Selects row `index` of the panel of `id` (a click). A double click loads
    /// the message into the input. Starts typing to `id` so the keys follow.
    pub fn queue_click(&mut self, id: &str, index: usize) -> KeyOutcome {
        let items = self.queue_view(id);
        let double = self.with_queue_ui(id, |ui, _| {
            ui.click(&items, index, std::time::Instant::now())
        });
        self.start_typing(Some(id.to_string()));
        if !double {
            return KeyOutcome::done();
        }
        let out = self.with_queue_ui(id, |ui, host| ui.edit_selected(host, id));
        self.queue_result(id, out)
    }

    /// Empties the queue of `id` after the user confirmed.
    pub fn queue_clear_confirmed(&mut self, id: &str) -> usize {
        let gone = self.queue_clear(id);
        self.with_queue_ui(id, |ui, _| ui.focused = false);
        gone
    }

    /// Forgets the queue of `id` and the "en cola" lines it left in the chat.
    fn discard_queue(&mut self, id: &str) {
        let Some(queue) = self.queues.remove(id) else {
            return;
        };
        let chat = self.chats.entry(id.to_string()).or_default();
        for item in queue.items().iter().filter(|i| !i.silent) {
            queue::remove_marked(chat, &item.text);
        }
    }

    /// Interrupts `id`: stops its adapter and its event forwarding.
    pub fn interrupt(&mut self, id: &str) -> Result<(), String> {
        if self.pool.get(id).is_none() {
            return Err(format!("no existe la instancia {id}"));
        }
        self.discard_queue(id);
        self.orch.forget_role(id);
        let handle = self.handle()?;
        let result = handle.block_on(self.pool.stop_adapter(id));
        if let Some(task) = self.forwards.remove(id) {
            task.abort();
        }
        self.stopped.insert(id.to_string());
        self.set_status(id, Status::Idle);
        result.map_err(|e| format!("{id}: {e}"))
    }

    /// Starts `id` again after an interrupt (same instance, same transcript).
    pub fn resume(&mut self, id: &str) -> Result<(), String> {
        if self.pool.get(id).is_none() {
            return Err(format!("no existe la instancia {id}"));
        }
        if self.pool.is_launched(id) {
            return Err(format!("{id} ya esta activo"));
        }
        self.orch.forget_role(id);
        self.orch.reset_context(id, std::time::Instant::now());
        let is_orchestrator = self
            .pool
            .get(id)
            .is_some_and(|i| i.role == Role::Orquestador);
        if is_orchestrator {
            self.refresh_orchestrator_config(id)?;
        }
        self.launch(id).map_err(|e| format!("{id}: {e}"))?;
        if is_orchestrator {
            // A relaunched orchestrator has lost its context.
            self.orch.intro_pending = true;
        }
        Ok(())
    }

    /// Applies the current `config.json` to a stopped orchestrator before it
    /// is relaunched (agent, model and launch overrides). No-op without a config dir.
    fn refresh_orchestrator_config(&mut self, id: &str) -> Result<(), String> {
        let Some(dir) = self.config_dir.clone() else {
            return Ok(());
        };
        let cfg = AppConfig::load(&dir).0;
        let current = self
            .pool
            .get(id)
            .map(|i| i.agent_kind.clone())
            .unwrap_or_default();
        let (agent, model) = orchestrator::relaunch_choice(&cfg, &current);
        let launch = orchestrator::launch_for(
            cfg.enrage.orchestrator.as_ref().map(|o| o.launch()),
            self.orch.root.as_deref(),
        );
        self.pool.set_launch(id, &agent, &model, Some(launch))
    }

    /// Closes `id`: stops it and removes it from the pool.
    pub fn close(&mut self, id: &str) -> Result<(), String> {
        self.queues.remove(id);
        self.orch.forget_role(id);
        self.orch.clear_escalation(id);
        let handle = self.handle()?;
        let result = handle.block_on(self.pool.close(id));
        if let Some(task) = self.forwards.remove(id) {
            task.abort();
        }
        self.stopped.remove(id);
        self.details.remove(id);
        self.chats.remove(id);
        result.map(|_| ())
    }

    /// Drains pending adapter events, updates detail views and transcripts
    /// and returns them so the caller can feed the role panels.
    #[cfg(test)]
    pub fn pump(&mut self) -> Vec<(String, AgentEvent)> {
        self.pump_with(Vec::new())
    }

    fn pump_with(&mut self, extra: Vec<(String, AgentEvent)>) -> Vec<(String, AgentEvent)> {
        self.flush_queues();
        let mut batch: Vec<(String, AgentEvent)> = self.rx.try_iter().collect();
        batch.extend(extra);
        for (id, event) in &batch {
            if let Some(detail) = self.details.get_mut(id) {
                detail.apply(event);
            }
            let chat = self.chats.entry(id.clone()).or_default();
            match event {
                AgentEvent::Text(text) => match chat.last_mut() {
                    Some(last) if !last.user && !last.system && last.block.is_none() => {
                        last.text.push_str(text)
                    }
                    _ => chat.push(ChatLine {
                        user: false,
                        system: false,
                        text: text.clone(),
                        peer: None,
                        block: None,
                    }),
                },
                AgentEvent::ToolCall { id, name, args } => chat.push(ChatLine {
                    user: false,
                    system: false,
                    text: String::new(),
                    peer: None,
                    block: Some(Block::Tool {
                        id: id.clone(),
                        name: name.clone(),
                        args: args.clone(),
                        result: None,
                    }),
                }),
                AgentEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cost_usd,
                    ..
                } => {
                    let model = self
                        .details
                        .get(id)
                        .map(|d| d.model.clone())
                        .unwrap_or_default();
                    // Belongs to the agent turn being answered: lines after the
                    // last user line, reusing its usage line when it has one.
                    let from = chat
                        .iter()
                        .rposition(|l| l.user || l.system)
                        .map_or(0, |t| t + 1);
                    if from < chat.len() {
                        let merged = chat[from..].iter_mut().any(|l| {
                            l.block.as_mut().is_some_and(|b| {
                                blocks::merge_usage(
                                    b,
                                    &model,
                                    *input_tokens,
                                    *output_tokens,
                                    *cost_usd,
                                )
                            })
                        });
                        if !merged {
                            chat.push(ChatLine {
                                user: false,
                                system: false,
                                text: String::new(),
                                peer: None,
                                block: Some(blocks::usage_block(
                                    &model,
                                    *input_tokens,
                                    *output_tokens,
                                    *cost_usd,
                                )),
                            });
                        }
                    }
                }
                AgentEvent::ToolResult {
                    id,
                    output,
                    is_error,
                } => {
                    let call = chat
                        .iter_mut()
                        .rev()
                        .filter_map(|l| l.block.as_mut())
                        .find(|b| matches!(b, Block::Tool { id: call, .. } if call == id));
                    if let Some(Block::Tool { result, .. }) = call {
                        *result = Some((output.clone(), *is_error));
                    }
                }
                _ => {}
            }
        }
        batch
    }

    /// Pumps events and applies them to the Enrage role panels.
    #[cfg(test)]
    pub fn pump_into(&mut self, enrage: Option<&mut EnrageState>) {
        self.pump_into_with(enrage, Vec::new());
    }

    /// Like `pump_into`, plus events of a conversation bound as orchestrator (046).
    pub fn pump_into_with(
        &mut self,
        mut enrage: Option<&mut EnrageState>,
        extra: Vec<(String, AgentEvent)>,
    ) {
        let batch = self.pump_with(extra);
        if let Some(enrage) = enrage.as_deref_mut() {
            for (id, event) in &batch {
                enrage.apply_instance_event(id, event);
            }
        }
        orchestrator::drive(self, enrage, &batch, std::time::Instant::now());
    }

    /// Handles a key while Enrage is active. `consumed` is false when the
    /// key is not for the interaction layer.
    pub fn handle_key(&mut self, key: KeyEvent, enrage: &mut EnrageState) -> KeyOutcome {
        if self.prompt.is_some() {
            return self.prompt_key(key, enrage);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let selected = enrage.selected_instance_id();

        if ctrl && key.code == KeyCode::Char('x') {
            return match selected {
                Some(id) => KeyOutcome::from(self.interrupt(&id)),
                None => KeyOutcome::notice("sin instancia seleccionada"),
            };
        }
        if self.typing {
            return self.typing_key(key, selected, enrage);
        }
        if let (KeyCode::PageUp | KeyCode::PageDown, Some(id)) = (key.code, selected.as_deref()) {
            self.scroll_transcript(id, key.code == KeyCode::PageUp, usize::from(PAGE_LINES));
            return KeyOutcome::done();
        }
        if let (KeyCode::End, true, Some(id)) = (key.code, ctrl, selected.as_deref()) {
            // Ctrl+End: back to the tail and follow the new rows (feature 082).
            self.set_transcript_offset(id, 0);
            return KeyOutcome::done();
        }
        if ctrl {
            return match key.code {
                KeyCode::Left => {
                    enrage.cycle_instance(false);
                    KeyOutcome::done()
                }
                KeyCode::Right => {
                    enrage.cycle_instance(true);
                    KeyOutcome::done()
                }
                _ => KeyOutcome::default(),
            };
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return KeyOutcome::default();
        }
        match key.code {
            KeyCode::Char('[') => {
                enrage.cycle_instance(false);
                KeyOutcome::done()
            }
            KeyCode::Char(']') => {
                enrage.cycle_instance(true);
                KeyOutcome::done()
            }
            KeyCode::Char('n') => {
                self.prompt = Some(SpawnPrompt::new());
                KeyOutcome::done()
            }
            KeyCode::Char('x') => match selected {
                Some(id) => {
                    let result = self.close(&id);
                    enrage.sync_pool(&self.pool);
                    KeyOutcome::from(result)
                }
                None => KeyOutcome::notice("sin instancia seleccionada"),
            },
            KeyCode::Char('o') => self.type_to_orchestrator(enrage),
            KeyCode::Char('r') => match selected.or_else(|| self.stopped_orchestrator()) {
                Some(id) => KeyOutcome::from(self.resume(&id)),
                None => KeyOutcome::default(),
            },
            KeyCode::Char('a') => self.assign(enrage, selected),
            KeyCode::Enter if selected.is_some() => {
                self.typing = true;
                self.typing_for = selected;
                KeyOutcome::done()
            }
            KeyCode::Esc => match selected {
                Some(id) if self.orchestrator_id().as_deref() == Some(id.as_str()) => {
                    // Esc on the orchestrator chat gives the focus back to the pipeline.
                    enrage.focus = 0;
                    KeyOutcome::done()
                }
                Some(id) if self.pool.is_launched(&id) => KeyOutcome::from(self.interrupt(&id)),
                _ => KeyOutcome::default(),
            },
            _ => KeyOutcome::default(),
        }
    }

    /// Starts typing to `id` (None: no target, the keys go nowhere useful).
    pub fn start_typing(&mut self, id: Option<String>) {
        self.typing = true;
        self.typing_for = id;
    }

    /// Leaves typing mode; the line typed so far stays in the input.
    pub fn stop_typing(&mut self) {
        self.typing = false;
        self.typing_for = None;
    }

    /// Types to the orchestrator, as `o` does: a bound conversation takes the
    /// keys straight away, else its role panel gets the focus. Notice when there
    /// is no orchestrator.
    pub fn type_to_orchestrator(&mut self, enrage: &mut EnrageState) -> KeyOutcome {
        if self.bound_orchestrator() {
            // The conversation has no role panel: type straight to it.
            self.start_typing(self.orchestrator_id());
            return KeyOutcome::done();
        }
        match self.orchestrator_id() {
            Some(id) if enrage.focus_role(Role::Orquestador) => {
                self.start_typing(Some(id));
                KeyOutcome::done()
            }
            _ => KeyOutcome::notice("no hay orquestador"),
        }
    }

    fn assign(&mut self, enrage: &EnrageState, selected: Option<String>) -> KeyOutcome {
        let Some(id) = selected else {
            return KeyOutcome::notice("selecciona una instancia para asignar");
        };
        let Some(feature) = enrage.selected_card_id() else {
            return KeyOutcome::notice("sin tarjeta seleccionada en el pipeline");
        };
        KeyOutcome::from(self.pool.assign_feature(&id, &feature))
    }

    /// The orchestrator when it exists but is not running.
    fn stopped_orchestrator(&self) -> Option<String> {
        self.orchestrator_id()
            .filter(|id| !self.bound_orchestrator() && !self.pool.is_launched(id))
    }

    fn typing_key(
        &mut self,
        key: KeyEvent,
        selected: Option<String>,
        enrage: &mut EnrageState,
    ) -> KeyOutcome {
        let selected = self.typing_for.clone().or(selected);
        if let Some(id) = selected.as_deref() {
            let out = self.queue_key(id, key);
            if out.consumed {
                return out;
            }
        }
        let word = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if key.code == KeyCode::End && key.modifiers.contains(KeyModifiers::CONTROL) {
            // Ctrl+End: back to the tail and follow the new rows (feature 082).
            if let Some(id) = selected.as_deref() {
                self.set_transcript_offset(id, 0);
            }
            return KeyOutcome::done();
        }
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                self.typing_for = None;
                if selected.is_some() && selected == self.orchestrator_id() {
                    enrage.focus = 0;
                }
            }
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
            KeyCode::PageUp | KeyCode::PageDown => {
                if let Some(id) = selected.as_deref() {
                    self.scroll_transcript(
                        id,
                        key.code == KeyCode::PageUp,
                        usize::from(PAGE_LINES),
                    );
                }
            }
            KeyCode::Char(c) if !word || is_text_key(&key).is_some() => self.input.insert(c),
            // Same keys as the normal chat: Shift or Alt with Enter adds a line.
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                self.input.insert('\n')
            }
            KeyCode::Enter if !self.input.as_str().trim().is_empty() => {
                let Some(id) = selected else {
                    self.typing = false;
                    return KeyOutcome::notice("sin instancia seleccionada");
                };
                let edited = self.input.as_str().to_string();
                let end = self.with_queue_ui(&id, |ui, host| ui.finish_edit(host, &id, &edited));
                if end == EditEnd::Saved {
                    self.input.clear();
                    return KeyOutcome::done();
                }
                let text = self.input.take();
                let sent = self.send(&id, text.trim_end());
                if sent.is_ok() {
                    // The user answered: an escalation to this agent is done (085).
                    self.orch.clear_escalation(&id);
                }
                return KeyOutcome::from(sent);
            }
            _ => {}
        }
        KeyOutcome::done()
    }

    fn prompt_key(&mut self, key: KeyEvent, enrage: &mut EnrageState) -> KeyOutcome {
        let Some(prompt) = self.prompt.as_mut() else {
            return KeyOutcome::default();
        };
        match key.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Tab | KeyCode::Down => prompt.move_field(true),
            KeyCode::BackTab | KeyCode::Up => prompt.move_field(false),
            KeyCode::Left => prompt.step(false),
            KeyCode::Right => prompt.step(true),
            KeyCode::Backspace if prompt.field == PromptField::Model => {
                prompt.model.pop();
            }
            KeyCode::Char(c)
                if prompt.field == PromptField::Model && is_text_key(&key).is_some() =>
            {
                prompt.model.push(c)
            }
            KeyCode::Enter => {
                let done = prompt.clone();
                self.prompt = None;
                let kind = AgentKind::ALL[done.kind].id();
                let result = self.spawn(done.role(), kind, done.model.trim());
                enrage.sync_pool(&self.pool);
                return match result {
                    Ok(id) => {
                        enrage.open_instance(&id);
                        KeyOutcome::done()
                    }
                    Err(err) => KeyOutcome::notice(err),
                };
            }
            _ => {}
        }
        KeyOutcome::done()
    }
}

/// Key hints while an instance is selected or the prompt is open.
pub fn key_hints(interact: &Interact, selected: bool) -> String {
    if interact.prompt.is_some() {
        " Tab campo   Izq/Der cambiar   Enter crear   Esc cancelar".to_string()
    } else if interact.typing {
        format!(
            " {}   Esc dejar de escribir   Ctrl+X cerrar",
            input_box::KEY_HINTS
        )
    } else if selected {
        " Enter escribir   o orquestador   [ ] ciclar   n nueva   Esc/Ctrl+X cerrar   r reanudar   x eliminar   a asignar"
            .to_string()
    } else {
        " Tab foco   o orquestador   n nueva instancia   Esc o E salir".to_string()
    }
}

/// Splits the Enrage main area: the left column (pipeline and orchestrator
/// chat, see `enrage::areas`) and the right column for the viewer.
pub fn split_main(main: Rect) -> (Rect, Rect) {
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(main);
    (left, right)
}

/// Detail, transcript and message box of a session view of `id` drawn in
/// `area`. Shared by `render_session` and the mouse hit test. The message box
/// grows with the text typed to `id`, as in the normal chat (feature 068).
pub(crate) fn session_areas(area: Rect, it: &Interact, id: &str) -> [Rect; 3] {
    let [top, chat, _, input] = session_parts(area, it, id);
    [top, chat, input]
}

/// Transcript rows the session view never gives up (the former fixed size).
const MIN_CHAT_ROWS: u16 = 8;
/// Share of the session view the agent detail gets (feature 075).
const DETAIL_PERCENT: u16 = 30;
const MIN_DETAIL_ROWS: u16 = 6;
const MAX_DETAIL_ROWS: u16 = 14;

/// Detail rows wanted for a session view `height` rows tall (before the room check).
fn detail_rows(height: u16) -> u16 {
    let share = height.saturating_mul(DETAIL_PERCENT) / 100;
    share.clamp(MIN_DETAIL_ROWS, MAX_DETAIL_ROWS)
}

/// Detail, transcript, queue panel (zero rows when hidden) and message box.
/// The transcript takes the space left over; the detail is capped at
/// `detail_rows` and at what input and queue leave above `MIN_CHAT_ROWS`.
fn session_parts(area: Rect, it: &Interact, id: &str) -> [Rect; 4] {
    let rows = it.input_rows(id, area.width);
    let input = input_box::height(&it.chat_cfg, rows);
    let avail = area.height.saturating_sub(MIN_CHAT_ROWS + input);
    let queue = it.queue_rows(Some(id), avail);
    let room = area.height.saturating_sub(MIN_CHAT_ROWS + input + queue);
    let detail = detail_rows(area.height).min(room);
    // A sliver below the minimum is hidden, not drawn.
    let detail = if detail < MIN_DETAIL_ROWS { 0 } else { detail };
    Layout::vertical([
        Constraint::Max(detail),
        Constraint::Fill(1),
        Constraint::Length(queue),
        Constraint::Length(input),
    ])
    .areas(area)
}

/// Message box (border included) of the session view of `id` drawn in `area`.
pub(crate) fn session_input_box(area: Rect, it: &Interact, id: &str) -> Rect {
    let [_, _, input_area] = session_areas(area, it, id);
    input_area
}

/// Text box inside the message box of the session view of `id` in `area`.
pub(crate) fn session_input_text(area: Rect, it: &Interact, id: &str) -> Rect {
    input_box::text_area(&it.chat_cfg, session_input_box(area, it, id))
}

/// Queue panel of the session view of `id` drawn in `area` (empty when hidden).
pub(crate) fn session_queue(area: Rect, it: &Interact, id: &str) -> Rect {
    session_parts(area, it, id)[2]
}

/// Queue panel of chat `id` in `area` (nothing when `area` is empty).
pub(crate) fn render_queue(frame: &mut Frame, area: Rect, it: &Interact, id: &str) {
    if area.height == 0 {
        return;
    }
    let ui = QueueUi::default();
    queue_panel::render(
        frame,
        area,
        &it.queue_view(id),
        it.queue_uis.get(id).unwrap_or(&ui),
        it.chat_cfg.queue_send,
    );
}

/// Session view of instance `id`: agent detail on top, transcript and input below.
/// `cwd` is where the block buttons act (feature 051). `usage` gives the usage bar
/// of the session's agent kind (feature 080).
pub fn render_session(
    frame: &mut Frame,
    area: Rect,
    interact: &Interact,
    id: &str,
    cwd: &std::path::Path,
    usage: crate::usage::UsageLookup,
) {
    let [top, chat_area, queue_area, input_area] = session_parts(area, interact, id);
    render_queue(frame, queue_area, interact, id);
    if let Some(view) = interact.details.get(id) {
        let snap = interact.agent_kind_of(id).and_then(|kind| usage(&kind));
        detail::render(frame, top, view, snap.as_ref());
    }

    let title = if interact.is_stopped(id) {
        format!("Sesion {id} (detenido)")
    } else {
        format!("Sesion {id}")
    };
    let block = theme::panel_block(theme::panel_title(Icon::Chat, &title, None, false), false);
    let inner = block.inner(chat_area);
    frame.render_widget(block, chat_area);
    let layout = interact.transcript_layout(id, inner.width as usize, cwd);
    let used = interact.paint_layout(frame, inner, layout, interact.transcript_offset(id));
    interact.set_transcript_offset(id, used);
    render_jump_button(frame, inner, used);

    input_box::render(
        frame,
        input_area,
        &interact.chat_cfg,
        interact.input_for(id),
        "Enter para escribir",
        interact.input_for(id).is_some(),
    );
}

/// Chat area inside the session view of `id` drawn in `area` (same rect `render_session` paints).
pub(crate) fn session_chat_area(area: Rect, it: &Interact, id: &str) -> Rect {
    let [_, chat_area, _] = session_areas(area, it, id);
    theme::panel_block(Line::default(), false).inner(chat_area)
}

/// Chat model of `chat`: one message per speaker turn, so the Enrage chats go
/// through the same builder as the normal one (feature 067). With `hide_noise`
/// (the orchestrator only) agent text goes through `chat_filter::clean`; the
/// blocks keep the original text for the parser, which never sees this view
/// (feature 045, 051). Consecutive agent text and tool calls share one message.
pub fn chat_messages(chat: &[ChatLine], hide_noise: bool) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::new();
    for l in chat {
        let mut peer = None;
        let (role, block) = if let Some(block) = &l.block {
            (ChatRole::Agent, block.clone())
        } else if l.system {
            (ChatRole::System, Block::Text(l.text.clone()))
        } else if let Some(origin) = &l.peer {
            // Inter-agent message (088): the routing prefix is not shown.
            peer = Some(origin.clone());
            let body = origin.body(&l.text);
            (ChatRole::Peer, Block::Text(body.to_string()))
        } else if l.user {
            (ChatRole::User, Block::Text(l.text.clone()))
        } else {
            let text = if hide_noise {
                chat_filter::clean(&l.text)
            } else {
                l.text.clone()
            };
            if text.trim().is_empty() {
                continue;
            }
            (ChatRole::Agent, Block::Text(text))
        };
        match out.last_mut() {
            Some(last) if last.role == ChatRole::Agent && role == ChatRole::Agent => {
                last.blocks.push(block)
            }
            _ => out.push(ChatMessage {
                role,
                blocks: vec![block],
                peer,
            }),
        }
    }
    out
}

/// First visible row of a layout of `total` rows shown in `height` rows, with
/// `from_bottom` rows skipped from the tail (clamped as `render_chat` does).
pub(crate) fn chat_top(total: usize, height: usize, from_bottom: usize) -> usize {
    let max = total.saturating_sub(height);
    max - from_bottom.min(max)
}

/// Label of the "ir abajo" button (feature 082).
const JUMP_LABEL: &str = " ↓ ir abajo ";

/// Button that returns a chat to its tail (feature 082): a row at the bottom-right
/// of `area`. None while following (`from_bottom` 0, the clamped offset) or when
/// `area` cannot fit the label.
pub(crate) fn jump_button_rect(area: Rect, from_bottom: usize) -> Option<Rect> {
    let width = JUMP_LABEL.chars().count() as u16;
    if from_bottom == 0 || area.height == 0 || area.width < width {
        return None;
    }
    Some(Rect::new(area.right() - width, area.bottom() - 1, width, 1))
}

/// True when a click at (`col`, `row`) lands on the button of `area`.
pub(crate) fn jump_button_hit(area: Rect, from_bottom: usize, col: u16, row: u16) -> bool {
    jump_button_rect(area, from_bottom).is_some_and(|rect| rect.contains(Position::new(col, row)))
}

/// Draws the "ir abajo" button over the last row of `area` when it is shown.
/// `from_bottom` must be the clamped offset the chat was painted with.
pub(crate) fn render_jump_button(frame: &mut Frame, area: Rect, from_bottom: usize) {
    let Some(rect) = jump_button_rect(area, from_bottom) else {
        return;
    };
    let line = Line::styled(JUMP_LABEL, theme::jump_button_style());
    frame.render_widget(Paragraph::new(line), rect);
}

/// Block under a click at (`col`, `row`) of a transcript painted in `area`.
pub(crate) fn hit_target(
    layout: &ChatLayout,
    area: Rect,
    from_bottom: usize,
    col: u16,
    row: u16,
) -> Option<HitTarget> {
    if !area.contains(Position::new(col, row)) {
        return None;
    }
    let top = chat_top(layout.lines.len(), area.height as usize, from_bottom);
    let line = top + usize::from(row - area.y);
    layout.hit_at(col - area.x, line).cloned()
}

/// Paints the pre-wrapped `lines` of a layout. `from_bottom` rows are skipped
/// from the tail (0 = the newest row is the last one shown). The rows shown are
/// the rows counted (`lines.len()`), the same math as the normal chat (067).
/// Returns the offset actually used, clamped to the rows that exist.
pub fn render_chat(
    frame: &mut Frame,
    area: Rect,
    lines: Vec<Line<'static>>,
    from_bottom: usize,
) -> usize {
    let max = lines.len().saturating_sub(area.height as usize);
    let from_bottom = from_bottom.min(max);
    let top = u16::try_from(max - from_bottom).unwrap_or(u16::MAX);
    frame.render_widget(Paragraph::new(lines).scroll((top, 0)), area);
    from_bottom
}

/// Screen boxes of the Stitch thumbnails that fit entirely in `area` when the
/// first visible row is `top`.
pub(crate) fn thumb_rects(thumbs: &[ThumbSlot], area: Rect, top: usize) -> Vec<(Rect, StitchRef)> {
    thumbs
        .iter()
        .filter(|slot| {
            slot.row >= top && slot.row + blocks::THUMB_ROWS <= top + area.height as usize
        })
        .map(|slot| {
            let rect = Rect::new(
                area.x + 2,
                area.y + (slot.row - top) as u16,
                area.width.saturating_sub(2).min(40),
                blocks::THUMB_ROWS as u16,
            );
            (rect, slot.reference.clone())
        })
        .collect()
}

/// Overlay of the spawn prompt.
pub fn render_prompt(frame: &mut Frame, area: Rect, prompt: &SpawnPrompt) {
    let width = 44.min(area.width);
    let height = 5.min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let block = theme::panel_block(
        theme::panel_title(Icon::Logo, "Nueva instancia", None, true),
        true,
    );
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let mark = |field: PromptField| {
        if prompt.field == field {
            theme::selected_row_style()
        } else {
            Style::new().fg(theme::TEXT)
        }
    };
    let lines = vec![
        Line::styled(
            format!("Rol:    < {} >", label(prompt.role())),
            mark(PromptField::Role),
        ),
        Line::styled(
            format!("Agente: < {} >", AgentKind::ALL[prompt.kind].label()),
            mark(PromptField::Kind),
        ),
        Line::styled(
            format!("Modelo: {}", prompt.model),
            mark(PromptField::Model),
        ),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enrage::test_support::{FakeHarness, HISTORY};
    use std::fs;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    type Log = Arc<Mutex<Vec<String>>>;

    struct RecAdapter {
        label: String,
        log: Log,
    }

    #[async_trait]
    impl AgentAdapter for RecAdapter {
        async fn start(&mut self) -> Result<EventStream, String> {
            self.log
                .lock()
                .unwrap()
                .push(format!("{}:start", self.label));
            let events = vec![AgentEvent::Text(format!("hi from {}", self.label))];
            Ok(Box::pin(futures::stream::iter(events)))
        }
        async fn send(&mut self, message: String) -> Result<(), String> {
            self.log
                .lock()
                .unwrap()
                .push(format!("{}:send:{message}", self.label));
            Ok(())
        }
        async fn stop(&mut self) -> Result<(), String> {
            self.log
                .lock()
                .unwrap()
                .push(format!("{}:stop", self.label));
            Ok(())
        }
    }

    struct RecFactory(Log);

    impl AdapterFactory for RecFactory {
        fn make(&self, _kind: &str, model: &str) -> Box<dyn AgentAdapter> {
            Box::new(RecAdapter {
                label: model.to_string(),
                log: self.0.clone(),
            })
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn type_text(it: &mut Interact, enrage: &mut EnrageState, text: &str) {
        for c in text.chars() {
            it.handle_key(key(KeyCode::Char(c)), enrage);
        }
    }

    /// programador m1/m2 and tester m3, focus on the programador panel.
    fn setup(tag: &str) -> (FakeHarness, Interact, EnrageState, Log) {
        let fx = FakeHarness::new(tag, HISTORY);
        let log: Log = Arc::default();
        let mut it = Interact::new(Arc::new(RecFactory(log.clone())));
        it.spawn(Role::Programador, "claude-code", "m1").unwrap();
        it.spawn(Role::Programador, "claude-code", "m2").unwrap();
        it.spawn(Role::Tester, "claude-code", "m3").unwrap();
        let mut enrage = EnrageState::build(fx.path(), &RolePool::new()).unwrap();
        enrage.sync_pool(&it.pool);
        enrage.focus = 1;
        (fx, it, enrage, log)
    }

    fn entries(log: &Log) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    fn selected(enrage: &EnrageState) -> String {
        enrage.selected_instance_id().unwrap_or_default()
    }

    struct BusyAdapter {
        busy: Arc<std::sync::atomic::AtomicBool>,
        log: Log,
    }

    #[async_trait]
    impl AgentAdapter for BusyAdapter {
        async fn start(&mut self) -> Result<EventStream, String> {
            Ok(Box::pin(futures::stream::iter(Vec::new())))
        }
        async fn send(&mut self, message: String) -> Result<(), String> {
            if self.busy.load(std::sync::atomic::Ordering::SeqCst) {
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

    struct BusyFactory(Arc<std::sync::atomic::AtomicBool>, Log);

    impl AdapterFactory for BusyFactory {
        fn make(&self, _kind: &str, _model: &str) -> Box<dyn AgentAdapter> {
            Box::new(BusyAdapter {
                busy: self.0.clone(),
                log: self.1.clone(),
            })
        }
    }

    fn busy_setup() -> (Interact, Arc<std::sync::atomic::AtomicBool>, Log) {
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let log: Log = Arc::default();
        let mut it = Interact::new(Arc::new(BusyFactory(busy.clone(), log.clone())));
        it.spawn(Role::Programador, "claude-code", "m1").unwrap();
        (it, busy, log)
    }

    #[test]
    fn busy_instance_queues_instead_of_erring() {
        let (mut it, _busy, log) = busy_setup();
        assert!(it.send("programador-1", "uno").is_ok());
        assert!(it.send("programador-1", "dos").is_ok());
        assert_eq!(it.queued_len("programador-1"), 2);
        assert!(entries(&log).is_empty());
    }

    #[test]
    fn queued_messages_arrive_in_order_after_turn_end() {
        let (mut it, busy, log) = busy_setup();
        it.send("programador-1", "uno").unwrap();
        it.send("programador-1", "dos").unwrap();
        it.pump();
        assert!(entries(&log).is_empty(), "turn still running");
        busy.store(false, std::sync::atomic::Ordering::SeqCst);
        it.pump();
        assert_eq!(entries(&log), ["uno"]);
        // Order is kept even for a message sent while the queue is not empty.
        it.send("programador-1", "tres").unwrap();
        assert_eq!(entries(&log), ["uno", "dos"], "one per call, oldest first");
        it.pump();
        assert_eq!(entries(&log), ["uno", "dos", "tres"]);
        assert_eq!(it.queued_len("programador-1"), 0);
    }

    #[test]
    fn queue_is_bounded() {
        let (mut it, _busy, _log) = busy_setup();
        for n in 0..it.chat_cfg.queue_cap() {
            it.send("programador-1", &format!("m{n}")).unwrap();
        }
        assert!(it.send("programador-1", "extra").is_err());
    }

    #[test]
    fn queued_message_shows_en_cola_until_delivered() {
        let (mut it, busy, _log) = busy_setup();
        it.send("programador-1", "uno").unwrap();
        let chat = &it.chats["programador-1"];
        assert_eq!(chat.len(), 1);
        assert!(chat[0].user);
        assert_eq!(chat[0].text, queue::marked("uno"));
        busy.store(false, std::sync::atomic::Ordering::SeqCst);
        it.pump();
        assert_eq!(it.chats["programador-1"][0].text, "uno", "mark removed");
        assert_eq!(it.queue_items("programador-1").len(), 0);
    }

    #[test]
    fn idle_agent_gets_the_message_at_once_without_mark() {
        let (mut it, busy, log) = busy_setup();
        busy.store(false, std::sync::atomic::Ordering::SeqCst);
        it.send("programador-1", "hola").unwrap();
        assert_eq!(entries(&log), ["hola"]);
        assert_eq!(it.chats["programador-1"][0].text, "hola");
        assert_eq!(it.queued_len("programador-1"), 0);
    }

    #[test]
    fn direct_mode_skips_the_queue_and_reports_busy() {
        let (mut it, _busy, _log) = busy_setup();
        it.chat_cfg.queue_mode = QueueMode::Direct;
        assert!(it.send("programador-1", "uno").is_err());
        assert_eq!(it.queued_len("programador-1"), 0);
        assert!(it.chats.get("programador-1").is_none_or(|c| c.is_empty()));
    }

    #[test]
    fn queue_cap_follows_the_config() {
        let (mut it, _busy, _log) = busy_setup();
        it.chat_cfg.queue_max = 5;
        for n in 0..5 {
            it.send("programador-1", &format!("m{n}")).unwrap();
        }
        assert!(it.send("programador-1", "extra").is_err());
        assert_eq!(it.chats["programador-1"].len(), 5, "refused one not shown");
        it.chat_cfg.queue_max = 20;
        assert!(it.send("programador-1", "extra").is_ok());
    }

    #[test]
    fn manual_send_waits_for_send_now() {
        let (mut it, busy, log) = busy_setup();
        it.chat_cfg.queue_send = queue::QueueSend::Manual;
        busy.store(false, std::sync::atomic::Ordering::SeqCst);
        it.send("programador-1", "uno").unwrap();
        it.send("programador-1", "dos").unwrap();
        it.pump();
        assert!(entries(&log).is_empty(), "manual mode holds everything");
        let second = it.queue_items("programador-1")[1].id;
        it.queue_send_now("programador-1", second).unwrap();
        assert_eq!(entries(&log), ["dos"]);
        assert_eq!(it.queued_len("programador-1"), 1);
    }

    #[test]
    fn delivery_failure_keeps_the_rest_and_warns() {
        let (mut it, busy, log) = busy_setup();
        it.send("programador-1", "mala").unwrap();
        it.send("programador-1", "buena").unwrap();
        busy.store(false, std::sync::atomic::Ordering::SeqCst);
        it.pump();
        assert!(entries(&log).is_empty());
        assert_eq!(
            it.queued_len("programador-1"),
            1,
            "only the bad one is lost"
        );
        let chat = &it.chats["programador-1"];
        assert!(chat.iter().any(|l| l.system && l.text.contains("boom")));
        assert!(chat.iter().all(|l| !l.text.starts_with("mala")));
        it.pump();
        assert_eq!(entries(&log), ["buena"]);
    }

    #[test]
    fn queue_api_edits_moves_removes_and_clears() {
        let (mut it, _busy, _log) = busy_setup();
        for t in ["a", "b", "c"] {
            it.send("programador-1", t).unwrap();
        }
        let ids: Vec<u64> = it
            .queue_items("programador-1")
            .iter()
            .map(|i| i.id)
            .collect();
        assert!(it.queue_edit("programador-1", ids[0], "A"));
        assert!(it.queue_move("programador-1", ids[2], -2));
        let texts: Vec<String> = it
            .queue_items("programador-1")
            .iter()
            .map(|i| i.text.clone())
            .collect();
        assert_eq!(texts, ["c", "A", "b"]);
        assert_eq!(it.chats["programador-1"][0].text, queue::marked("A"));
        assert!(it.queue_remove("programador-1", ids[1]));
        assert_eq!(it.chats["programador-1"].len(), 2);
        assert_eq!(it.queue_clear("programador-1"), 2);
        assert!(it.chats["programador-1"].is_empty());
    }

    // ---- Queue panel (feature 072) ----

    const PROG: &str = "programador-1";

    fn alt_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    fn queue_texts(it: &Interact) -> Vec<String> {
        it.queue_items(PROG)
            .iter()
            .map(|i| i.text.clone())
            .collect()
    }

    /// Busy instance with `texts` waiting, typing to it, and the harness state.
    fn queued(
        tag: &str,
        texts: &[&str],
    ) -> (
        FakeHarness,
        Interact,
        EnrageState,
        Arc<std::sync::atomic::AtomicBool>,
        Log,
    ) {
        let fx = FakeHarness::new(tag, HISTORY);
        let (mut it, busy, log) = busy_setup();
        for t in texts {
            it.send(PROG, t).unwrap();
        }
        let mut enrage = EnrageState::build(fx.path(), &RolePool::new()).unwrap();
        enrage.sync_pool(&it.pool);
        enrage.focus = 1;
        it.start_typing(Some(PROG.to_string()));
        (fx, it, enrage, busy, log)
    }

    #[test]
    fn panel_keys_focus_move_delete_and_reorder() {
        let (_fx, mut it, mut en, _busy, _log) = queued("q072-keys", &["a", "b", "c"]);
        it.handle_key(alt_key(KeyCode::Char('q')), &mut en);
        assert!(it.queue_focused(PROG));
        it.handle_key(key(KeyCode::Down), &mut en);
        it.handle_key(alt_key(KeyCode::Up), &mut en);
        assert_eq!(queue_texts(&it), ["b", "a", "c"]);
        it.handle_key(key(KeyCode::Char('d')), &mut en);
        assert_eq!(queue_texts(&it), ["a", "c"]);
        assert_eq!(it.chats[PROG].len(), 2, "chat marks follow");
        assert!(it.input.is_empty(), "keys went to the panel, not the input");
        it.handle_key(key(KeyCode::Esc), &mut en);
        assert!(!it.queue_focused(PROG));
        assert!(it.typing, "Esc from the panel keeps typing");
    }

    #[test]
    fn panel_edit_returns_the_text_to_its_place() {
        let (_fx, mut it, mut en, _busy, _log) = queued("q072-edit", &["a", "b", "c"]);
        it.handle_key(alt_key(KeyCode::Char('q')), &mut en);
        it.handle_key(key(KeyCode::Down), &mut en);
        it.handle_key(key(KeyCode::Enter), &mut en);
        assert_eq!(it.input.as_str(), "b");
        it.input.set("bb");
        it.handle_key(key(KeyCode::Enter), &mut en);
        assert_eq!(queue_texts(&it), ["a", "bb", "c"]);
        assert_eq!(it.chats[PROG][1].text, queue::marked("bb"));
        assert!(it.input.is_empty());
    }

    #[test]
    fn esc_pulls_back_the_last_message_then_stops_typing() {
        let (_fx, mut it, mut en, _busy, _log) = queued("q072-esc", &["a", "b"]);
        it.handle_key(key(KeyCode::Esc), &mut en);
        assert_eq!(it.input.as_str(), "b");
        assert_eq!(queue_texts(&it), ["a"]);
        assert!(it.typing);
        it.handle_key(key(KeyCode::Esc), &mut en);
        assert!(!it.typing, "text in the input: Esc stops typing as before");
    }

    #[test]
    fn esc_cancels_a_queue_edit() {
        let (_fx, mut it, mut en, _busy, _log) = queued("q072-esc-edit", &["a"]);
        it.handle_key(alt_key(KeyCode::Char('q')), &mut en);
        it.handle_key(key(KeyCode::Char('e')), &mut en);
        assert_eq!(it.input.as_str(), "a");
        it.handle_key(key(KeyCode::Esc), &mut en);
        assert!(it.input.is_empty());
        assert_eq!(queue_texts(&it), ["a"]);
    }

    #[test]
    fn x_returns_a_confirmation_and_confirmed_clear_empties() {
        let (_fx, mut it, mut en, _busy, _log) = queued("q072-clear", &["a", "b"]);
        it.handle_key(alt_key(KeyCode::Char('q')), &mut en);
        let out = it.handle_key(key(KeyCode::Char('x')), &mut en);
        let modal = out.confirm.expect("asks first");
        assert_eq!(
            modal.action,
            crate::confirm::ConfirmAction::ClearQueue(PROG.to_string())
        );
        assert_eq!(it.queued_len(PROG), 2, "still there until confirmed");
        assert_eq!(it.queue_clear_confirmed(PROG), 2);
        assert!(it.chats[PROG].is_empty());
        assert!(!it.queue_focused(PROG));
    }

    #[test]
    fn s_and_alt_n_send_in_manual_mode() {
        let (_fx, mut it, mut en, busy, log) = queued("q072-send", &[]);
        it.chat_cfg.queue_send = crate::queue::QueueSend::Manual;
        busy.store(false, std::sync::atomic::Ordering::SeqCst);
        for t in ["a", "b", "c"] {
            it.send(PROG, t).unwrap();
        }
        assert!(entries(&log).is_empty(), "manual holds them");
        it.handle_key(alt_key(KeyCode::Char('n')), &mut en);
        assert_eq!(entries(&log), ["a"], "Alt+N from the input sends the next");
        it.handle_key(alt_key(KeyCode::Char('q')), &mut en);
        it.handle_key(key(KeyCode::Down), &mut en);
        it.handle_key(key(KeyCode::Down), &mut en);
        it.handle_key(key(KeyCode::Char('s')), &mut en);
        it.pump();
        assert_eq!(entries(&log), ["a", "c"], "s jumps the line");
    }

    #[test]
    fn click_selects_and_double_click_loads_the_message() {
        let (_fx, mut it, _en, _busy, _log) = queued("q072-click", &["a", "b"]);
        it.stop_typing();
        let out = it.queue_click(PROG, 1);
        assert!(out.notice.is_none());
        assert!(it.typing && it.queue_focused(PROG));
        assert!(it.input.is_empty());
        it.queue_click(PROG, 1);
        assert_eq!(it.input.as_str(), "b");
        assert_eq!(queue_texts(&it), ["a", "b"], "still queued until sent back");
    }

    #[test]
    fn only_instances_with_their_own_queue_host_a_panel() {
        let (_fx, it, _en, _busy, _log) = queued("q072-host", &["a"]);
        assert!(it.queue_hosted(PROG));
        assert!(!it.queue_hosted("nadie"));
        assert!(it.queue_view("nadie").is_empty());
        assert_eq!(it.queue_rows(Some("nadie"), 30), 0);
        assert_eq!(it.queue_rows(Some(PROG), 30), 3);
        let mut it = it;
        it.chat_cfg.queue_panel = crate::queue::QueuePanel::Hidden;
        assert_eq!(it.queue_rows(Some(PROG), 30), 0);
    }

    #[test]
    fn close_and_interrupt_clear_the_queue() {
        let (mut it, _busy, _log) = busy_setup();
        it.send("programador-1", "uno").unwrap();
        it.interrupt("programador-1").unwrap();
        assert_eq!(it.queued_len("programador-1"), 0);
        it.resume("programador-1").unwrap();
        it.send("programador-1", "dos").unwrap();
        it.close("programador-1").unwrap();
        assert_eq!(it.queued_len("programador-1"), 0);
    }

    #[test]
    fn select_by_key_and_cycle_within_role() {
        let (_fx, mut it, mut enrage, _log) = setup("cycle");
        assert_eq!(selected(&enrage), "programador-1");
        it.handle_key(key(KeyCode::Char(']')), &mut enrage);
        assert_eq!(selected(&enrage), "programador-2");
        it.handle_key(key(KeyCode::Char(']')), &mut enrage);
        assert_eq!(selected(&enrage), "programador-1", "wraps");
        it.handle_key(key(KeyCode::Char('[')), &mut enrage);
        assert_eq!(selected(&enrage), "programador-2");
        it.handle_key(ctrl(KeyCode::Right), &mut enrage);
        assert_eq!(selected(&enrage), "programador-1");
        it.handle_key(ctrl(KeyCode::Left), &mut enrage);
        assert_eq!(selected(&enrage), "programador-2");
        enrage.focus = 2;
        assert_eq!(selected(&enrage), "tester-1");
    }

    #[test]
    fn select_by_click_on_viewer_tab() {
        let (_fx, _it, mut enrage, _log) = setup("click");
        let area = Rect::new(0, 0, 120, 40);
        let [_, _, _, viewer_area] = crate::enrage::areas(area);
        enrage.focus = 0;
        enrage.open_instance("programador-1");
        enrage.open_instance("tester-1");
        // Tabs start two cells inside the panel: " programador-1 " is 15 cols.
        assert!(enrage.click(area, viewer_area.x + 2 + 3, viewer_area.y + 1));
        assert!(enrage.viewer_focus);
        assert_eq!(selected(&enrage), "programador-1");
        assert!(enrage.click(area, viewer_area.x + 2 + 17, viewer_area.y + 1));
        assert_eq!(selected(&enrage), "tester-1");
        assert!(enrage.click(area, 1, 5));
        assert!(!enrage.viewer_focus);
        assert_eq!(enrage.focus, 0);
    }

    #[test]
    fn send_reaches_only_selected_instance() {
        let (_fx, mut it, mut enrage, log) = setup("send");
        it.handle_key(key(KeyCode::Char(']')), &mut enrage);
        it.handle_key(key(KeyCode::Enter), &mut enrage);
        assert!(it.captures_input());
        type_text(&mut it, &mut enrage, "hola");
        let out = it.handle_key(key(KeyCode::Enter), &mut enrage);
        assert!(out.notice.is_none());
        let sends: Vec<String> = entries(&log)
            .into_iter()
            .filter(|e| e.contains(":send:"))
            .collect();
        assert_eq!(sends, ["m2:send:hola"]);
        assert_eq!(it.chats["programador-2"].last().unwrap().text, "hola");
        assert!(it.chats["programador-1"].is_empty());
    }

    #[test]
    fn interrupt_stops_only_selected_and_blocks_send() {
        let (_fx, mut it, mut enrage, log) = setup("interrupt");
        it.handle_key(key(KeyCode::Char(']')), &mut enrage);
        it.handle_key(ctrl(KeyCode::Char('x')), &mut enrage);
        let stops: Vec<String> = entries(&log)
            .into_iter()
            .filter(|e| e.ends_with(":stop"))
            .collect();
        assert_eq!(stops, ["m2:stop"]);
        assert!(!it.pool.is_launched("programador-2"));
        assert!(it.pool.is_launched("programador-1"));
        assert!(it.is_stopped("programador-2"));
        let err = it.send("programador-2", "x").unwrap_err();
        assert!(err.contains("reanudar"), "{err}");
    }

    #[test]
    fn esc_interrupts_running_then_falls_through() {
        let (_fx, mut it, mut enrage, _log) = setup("esc");
        let first = it.handle_key(key(KeyCode::Esc), &mut enrage);
        assert!(first.consumed);
        assert!(it.is_stopped("programador-1"));
        let second = it.handle_key(key(KeyCode::Esc), &mut enrage);
        assert!(!second.consumed, "stopped instance: Esc leaves Enrage");
    }

    #[test]
    fn resume_restarts_the_instance() {
        let (_fx, mut it, mut enrage, log) = setup("resume");
        it.handle_key(ctrl(KeyCode::Char('x')), &mut enrage);
        it.handle_key(key(KeyCode::Char('r')), &mut enrage);
        assert!(it.pool.is_launched("programador-1"));
        assert!(!it.is_stopped("programador-1"));
        let starts = entries(&log).iter().filter(|e| *e == "m1:start").count();
        assert_eq!(starts, 2);
        assert!(it.send("programador-1", "again").is_ok());
        let out = it.handle_key(key(KeyCode::Char('r')), &mut enrage);
        assert!(out.notice.unwrap().contains("ya esta activo"));
    }

    #[test]
    fn second_orchestrator_is_rejected_with_notice() {
        let (_fx, mut it, mut enrage, _log) = setup("orq");
        for expect_ok in [true, false] {
            it.handle_key(key(KeyCode::Char('n')), &mut enrage);
            assert!(it.prompt.is_some());
            // Role defaults to Programador; step back twice to Orquestador.
            it.handle_key(key(KeyCode::Left), &mut enrage);
            it.handle_key(key(KeyCode::Left), &mut enrage);
            let out = it.handle_key(key(KeyCode::Enter), &mut enrage);
            assert!(it.prompt.is_none());
            if expect_ok {
                assert!(out.notice.is_none(), "{out:?}");
            } else {
                assert!(out.notice.unwrap().contains("ya hay un orquestador"));
            }
        }
        assert_eq!(it.pool.by_role(Role::Orquestador).len(), 1);
        assert!(
            enrage
                .role_panels
                .iter()
                .any(|p| p.role == Role::Orquestador)
        );
    }

    #[test]
    fn prompt_spawns_with_model_and_x_closes() {
        let (_fx, mut it, mut enrage, _log) = setup("spawn");
        it.handle_key(key(KeyCode::Char('n')), &mut enrage);
        it.handle_key(key(KeyCode::Tab), &mut enrage); // kind
        it.handle_key(key(KeyCode::Tab), &mut enrage); // model
        type_text(&mut it, &mut enrage, "m9");
        it.handle_key(key(KeyCode::Enter), &mut enrage);
        let created = it.pool.get("programador-3").expect("created");
        assert_eq!(created.model, "m9");
        assert_eq!(enrage.role_panels[0].ids().len(), 3);
        it.handle_key(key(KeyCode::Char('x')), &mut enrage);
        assert!(it.pool.get("programador-1").is_none());
        assert_eq!(
            enrage.role_panels[0].ids(),
            ["programador-2", "programador-3"]
        );
    }

    #[test]
    fn events_update_the_right_panel_and_detail() {
        let (_fx, mut it, mut enrage, _log) = setup("events");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = 0;
        while seen < 3 && Instant::now() < deadline {
            let batch = it.pump();
            for (id, ev) in &batch {
                enrage.apply_instance_event(id, ev);
            }
            seen += batch.len();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(seen, 3);
        let programador = &enrage.role_panels[0];
        assert_eq!(
            programador.events("programador-2").unwrap(),
            [AgentEvent::Text("hi from m2".into())]
        );
        assert_eq!(
            programador.events("programador-1").unwrap(),
            [AgentEvent::Text("hi from m1".into())]
        );
        assert!(programador.events("tester-1").is_none());
        assert_eq!(it.chats["tester-1"][0].text, "hi from m3");
    }

    #[test]
    fn assign_uses_pipeline_card() {
        let (_fx, mut it, mut enrage, _log) = setup("assign");
        let card = enrage.selected_card_id().expect("card under cursor");
        let out = it.handle_key(key(KeyCode::Char('a')), &mut enrage);
        assert!(out.notice.is_none(), "{out:?}");
        assert_eq!(
            it.pool.get("programador-1").unwrap().feature.as_deref(),
            Some(card.as_str())
        );
    }

    #[test]
    fn session_view_renders() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (_fx, mut it, mut enrage, _log) = setup("render");
        it.handle_key(key(KeyCode::Char('n')), &mut enrage);
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        terminal
            .draw(|f| {
                render_session(
                    f,
                    f.area(),
                    &it,
                    "programador-1",
                    std::path::Path::new("."),
                    &crate::usage::no_usage,
                );
                render_prompt(f, f.area(), it.prompt.as_ref().unwrap());
            })
            .unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Sesion programador-1"));
        assert!(text.contains("Nueva instancia"));
    }

    #[test]
    fn session_view_draws_the_usage_bar_per_agent_kind() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (_fx, mut it, _enrage, _log) = setup("usage");
        let codex = it.spawn(Role::Tester, "codex", "gpt").unwrap();
        let claude = "programador-1";
        let strata = it.spawn(Role::Tester, "strata", "q").unwrap();
        let lookup = |kind: &str| match kind {
            "claude-code" => Some(crate::usage::sample(41.0, false)),
            "codex" => Some(crate::usage::sample(73.0, true)),
            _ => None,
        };
        let draw = |id: &str| {
            let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
            terminal
                .draw(|f| render_session(f, f.area(), &it, id, std::path::Path::new("."), &lookup))
                .unwrap();
            let text: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            text
        };
        let text = draw(claude);
        assert!(text.contains("41%") && !text.contains("(viejo)"), "claude");
        let text = draw(&codex);
        assert!(text.contains("73%") && text.contains("(viejo)"), "codex");
        assert!(!draw(&strata).contains('%'), "no subscription, no bar");
    }

    #[test]
    fn session_parts_give_the_transcript_most_of_a_tall_view() {
        let it = Interact::new(Arc::new(RecFactory(Arc::default())));
        let [top, chat, queue, input] = session_parts(Rect::new(0, 0, 80, 40), &it, "x");
        assert_eq!(top.height, detail_rows(40));
        assert!(top.height <= MAX_DETAIL_ROWS);
        assert!(chat.height > top.height, "transcript wins over detail");
        assert_eq!(queue.height, 0);
        assert!(input.height > 0);
    }

    #[test]
    fn session_parts_hide_detail_instead_of_a_sliver() {
        let it = Interact::new(Arc::new(RecFactory(Arc::default())));
        let input_min = input_box::height(&it.chat_cfg, 1);
        let mut saw_hidden = false;
        for height in 0..=80u16 {
            let top = session_parts(Rect::new(0, 0, 80, height), &it, "x")[0];
            assert!(
                top.height == 0 || top.height >= MIN_DETAIL_ROWS,
                "detail is 0 or at least the minimum at height {height}"
            );
            saw_hidden |= top.height == 0 && height >= MIN_CHAT_ROWS + input_min;
        }
        assert!(saw_hidden, "some mid heights hide the detail");
    }

    #[test]
    fn session_parts_tile_the_area_and_keep_the_transcript_minimum() {
        let it = Interact::new(Arc::new(RecFactory(Arc::default())));
        let input_min = input_box::height(&it.chat_cfg, 1);
        for height in 0..=80u16 {
            let area = Rect::new(3, 5, 80, height);
            let parts = session_parts(area, &it, "x");
            let total: u16 = parts.iter().map(|r| r.height).sum();
            assert_eq!(total, height, "areas cover the view at height {height}");
            let mut y = area.y;
            for part in parts {
                assert_eq!(part.y, y, "areas are stacked without gaps at {height}");
                assert!(part.height <= height);
                y += part.height;
            }
            assert!(
                parts[0].height <= MAX_DETAIL_ROWS,
                "detail capped at {height}"
            );
            if height >= MIN_CHAT_ROWS + input_min {
                assert!(
                    parts[1].height >= MIN_CHAT_ROWS,
                    "transcript minimum at {height}"
                );
            }
        }
    }

    /// Buffer of a test backend as text, one line per terminal row.
    fn buffer_rows(backend: &ratatui::backend::TestBackend) -> String {
        let buf = backend.buffer();
        let width = buf.area.width as usize;
        buf.content()
            .chunks(width)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    const WRAP_MARK: &str = "ZZLAST";

    /// Session view of an agent whose transcript is one message `text`.
    fn session_with_message(tag: &str, text: &str, width: u16) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (_fx, mut it, _enrage, _log) = setup(tag);
        it.chats
            .entry("programador-1".into())
            .or_default()
            .push(ChatLine {
                user: false,
                system: false,
                text: text.into(),
                peer: None,
                block: None,
            });
        let mut terminal = Terminal::new(TestBackend::new(width, 40)).unwrap();
        terminal
            .draw(|f| {
                render_session(
                    f,
                    f.area(),
                    &it,
                    "programador-1",
                    std::path::Path::new("."),
                    &crate::usage::no_usage,
                )
            })
            .unwrap();
        buffer_rows(terminal.backend())
    }

    #[test]
    fn session_wrap_keeps_last_word_visible_with_long_text() {
        let text = format!("{} {WRAP_MARK}", "palabra ".repeat(40));
        assert!(session_with_message("sw-long", &text, 30).contains(WRAP_MARK));
    }

    #[test]
    fn session_wrap_keeps_last_word_visible_after_word_wider_than_panel() {
        let text = format!("{} {WRAP_MARK}", "W".repeat(200));
        assert!(session_with_message("sw-word", &text, 30).contains(WRAP_MARK));
    }

    #[test]
    fn session_wrap_keeps_last_line_visible_with_embedded_newlines() {
        let text = format!(
            "{}\n{}\n{WRAP_MARK}",
            "linea uno ".repeat(10),
            "linea dos ".repeat(10)
        );
        assert!(session_with_message("sw-nl", &text, 30).contains(WRAP_MARK));
    }

    #[test]
    fn session_wrap_keeps_last_word_visible_with_wide_chars() {
        let text = format!("{} {WRAP_MARK}", "漢字".repeat(120));
        assert!(session_with_message("sw-cjk", &text, 30).contains(WRAP_MARK));
    }

    #[test]
    fn session_wrap_keeps_last_word_visible_at_small_width() {
        let text = format!("{} {WRAP_MARK}", "abcde fghijkl ".repeat(30));
        assert!(session_with_message("sw-small", &text, 12).contains(WRAP_MARK));
    }

    #[test]
    fn session_wrap_keeps_last_word_visible_after_resize() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (_fx, mut it, _enrage, _log) = setup("sw-resize");
        let text = format!("{} {WRAP_MARK}", "palabra ".repeat(40));
        it.chats
            .entry("programador-1".into())
            .or_default()
            .push(ChatLine {
                user: false,
                system: false,
                text,
                peer: None,
                block: None,
            });
        let mut terminal = Terminal::new(TestBackend::new(60, 40)).unwrap();
        terminal
            .draw(|f| {
                render_session(
                    f,
                    f.area(),
                    &it,
                    "programador-1",
                    std::path::Path::new("."),
                    &crate::usage::no_usage,
                )
            })
            .unwrap();
        assert!(buffer_rows(terminal.backend()).contains(WRAP_MARK));
        terminal.backend_mut().resize(24, 40);
        terminal
            .draw(|f| {
                render_session(
                    f,
                    f.area(),
                    &it,
                    "programador-1",
                    std::path::Path::new("."),
                    &crate::usage::no_usage,
                )
            })
            .unwrap();
        assert!(buffer_rows(terminal.backend()).contains(WRAP_MARK));
    }

    type Seen = Arc<Mutex<Vec<(String, String, Option<LaunchOverride>)>>>;

    /// Records every launch: agent, model and the orchestrator overrides.
    struct SeenFactory(Seen);

    impl AdapterFactory for SeenFactory {
        fn make(&self, kind: &str, model: &str) -> Box<dyn AgentAdapter> {
            self.make_with(kind, model, None)
        }
        fn make_with(
            &self,
            kind: &str,
            model: &str,
            launch: Option<&LaunchOverride>,
        ) -> Box<dyn AgentAdapter> {
            self.0
                .lock()
                .unwrap()
                .push((kind.into(), model.into(), launch.cloned()));
            Box::new(RecAdapter {
                label: model.to_string(),
                log: Arc::default(),
            })
        }
    }

    #[test]
    fn orchestrator_relaunch_applies_the_fresh_config() {
        let dir = std::env::temp_dir().join(format!("dragon-orch-relaunch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(crate::config::CONFIG_FILE),
            r#"{"enrage":{"orchestrator":{"agent":"codex","model":"gpt-5.5","permission_mode":"plan","extra_args":["-x"]}}}"#,
        )
        .unwrap();
        let seen: Seen = Arc::default();
        let mut it = Interact::new(Arc::new(SeenFactory(seen.clone())));
        it.config_dir = Some(dir.clone());
        let id = it
            .spawn(Role::Orquestador, "claude-code", "sonnet")
            .unwrap();
        assert_eq!(seen.lock().unwrap()[0].0, "claude-code");
        it.interrupt(&id).unwrap();

        // The config changed while it was stopped: the next launch uses it.
        it.resume(&id).unwrap();
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            last,
            (
                "codex".to_string(),
                "gpt-5.5".to_string(),
                Some(LaunchOverride {
                    permission_mode: Some(crate::config::PermissionMode::Plan),
                    extra_args: vec!["-x".to_string()],
                    isolate: true,
                    cwd: None,
                }),
            )
        );
        assert_eq!(it.pool.get(&id).unwrap().agent_kind, "codex");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tool_events_become_blocks_and_results_fill_them() {
        let (_fx, mut it, _enrage, _log) = setup("tool-blocks");
        let send = |it: &Interact, e: AgentEvent| {
            it.tx.send(("probe-1".to_string(), e)).unwrap();
        };
        send(&it, AgentEvent::Text("antes ".into()));
        send(
            &it,
            AgentEvent::ToolCall {
                id: "c1".into(),
                name: "Bash".into(),
                args: serde_json::json!({"command": "ls"}),
            },
        );
        send(
            &it,
            AgentEvent::ToolResult {
                id: "c1".into(),
                output: "a.rs".into(),
                is_error: false,
            },
        );
        send(&it, AgentEvent::Text("despues".into()));
        it.pump();
        let chat = &it.chats["probe-1"];
        assert_eq!(chat.len(), 3, "text, tool, text: {chat:?}");
        assert_eq!(chat[0].text, "antes ");
        assert!(chat[0].block.is_none());
        assert_eq!(
            chat[1].block,
            Some(crate::blocks::Block::Tool {
                id: "c1".into(),
                name: "Bash".into(),
                args: serde_json::json!({"command": "ls"}),
                result: Some(("a.rs".into(), false)),
            })
        );
        assert_eq!(chat[2].text, "despues");
    }

    #[test]
    fn session_view_folds_tool_blocks() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (_fx, mut it, _enrage, _log) = setup("session-blocks");
        it.chats
            .entry("probe-1".into())
            .or_default()
            .push(ChatLine {
                user: false,
                system: false,
                text: String::new(),
                peer: None,
                block: Some(crate::blocks::Block::Tool {
                    id: "c1".into(),
                    name: "Bash".into(),
                    args: serde_json::json!({"command": "ls"}),
                    result: Some(("SALIDA-LARGA".into(), false)),
                }),
            });
        let draw = |it: &Interact| {
            let mut terminal = Terminal::new(TestBackend::new(60, 30)).unwrap();
            terminal
                .draw(|f| {
                    render_session(
                        f,
                        f.area(),
                        it,
                        "probe-1",
                        std::path::Path::new("."),
                        &crate::usage::no_usage,
                    )
                })
                .unwrap();
            buffer_rows(terminal.backend())
        };
        let folded = draw(&it);
        assert!(folded.contains("listados"), "{folded}");
        assert!(!folded.contains("SALIDA-LARGA"), "{folded}");
        it.blocks.toggle("probe-1/0/0/0");
        assert!(draw(&it).contains("SALIDA-LARGA"));
    }

    fn line(user: bool, system: bool, text: &str) -> ChatLine {
        ChatLine {
            user,
            system,
            text: text.into(),
            peer: None,
            block: None,
        }
    }

    fn rows_of(layout: &ChatLayout) -> Vec<String> {
        layout
            .lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn chat_messages_group_agent_turns_and_drop_prefixes() {
        let tool = ChatLine {
            user: false,
            system: false,
            text: String::new(),
            peer: None,
            block: Some(Block::Tool {
                id: "t".into(),
                name: "Bash".into(),
                args: serde_json::json!({"command": "ls"}),
                result: None,
            }),
        };
        let chat = vec![
            line(true, false, "hola"),
            line(false, false, "uno"),
            tool,
            line(false, false, "   "),
            line(false, true, "ERR mal"),
        ];
        let msgs = chat_messages(&chat, false);
        let roles: Vec<ChatRole> = msgs.iter().map(|m| m.role).collect();
        assert_eq!(roles, [ChatRole::User, ChatRole::Agent, ChatRole::System]);
        assert_eq!(msgs[1].blocks.len(), 2, "text and tool share one message");
        assert_eq!(msgs[0].blocks, vec![Block::Text("hola".into())], "no '> '");
        assert_eq!(
            msgs[2].blocks,
            vec![Block::Text("ERR mal".into())],
            "no '# '"
        );
    }

    fn peer_line(kind: crate::app::PeerKind, from: &str, to: &str, wire: &str) -> ChatLine {
        ChatLine {
            user: true,
            system: false,
            text: wire.into(),
            peer: Some(crate::app::PeerMsg {
                kind,
                from: from.into(),
                to: to.into(),
            }),
            block: None,
        }
    }

    #[test]
    fn tell_and_ask_are_peer_messages_without_their_prefix() {
        use crate::app::PeerKind;
        let chat = vec![
            peer_line(
                PeerKind::Tell,
                "orquestador-1",
                "programador-2",
                "[de orquestador-1] hola",
            ),
            peer_line(
                PeerKind::Ask,
                "programador-1",
                "orquestador-1",
                "[ASK de programador-1] Rc o Arc?",
            ),
            line(true, false, "[de programador-1] humano"),
        ];
        let msgs = chat_messages(&chat, false);
        let roles: Vec<ChatRole> = msgs.iter().map(|m| m.role).collect();
        assert_eq!(roles, [ChatRole::Peer, ChatRole::Peer, ChatRole::User]);
        assert_eq!(msgs[0].blocks, vec![Block::Text("hola".into())]);
        assert_eq!(msgs[1].blocks, vec![Block::Text("Rc o Arc?".into())]);
        assert_eq!(msgs[1].peer.as_ref().map(|p| p.kind), Some(PeerKind::Ask));
        assert_eq!(
            msgs[2].peer, None,
            "a human line that starts with [de x] stays a user line"
        );
        assert_eq!(
            msgs[2].blocks,
            vec![Block::Text("[de programador-1] humano".into())]
        );
    }

    #[test]
    fn session_chat_renders_like_the_normal_chat() {
        let (_fx, mut it, _enrage, _log) = setup("unified");
        let chat = vec![
            line(true, false, "hola **x**"),
            line(
                false,
                false,
                "respuesta con `codigo`\n```rust\nfn a() {}\n```",
            ),
            line(false, true, "OK listo"),
            line(false, true, "ERR roto"),
        ];
        it.chats.insert("programador-1".into(), chat.clone());
        let cwd = std::path::Path::new(".");
        let session = it.transcript_layout("programador-1", 50, cwd);
        let normal = blocks::layout(&LayoutInput {
            messages: &chat_messages(&chat, false),
            session: "programador-1",
            width: 50,
            agent: &it.agent_name("programador-1"),
            state: &it.blocks,
            cwd,
            chat: it.chat_cfg,
            thinking: None,
        });
        assert_eq!(session.lines, normal.lines);
        assert_eq!(session.hits, normal.hits);
        assert_eq!(session.block_rows, normal.block_rows);
        let rows = rows_of(&session);
        assert!(rows[0].contains("usuario"), "{rows:?}");
        assert_eq!(rows[1], "hola **x**", "user text without '> ' or markdown");
        assert!(rows.iter().any(|r| r.contains("claude-code")), "{rows:?}");
        assert!(
            rows.iter()
                .any(|r| r.trim() == "· OK listo" || r.contains("OK listo"))
        );
        assert!(
            rows.iter()
                .all(|r| !r.starts_with("# ") && !r.starts_with("> "))
        );
    }

    #[test]
    fn chat_options_apply_live_to_the_session_view() {
        use crate::config::{Density, HeaderStyle, SystemLines};
        let (_fx, mut it, _enrage, _log) = setup("chat-opts");
        it.chats.insert(
            "programador-1".into(),
            vec![
                line(true, false, "hola"),
                line(false, true, "OK nota"),
                line(false, false, "listo"),
            ],
        );
        let cwd = std::path::Path::new(".");
        let rows = |it: &Interact| rows_of(&it.transcript_layout("programador-1", 40, cwd));
        let base = rows(&it);
        assert_eq!(base.len(), 7, "{base:?}");
        it.chat_cfg.headers = HeaderStyle::None;
        assert!(rows(&it).iter().all(|r| !r.contains("usuario")));
        it.chat_cfg.density = Density::Compact;
        assert!(rows(&it).iter().all(|r| !r.is_empty()), "no blank rows");
        it.chat_cfg.system_lines = SystemLines::Hide;
        assert!(rows(&it).iter().all(|r| !r.contains("OK nota")));
    }

    #[test]
    fn painted_height_matches_the_counted_rows() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (_fx, mut it, _enrage, _log) = setup("scroll-math");
        let chat: Vec<ChatLine> = (0..30)
            .map(|i| line(false, true, &format!("nota {i:02}")))
            .collect();
        it.chats.insert("programador-1".into(), chat);
        let cwd = std::path::Path::new(".");
        let layout = it.transcript_layout("programador-1", 30, cwd);
        let total = layout.lines.len();
        let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
        let mut used = 0;
        terminal
            .draw(|f| used = it.paint_layout(f, f.area(), layout, 1000))
            .unwrap();
        assert_eq!(used, total - 8, "clamped to the rows counted");
        let text = buffer_rows(terminal.backend());
        assert!(
            text.contains("nota 00") && !text.contains("nota 09"),
            "{text}"
        );
        assert_eq!(chat_top(total, 8, used), 0);
        assert_eq!(chat_top(total, 8, 0), total - 8);
    }

    #[test]
    fn jump_button_is_hidden_while_following_and_bottom_right_otherwise() {
        let area = Rect::new(2, 3, 40, 10);
        assert_eq!(jump_button_rect(area, 0), None, "following: no button");
        let rect = jump_button_rect(area, 4).expect("scrolled up: button");
        assert_eq!(rect.x + rect.width, area.right(), "right-aligned");
        assert_eq!(rect.y, area.bottom() - 1, "last row");
        assert_eq!(rect.height, 1);
        assert_eq!(jump_button_rect(Rect::new(0, 0, 40, 0), 4), None);
        assert_eq!(
            jump_button_rect(Rect::new(0, 0, 3, 10), 4),
            None,
            "too narrow"
        );
    }

    #[test]
    fn jump_button_hit_only_inside_the_button() {
        let area = Rect::new(0, 0, 40, 10);
        let rect = jump_button_rect(area, 1).unwrap();
        assert!(jump_button_hit(area, 1, rect.x, rect.y));
        assert!(jump_button_hit(area, 1, rect.right() - 1, rect.y));
        assert!(!jump_button_hit(area, 1, rect.x - 1, rect.y));
        assert!(!jump_button_hit(area, 1, rect.x, rect.y - 1));
        assert!(
            !jump_button_hit(area, 0, rect.x, rect.y),
            "hidden while following"
        );
    }

    #[test]
    fn following_keeps_the_newest_row_visible_as_content_grows() {
        // Offset 0 = follow: the tail is the last row shown for any length.
        for total in [10, 11, 25] {
            assert_eq!(chat_top(total, 8, 0), total - 8);
        }
    }

    #[test]
    fn usage_events_become_a_footer_block_of_the_current_turn() {
        let mut it = Interact::new(Arc::new(RecFactory(Arc::default())));
        let usage = |i, o, c| AgentEvent::Usage {
            input_tokens: i,
            output_tokens: o,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: c,
            off_context: false,
        };
        let id = "x".to_string();
        it.pump_with(vec![
            (id.clone(), AgentEvent::Text("hola".into())),
            (id.clone(), usage(100, 20, Some(0.5))),
            (id.clone(), usage(10, 2, None)),
        ]);
        let messages = it.transcript("x");
        assert_eq!(messages.len(), 1);
        let usage_blocks: Vec<&Block> = messages[0]
            .blocks
            .iter()
            .filter(|b| matches!(b, Block::Usage { .. }))
            .collect();
        assert_eq!(usage_blocks.len(), 1, "one footer per turn");
        let rows: Vec<String> = it
            .transcript_layout("x", 60, std::path::Path::new("."))
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert!(
            rows.iter()
                .any(|r| r.contains("110 ent / 22 sal") && r.contains("$0.5000")),
            "{rows:?}"
        );
        // A new user turn starts a new footer; usage before any answer is dropped.
        it.chats.get_mut("x").unwrap().push(ChatLine {
            user: true,
            system: false,
            text: "otra".into(),
            peer: None,
            block: None,
        });
        it.pump_with(vec![(id.clone(), usage(1, 1, None))]);
        assert_eq!(it.chats["x"].len(), 3);
    }

    #[test]
    fn transcript_layout_shows_thinking_only_for_running_instances() {
        let mut it = Interact::new(Arc::new(RecFactory(Arc::default())));
        let id = it.spawn(Role::Programador, "claude-code", "m1").unwrap();
        it.chats.entry(id.clone()).or_default().push(ChatLine {
            user: true,
            system: false,
            text: "hola".into(),
            peer: None,
            block: None,
        });
        let has = |it: &Interact| {
            it.transcript_layout(&id, 40, std::path::Path::new("."))
                .lines
                .iter()
                .any(|l| l.to_string().contains("pensando"))
        };
        it.details.get_mut(&id).unwrap().status = crate::theme::Status::Running;
        assert!(has(&it));
        it.details.get_mut(&id).unwrap().status = crate::theme::Status::Idle;
        assert!(!has(&it));
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    struct NullFactory;

    impl AdapterFactory for NullFactory {
        fn make(&self, _kind: &str, _model: &str) -> Box<dyn AgentAdapter> {
            unimplemented!("paste never starts an agent")
        }
    }

    #[test]
    fn multiline_paste_fills_the_typed_line_without_sending() {
        let mut it = Interact::new(Arc::new(NullFactory));
        assert!(!it.paste("ignorado"), "not typing, no prompt");
        assert!(it.input.is_empty());
        it.start_typing(None);
        assert!(!it.paste("linea uno\r\nlinea dos\n"));
        assert_eq!(it.input.as_str(), "linea uno\nlinea dos\n");
        assert!(it.typing, "paste keeps typing mode, nothing was sent");
    }

    #[test]
    fn paste_into_spawn_prompt_model_is_one_line() {
        let mut it = Interact::new(Arc::new(NullFactory));
        it.prompt = Some(SpawnPrompt::new());
        it.prompt.as_mut().unwrap().field = PromptField::Model;
        assert!(!it.paste("modelo\r\nnuevo"));
        assert_eq!(it.prompt.as_ref().unwrap().model, "modelo nuevo");
        // The typed line is not touched while the prompt is open.
        assert!(it.input.is_empty());
    }
}
