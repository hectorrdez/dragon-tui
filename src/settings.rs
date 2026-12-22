//! Ajustes > Adaptadores: install/connection status of each agent adapter.
//! Checks run on a background thread with its own tokio runtime, so the UI
//! never waits on them. The result lands in a shared slot that `render` reads.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use futures::future::join_all;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use reqwest::StatusCode;
use tokio::process::Command;
use tokio::time::timeout;

use crate::agent::strata::DEFAULT_BASE_URL;
use crate::agent::which::resolve_exe;
use crate::config::{self, AppConfig, OrchestratorConfig, PermissionMode};
use crate::dialog::AgentKind;
use crate::icons::{self, Icon};
use crate::models::{self, ModelCache};
use crate::theme;

pub const KEY_HINTS: &str =
    " Up/Down elegir   Tab campo   Izq/Der/Enter cambiar   Esc volver   q salir";
const TITLE: &str = "Ajustes - Adaptadores";
const DETAIL_TITLE: &str = "Detalle";
/// Lines shown above and below the list when it overflows (feature 073).
const MORE_UP: &str = "▲ más";
const MORE_DOWN: &str = "▼ más";

/// Display order. Index 0 is Strata (HTTP); the rest are CLIs, see `CLI_BINARIES`.
pub const ADAPTER_NAMES: [&str; 5] = ["Strata", "Claude Code", "Codex", "Pi", "Opencode"];
/// Executable names for `ADAPTER_NAMES[1..]`, in the same order.
const CLI_BINARIES: [&str; 4] = ["claude", "codex", "pi", "opencode"];
/// Row of the Enrage orchestrator, after the adapters (feature 043).
pub const ORCH_ROW: usize = ADAPTER_NAMES.len();
/// Row of the general interface options, the last one (feature 054).
pub const GENERAL_ROW: usize = ORCH_ROW + 1;
/// Row of the chat look options, the last one (feature 067).
pub const CHAT_ROW: usize = GENERAL_ROW + 1;
const ROW_COUNT: usize = CHAT_ROW + 1;
const ORCH_NAME: &str = "Orquestador";
const GENERAL_NAME: &str = "Interfaz";
const CHAT_NAME: &str = "Chat";

const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const CLI_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdapterState {
    Connected,
    Missing,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterStatus {
    pub name: &'static str,
    pub state: AdapterState,
    pub detail: String,
}

/// Latest results, written by the background thread. `None` while checking.
type Slot = Arc<Mutex<Option<Vec<AdapterStatus>>>>;

/// Editable field of the selected row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// Orchestrator row only: agent kind ("" = automatic).
    Agent,
    /// Orchestrator row only: model ("" = agent default, "Otro..." = type it).
    Model,
    Permission,
    Args,
    /// General row only: "Reducir animacion" on/off (feature 054).
    ReducedMotion,
    /// General row only: Claude Code narrator plugin, automatic/on/off (feature 084).
    Narrator,
    /// General row only: orchestrator review round on/off (feature 086).
    Patrol,
    /// General row only: context auto-clear on/off (feature 087).
    AutoClear,
    /// General row only: context tokens that trigger the auto-clear (087).
    AutoClearTokens,
    /// Chat row only: header of each message (feature 067).
    ChatHeaders,
    /// Chat row only: spacing between messages.
    ChatDensity,
    /// Chat row only: app-generated notes shown or hidden.
    ChatSystem,
    /// Chat row only: input as a box or a single line (feature 068).
    ChatInputStyle,
    /// Chat row only: most rows the input box grows to.
    ChatInputLines,
    /// Chat row only: separator between turns (feature 069).
    ChatSeparator,
    ChatCodeFrames,
    ChatThinking,
    ChatGroupTools,
    ChatFold,
    ChatFooter,
    /// Chat row only: queue or send straight to a busy agent (feature 071).
    ChatQueueMode,
    /// Chat row only: most queued messages per conversation.
    ChatQueueMax,
    /// Chat row only: queued messages leave by themselves or by key.
    ChatQueueSend,
    /// Chat row only: when the queue panel shows (feature 072).
    ChatQueuePanel,
}

/// Model choice that opens the text input of the orchestrator model.
const OTHER_MODEL: &str = "Otro...";
/// Fields of an adapter row whose launch options apply (feature 055). Strata
/// and Opencode rows have none: Tab and the arrows skip them.
const ADAPTER_FIELDS: [Field; 2] = [Field::Permission, Field::Args];
const NO_FIELDS: [Field; 0] = [];
const ORCH_FIELDS: [Field; 4] = [Field::Agent, Field::Model, Field::Permission, Field::Args];
const GENERAL_FIELDS: [Field; 5] = [
    Field::ReducedMotion,
    Field::Narrator,
    Field::Patrol,
    Field::AutoClear,
    Field::AutoClearTokens,
];
/// Thresholds the Ajustes row cycles through (a config file may hold any value).
const AUTOCLEAR_CHOICES: [u32; 4] = [100_000, 150_000, 180_000, 200_000];
/// Chat options, in Tab order, split under titled subsections (feature 073).
/// To add a Chat row: add the `Field` variant, list it here in its group and
/// in `CHAT_FIELDS` (same order; a test checks both), then add its label and
/// value in `chat_value` and its step in `step`/`activate`.
const CHAT_GROUPS: [(&str, &[Field]); 4] = [
    (
        "Mensajes",
        &[Field::ChatHeaders, Field::ChatDensity, Field::ChatSystem],
    ),
    ("Entrada", &[Field::ChatInputStyle, Field::ChatInputLines]),
    (
        "Cola",
        &[
            Field::ChatQueueMode,
            Field::ChatQueueMax,
            Field::ChatQueueSend,
            Field::ChatQueuePanel,
        ],
    ),
    (
        "Respuestas",
        &[
            Field::ChatSeparator,
            Field::ChatCodeFrames,
            Field::ChatThinking,
            Field::ChatGroupTools,
            Field::ChatFold,
            Field::ChatFooter,
        ],
    ),
];
const CHAT_FIELDS: [Field; 15] = [
    Field::ChatHeaders,
    Field::ChatDensity,
    Field::ChatSystem,
    Field::ChatInputStyle,
    Field::ChatInputLines,
    Field::ChatQueueMode,
    Field::ChatQueueMax,
    Field::ChatQueueSend,
    Field::ChatQueuePanel,
    Field::ChatSeparator,
    Field::ChatCodeFrames,
    Field::ChatThinking,
    Field::ChatGroupTools,
    Field::ChatFold,
    Field::ChatFooter,
];

pub struct SettingsScreen {
    pub selected: usize,
    pub field: Field,
    results: Slot,
    config_dir: PathBuf,
    pub config: AppConfig,
    /// Config load/save problem shown in the detail pane.
    pub notice: Option<String>,
    /// Text being typed (None = not editing) and the field it goes to.
    editing: Option<String>,
    editing_field: Field,
    /// Model lists (feature 032), shared with the rest of the session.
    models: ModelCache,
    /// First visible line of the list (feature 073). Wheel and PgUp/PgDn move
    /// it; `render` clamps it and, after a selection change, keeps the focused
    /// field visible (`reveal`). Cells because `render` takes `&self`.
    scroll: Cell<usize>,
    reveal: Cell<bool>,
    /// Body height of the last render, used by PgUp/PgDn.
    view: Cell<usize>,
}

impl SettingsScreen {
    /// Opens the screen and starts a background check of every adapter.
    pub fn open(config_dir: PathBuf) -> Self {
        let screen = Self::pending(config_dir);
        let slot = Arc::clone(&screen.results);
        std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            let statuses = runtime.block_on(check_all());
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(statuses);
            }
        });
        screen
    }

    fn pending(config_dir: PathBuf) -> Self {
        let (config, notice) = AppConfig::load(&config_dir);
        Self {
            selected: 0,
            field: Field::Permission,
            results: Arc::new(Mutex::new(None)),
            config_dir,
            config,
            notice,
            editing: None,
            editing_field: Field::Args,
            models: models::shared(),
            scroll: Cell::new(0),
            reveal: Cell::new(false),
            view: Cell::new(1),
        }
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    fn on_orchestrator(&self) -> bool {
        self.selected == ORCH_ROW
    }

    fn on_general(&self) -> bool {
        self.selected == GENERAL_ROW
    }

    fn on_chat(&self) -> bool {
        self.selected == CHAT_ROW
    }

    /// True for the rows of the CLI adapters (Strata to Opencode).
    fn is_adapter_row(&self) -> bool {
        self.selected < ORCH_ROW
    }

    /// Adapter id of an adapter row (not valid on the other rows).
    fn adapter_id(&self) -> &'static str {
        config::ADAPTER_IDS[self.selected]
    }

    fn row_fields(&self) -> &'static [Field] {
        if self.on_orchestrator() {
            &ORCH_FIELDS
        } else if self.on_general() {
            &GENERAL_FIELDS
        } else if self.on_chat() {
            &CHAT_FIELDS
        } else if config::applies_launch_options(self.adapter_id()) {
            &ADAPTER_FIELDS
        } else {
            &NO_FIELDS
        }
    }

    /// Moves focus to the next field of the selected row (Tab). Rows with no
    /// editable field (Strata, Opencode) do nothing.
    pub fn toggle_field(&mut self) {
        let fields = self.row_fields();
        if fields.is_empty() {
            return;
        }
        let at = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        self.field = fields[(at + 1) % fields.len()];
        self.reveal.set(true);
    }

    /// Moves the view by `lines` (negative = up) without changing the
    /// selection. Clamped at render time, when the height is known.
    pub fn scroll_by(&self, lines: isize) {
        let next = self.scroll.get().saturating_add_signed(lines);
        self.scroll.set(next);
    }

    /// PgUp/PgDn: one screen of the last render, keeping one line of overlap.
    pub fn page(&self, direction: isize) {
        let step = self.view.get().saturating_sub(1).max(1);
        self.scroll_by(direction * step as isize);
    }

    /// First visible line, as left by the last render.
    #[cfg(test)]
    pub fn scroll_offset(&self) -> usize {
        self.scroll.get()
    }

    /// True when Left/Right change the focused value.
    pub fn arrows_cycle(&self) -> bool {
        self.row_fields().contains(&self.field)
            && matches!(
                self.field,
                Field::Permission
                    | Field::Agent
                    | Field::Model
                    | Field::ReducedMotion
                    | Field::Narrator
                    | Field::Patrol
                    | Field::AutoClear
                    | Field::AutoClearTokens
                    | Field::ChatHeaders
                    | Field::ChatDensity
                    | Field::ChatSystem
                    | Field::ChatInputStyle
                    | Field::ChatInputLines
                    | Field::ChatSeparator
                    | Field::ChatCodeFrames
                    | Field::ChatThinking
                    | Field::ChatGroupTools
                    | Field::ChatFold
                    | Field::ChatFooter
                    | Field::ChatQueueMode
                    | Field::ChatQueueMax
                    | Field::ChatQueueSend
                    | Field::ChatQueuePanel
            )
    }

    /// Left/Right (`step` -1/+1) on the focused value.
    pub fn step(&mut self, step: isize) {
        if !self.row_fields().contains(&self.field) {
            return;
        }
        match self.field {
            Field::Permission => self.cycle_mode(step),
            Field::Agent => self.cycle_agent(step),
            Field::Model => self.cycle_model(step),
            Field::ReducedMotion => self.toggle_reduced_motion(),
            Field::Narrator => {
                self.config.narrator = self.config.narrator.step(step);
                self.save();
            }
            Field::Patrol => {
                self.config.patrol = !self.config.patrol;
                self.save();
            }
            Field::AutoClear => {
                self.config.autoclear = !self.config.autoclear;
                self.save();
            }
            Field::AutoClearTokens => {
                self.config.autoclear_tokens =
                    step_autoclear_tokens(self.config.autoclear_tokens, step);
                self.save();
            }
            Field::ChatHeaders => {
                self.config.chat.headers = self.config.chat.headers.step(step);
                self.save();
            }
            Field::ChatDensity => {
                self.config.chat.density = self.config.chat.density.step(step);
                self.save();
            }
            Field::ChatSystem => {
                self.config.chat.system_lines = self.config.chat.system_lines.step(step);
                self.save();
            }
            Field::ChatInputStyle => {
                self.config.chat.input_style = self.config.chat.input_style.step(step);
                self.save();
            }
            Field::ChatInputLines => {
                self.config.chat.step_max_lines(step);
                self.save();
            }
            Field::ChatSeparator => {
                self.config.chat.turn_separator = self.config.chat.turn_separator.step(step);
                self.save();
            }
            Field::ChatCodeFrames => {
                self.config.chat.code_frames = self.config.chat.code_frames.step(step);
                self.save();
            }
            Field::ChatThinking => {
                self.config.chat.thinking_indicator =
                    self.config.chat.thinking_indicator.step(step);
                self.save();
            }
            Field::ChatGroupTools => {
                self.config.chat.group_tools = !self.config.chat.group_tools;
                self.save();
            }
            Field::ChatFold => {
                self.config.chat.step_fold(step);
                self.save();
            }
            Field::ChatFooter => {
                self.config.chat.turn_footer = !self.config.chat.turn_footer;
                self.save();
            }
            Field::ChatQueueMode => {
                self.config.chat.queue_mode = self.config.chat.queue_mode.step(step);
                self.save();
            }
            Field::ChatQueueMax => {
                self.config.chat.step_queue_max(step);
                self.save();
            }
            Field::ChatQueueSend => {
                self.config.chat.queue_send = self.config.chat.queue_send.step(step);
                self.save();
            }
            Field::ChatQueuePanel => {
                self.config.chat.queue_panel = self.config.chat.queue_panel.step(step);
                self.save();
            }
            Field::Args => {}
        }
    }

    /// Flips "Reducir animacion" and saves at once (feature 054).
    fn toggle_reduced_motion(&mut self) {
        self.config.reduced_motion = !self.config.reduced_motion;
        self.save();
    }

    /// Current value of "Reducir animacion" as shown and stored.
    pub fn reduced_motion(&self) -> bool {
        self.config.reduced_motion
    }

    /// Moves the selected adapter's mode `step` positions among the modes it
    /// supports (wrapping) and saves immediately.
    pub fn cycle_mode(&mut self, step: isize) {
        if self.on_orchestrator() {
            self.cycle_orch_mode(step);
            return;
        }
        if !self.is_adapter_row() || !config::applies_launch_options(self.adapter_id()) {
            return;
        }
        let id = self.adapter_id();
        let modes = config::supported_modes(id);
        if modes.len() < 2 {
            return;
        }
        let current = modes
            .iter()
            .position(|m| *m == self.config.mode(id))
            .unwrap_or(0) as isize;
        let next = (current + step).rem_euclid(modes.len() as isize) as usize;
        self.config.set_mode(id, modes[next]);
        self.save();
    }

    fn orch(&self) -> OrchestratorConfig {
        self.config.enrage.orchestrator.clone().unwrap_or_default()
    }

    fn orch_mut(&mut self) -> &mut OrchestratorConfig {
        self.config
            .enrage
            .orchestrator
            .get_or_insert_with(OrchestratorConfig::default)
    }

    /// Agent the orchestrator modes are listed for ("" = claude-code).
    fn orch_agent_id(&self) -> String {
        match self.orch().agent.as_str() {
            "" => "claude-code".to_string(),
            id => id.to_string(),
        }
    }

    /// Agent cycle: automatic (""), then every known agent. Changing the agent
    /// resets model and permission mode to that agent's defaults.
    fn cycle_agent(&mut self, step: isize) {
        let mut items = vec![String::new()];
        items.extend(AgentKind::ALL.iter().map(|k| k.id().to_string()));
        let current = self.orch().agent;
        let at = items.iter().position(|i| *i == current).unwrap_or(0) as isize;
        let next = items[(at + step).rem_euclid(items.len() as isize) as usize].clone();
        if next != current {
            let orch = self.orch_mut();
            orch.agent = next;
            orch.model.clear();
            orch.permission_mode = None;
        }
        self.save();
    }

    /// Model cycle: default (""), the agent's models, then "Otro..." to type one.
    fn cycle_model(&mut self, step: isize) {
        let kind = AgentKind::ALL
            .into_iter()
            .find(|k| k.id() == self.orch_agent_id())
            .unwrap_or(AgentKind::ClaudeCode);
        self.models.request(kind);
        let listed = self
            .models
            .ready(kind)
            .unwrap_or_else(|| models::default_models(kind));
        let mut items = vec![String::new()];
        items.extend(listed);
        items.push(OTHER_MODEL.to_string());

        let model = self.orch().model;
        let at = items
            .iter()
            .position(|i| *i == model)
            .unwrap_or(items.len() - 1) as isize;
        let next = items[(at + step).rem_euclid(items.len() as isize) as usize].clone();
        if next == OTHER_MODEL {
            self.editing = Some(if items.contains(&model) {
                String::new()
            } else {
                model
            });
            self.editing_field = Field::Model;
            return;
        }
        self.orch_mut().model = next;
        self.save();
    }

    /// Orchestrator permission choices: adapter default (None), then the
    /// modes the agent supports.
    fn orch_mode_items(&self) -> Vec<Option<PermissionMode>> {
        std::iter::once(None)
            .chain(
                config::supported_modes(&self.orch_agent_id())
                    .into_iter()
                    .map(Some),
            )
            .collect()
    }

    fn cycle_orch_mode(&mut self, step: isize) {
        let items = self.orch_mode_items();
        let current = self.orch().permission_mode;
        let at = items.iter().position(|m| *m == current).unwrap_or(0) as isize;
        let next = items[(at + step).rem_euclid(items.len() as isize) as usize];
        self.orch_mut().permission_mode = next;
        self.save();
    }

    fn save(&mut self) {
        self.notice = self
            .config
            .save(&self.config_dir)
            .err()
            .map(|err| format!("no se pudo guardar {}: {err}", config::CONFIG_FILE));
    }

    /// Enter on a row: cycles the value, or starts editing text.
    pub fn activate(&mut self) {
        if !self.row_fields().contains(&self.field) {
            return;
        }
        match self.field {
            Field::Permission
            | Field::Agent
            | Field::Model
            | Field::ReducedMotion
            | Field::Narrator
            | Field::Patrol
            | Field::AutoClear
            | Field::AutoClearTokens
            | Field::ChatHeaders
            | Field::ChatDensity
            | Field::ChatSystem
            | Field::ChatInputStyle
            | Field::ChatInputLines
            | Field::ChatSeparator
            | Field::ChatCodeFrames
            | Field::ChatThinking
            | Field::ChatGroupTools
            | Field::ChatFold
            | Field::ChatFooter
            | Field::ChatQueueMode
            | Field::ChatQueueMax
            | Field::ChatQueueSend
            | Field::ChatQueuePanel => self.step(1),
            Field::Args => {
                let current = if self.on_orchestrator() {
                    self.orch().extra_args
                } else {
                    self.config.extra_args(self.adapter_id())
                };
                self.editing = Some(current.join(" "));
                self.editing_field = Field::Args;
            }
        }
    }

    /// Pasted text goes to the field being edited, on one line (feature 070).
    pub fn paste(&mut self, text: &str) -> bool {
        match self.editing.as_mut() {
            Some(buffer) => crate::text_input::paste_line(buffer, text),
            None => false,
        }
    }

    /// Keys while typing: Enter saves, Esc cancels.
    pub fn edit_key(&mut self, key: KeyEvent) {
        let Some(buffer) = self.editing.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Enter => {
                let text = self.editing.take().unwrap_or_default();
                self.commit_edit(&text);
            }
            KeyCode::Esc => self.editing = None,
            KeyCode::Backspace => {
                buffer.pop();
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                buffer.push(c);
            }
            _ => {}
        }
    }

    fn commit_edit(&mut self, text: &str) {
        match self.editing_field {
            Field::Model => self.orch_mut().model = text.trim().to_string(),
            _ if self.on_orchestrator() => {
                self.orch_mut().extra_args = config::split_extra_args(text)
            }
            _ => {
                let id = self.adapter_id();
                self.config
                    .set_extra_args(id, config::split_extra_args(text));
            }
        }
        self.save();
    }

    pub fn select_next(&mut self) {
        self.selected = (self.selected + 1).min(CHAT_ROW);
        self.sync_field();
        self.reveal.set(true);
    }

    pub fn select_prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
        self.sync_field();
        self.reveal.set(true);
    }

    /// Keeps the focused field valid for the newly selected row.
    fn sync_field(&mut self) {
        if !self.row_fields().contains(&self.field) {
            self.field = if self.on_general() {
                Field::ReducedMotion
            } else if self.on_chat() {
                Field::ChatHeaders
            } else {
                Field::Permission
            };
        }
    }

    fn statuses(&self) -> Option<Vec<AdapterStatus>> {
        self.results.lock().ok().and_then(|guard| guard.clone())
    }
}

/// Checks every adapter against the default Strata address.
pub async fn check_all() -> Vec<AdapterStatus> {
    check_all_with_base(DEFAULT_BASE_URL).await
}

/// Same as `check_all`, with the Strata base URL injectable for tests.
pub async fn check_all_with_base(strata_base: &str) -> Vec<AdapterStatus> {
    let strata = check_strata(strata_base);
    let clis = join_all(
        ADAPTER_NAMES[1..]
            .iter()
            .zip(CLI_BINARIES)
            .map(|(name, bin)| check_cli(name, bin)),
    );
    let (strata, clis) = tokio::join!(strata, clis);
    std::iter::once(strata).chain(clis).collect()
}

/// Strata is an HTTP server: GET `/health`, falling back to `/v1/models` on 404.
pub async fn check_strata(base_url: &str) -> AdapterStatus {
    let name = ADAPTER_NAMES[0];
    let base = base_url.trim_end_matches('/');
    let client = match reqwest::Client::builder().timeout(HTTP_TIMEOUT).build() {
        Ok(client) => client,
        Err(err) => return error(name, err.to_string()),
    };

    let mut url = format!("{base}/health");
    let mut result = client.get(&url).send().await.map(|resp| resp.status());
    if matches!(&result, Ok(status) if *status == StatusCode::NOT_FOUND) {
        url = format!("{base}/v1/models");
        result = client.get(&url).send().await.map(|resp| resp.status());
    }

    match result {
        Ok(status) if status.is_success() => AdapterStatus {
            name,
            state: AdapterState::Connected,
            detail: format!("GET {url} -> {status}"),
        },
        Ok(status) => error(name, format!("GET {url} -> {status}")),
        // Refused and timed-out connects both mean nothing is serving: Missing.
        Err(err) if err.is_connect() || err.is_timeout() => AdapterStatus {
            name,
            state: AdapterState::Missing,
            detail: format!("no hay servidor en {base}"),
        },
        Err(err) => error(name, err.to_string()),
    }
}

async fn check_cli(name: &'static str, bin: &str) -> AdapterStatus {
    match resolve_exe(bin) {
        None => AdapterStatus {
            name,
            state: AdapterState::Missing,
            detail: format!("'{bin}' no esta en PATH"),
        },
        Some(path) => {
            let probe = version_of(&path).await;
            cli_status(name, &path, probe)
        }
    }
}

/// Maps the outcome of `<cli> --version` to a status. Pure.
fn cli_status(name: &'static str, path: &Path, probe: Result<String, String>) -> AdapterStatus {
    match probe {
        Ok(version) => AdapterStatus {
            name,
            state: AdapterState::Connected,
            detail: format!("{version} ({})", path.display()),
        },
        Err(reason) => AdapterStatus {
            name,
            state: AdapterState::Error(reason.clone()),
            detail: format!("{}: {reason}", path.display()),
        },
    }
}

async fn version_of(path: &Path) -> Result<String, String> {
    let mut command = Command::new(path);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = timeout(CLI_TIMEOUT, command.output())
        .await
        .map_err(|_| format!("sin respuesta en {}s", CLI_TIMEOUT.as_secs()))?
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(format!("salida {}", output.status));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("version desconocida");
    Ok(line.to_string())
}

fn error(name: &'static str, reason: String) -> AdapterStatus {
    AdapterStatus {
        name,
        state: AdapterState::Error(reason.clone()),
        detail: reason,
    }
}

/// Badge label and color for a row. `None` means the check is still running.
fn badge_of(status: Option<&AdapterStatus>) -> (&'static str, Color) {
    match status.map(|s| &s.state) {
        None => ("COMPROBANDO", theme::TEXT_SECONDARY),
        Some(AdapterState::Connected) => ("CONECTADO", theme::STATUS_RUNNING),
        Some(AdapterState::Missing) => ("AUSENTE", theme::STATUS_IDLE),
        Some(AdapterState::Error(_)) => ("ERROR", theme::STATUS_ERROR),
    }
}

/// Icon of a row's badge.
fn badge_icon(status: Option<&AdapterStatus>) -> Icon {
    match status.map(|s| &s.state) {
        None | Some(AdapterState::Missing) => Icon::Idle,
        Some(AdapterState::Connected) => Icon::Ok,
        Some(AdapterState::Error(_)) => Icon::Error,
    }
}

fn field_style(screen: &SettingsScreen, field: Field) -> Style {
    if screen.field == field {
        Style::new().bg(theme::SURFACE_HIGH).fg(theme::TEXT)
    } else {
        Style::new().fg(theme::TEXT)
    }
}

/// Value shown for `field`: the typed text while it is being edited.
fn shown(screen: &SettingsScreen, field: Field, plain: String) -> String {
    match &screen.editing {
        Some(buffer) if screen.editing_field == field => format!("{buffer}_"),
        _ => plain,
    }
}

/// One "label: value" row; `badge` adds the YOLO badge after the value.
fn value_line(
    screen: &SettingsScreen,
    field: Field,
    label: &str,
    value: String,
    badge: bool,
) -> Line<'static> {
    let style = field_style(screen, field);
    let mut spans = vec![
        Span::styled(label.to_string(), style),
        Span::styled(value, style.add_modifier(Modifier::BOLD)),
    ];
    if badge {
        spans.push(Span::raw(" "));
        spans.push(theme::yolo_badge());
    }
    Line::from(spans)
}

fn args_text(args: Vec<String>) -> String {
    if args.is_empty() {
        "(vacio)".to_string()
    } else {
        args.join(" ")
    }
}

/// Mode value text: cycling hint when there is more than one choice.
fn mode_text(label: &str, choices: usize) -> String {
    if choices > 1 {
        format!("< {label} >")
    } else {
        format!("{label} (sin otros modos)")
    }
}

/// YOLO warning (when `yolo`) and the config notice, shared by both rows.
fn warnings(screen: &SettingsScreen, yolo: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if yolo {
        lines.push(Line::styled(
            format!(
                "{} YOLO: el agente ejecuta todo sin pedir permiso.",
                icons::g(Icon::Warning)
            ),
            Style::new().fg(theme::STATUS_ERROR),
        ));
    }
    if let Some(notice) = &screen.notice {
        lines.push(Line::styled(
            notice.clone(),
            Style::new().fg(theme::STATUS_ERROR),
        ));
    }
    lines
}

/// "Permisos" and "Args extra" rows of the selected adapter, plus notices.
/// Adapters that ignore launch options show "no aplica" instead (feature 055).
fn adapter_lines(screen: &SettingsScreen) -> Vec<Line<'static>> {
    let id = config::ADAPTER_IDS[screen.selected];
    if !config::applies_launch_options(id) {
        let mut lines = vec![
            Line::raw(""),
            Line::styled(
                format!(
                    "Permisos:   no aplica ({} no usa opciones de lanzamiento)",
                    ADAPTER_NAMES[screen.selected]
                ),
                Style::new().fg(theme::TEXT_SECONDARY),
            ),
            Line::styled(
                "Args extra: no aplica",
                Style::new().fg(theme::TEXT_SECONDARY),
            ),
        ];
        lines.extend(warnings(screen, false));
        return lines;
    }
    let mode = screen.config.mode(id);
    let choices = config::supported_modes(id).len();
    let args = shown(screen, Field::Args, args_text(screen.config.extra_args(id)));
    let mut lines = vec![
        Line::raw(""),
        value_line(
            screen,
            Field::Permission,
            "Permisos:   ",
            mode_text(mode.label(), choices),
            mode == PermissionMode::Yolo,
        ),
        value_line(screen, Field::Args, "Args extra: ", args, false),
    ];
    lines.extend(warnings(screen, mode == PermissionMode::Yolo));
    lines
}

/// Orchestrator rows (feature 043): agent, model, permissions, extra args.
fn orchestrator_lines(screen: &SettingsScreen) -> Vec<Line<'static>> {
    let orch = screen.orch();
    let agent = if orch.agent.is_empty() {
        "(automatico)".to_string()
    } else {
        orch.agent.clone()
    };
    let model = if orch.model.is_empty() {
        "(por defecto)".to_string()
    } else {
        orch.model.clone()
    };
    let choices = screen.orch_mode_items().len();
    let mode = match orch.permission_mode {
        Some(mode) => mode.label(),
        None => "(del agente)",
    };
    let yolo = orch.permission_mode == Some(PermissionMode::Yolo);
    let args = shown(screen, Field::Args, args_text(orch.extra_args.clone()));
    let mut lines = vec![
        Line::raw(""),
        value_line(
            screen,
            Field::Agent,
            "Agente:     ",
            format!("< {agent} >"),
            false,
        ),
        value_line(
            screen,
            Field::Model,
            "Modelo:     ",
            shown(screen, Field::Model, format!("< {model} >")),
            false,
        ),
        value_line(
            screen,
            Field::Permission,
            "Permisos:   ",
            mode_text(mode, choices),
            yolo,
        ),
        value_line(screen, Field::Args, "Args extra: ", args, false),
        Line::styled(
            "Aplica al relanzar el orquestador (r sobre el detenido).",
            Style::new().fg(theme::TEXT_SECONDARY),
        ),
    ];
    lines.extend(warnings(screen, yolo));
    lines
}

/// "Reducir animacion" row (feature 054) and the Claude Code narrator (feature 084).
fn general_lines(screen: &SettingsScreen) -> Vec<Line<'static>> {
    let value = if screen.reduced_motion() { "si" } else { "no" };
    vec![
        Line::raw(""),
        value_line(
            screen,
            Field::ReducedMotion,
            "Reducir animacion: ",
            format!("< {value} >"),
            false,
        ),
        Line::styled(
            "Sin barrido de transicion al entrar o salir de Enrage. DRAGON_REDUCED_MOTION=1 la fuerza.",
            Style::new().fg(theme::TEXT_SECONDARY),
        ),
        Line::raw(""),
        value_line(
            screen,
            Field::Narrator,
            "Narrador Claude:",
            format!("< {} >", screen.config.narrator.label()),
            false,
        ),
        Line::styled(
            "Plugin narrator@better-claude en Claude Code. Automatico = el de tus ajustes de Claude. Alt+M o clic en el chat.",
            Style::new().fg(theme::TEXT_SECONDARY),
        ),
        Line::raw(""),
        value_line(
            screen,
            Field::Patrol,
            "Ronda del orquestador:",
            format!("< {} >", if screen.config.patrol { "si" } else { "no" }),
            false,
        ),
        Line::styled(
            "Cada 5 min el orquestador revisa a los agentes (cerrar terminados, levantar los que falten). Sin cambios no se envia nada.",
            Style::new().fg(theme::TEXT_SECONDARY),
        ),
        Line::raw(""),
        value_line(
            screen,
            Field::AutoClear,
            "Limpiar contexto de agentes:",
            format!("< {} >", if screen.config.autoclear { "si" } else { "no" }),
            false,
        ),
        Line::styled(
            "Al llegar al limite el agente escribe una nota, se relanza con sesion nueva y sigue con ella.",
            Style::new().fg(theme::TEXT_SECONDARY),
        ),
        Line::raw(""),
        value_line(
            screen,
            Field::AutoClearTokens,
            "Limite de contexto:",
            format!("< {}k >", screen.config.autoclear_tokens / 1000),
            false,
        ),
        Line::styled(
            "Tokens de contexto que disparan la limpieza (por defecto 150k).",
            Style::new().fg(theme::TEXT_SECONDARY),
        ),
    ]
}

/// Next threshold of `AUTOCLEAR_CHOICES` in the direction of `step`; a value
/// outside the list moves to the nearest choice on that side.
fn step_autoclear_tokens(current: u32, step: isize) -> u32 {
    let next = if step >= 0 {
        AUTOCLEAR_CHOICES.iter().find(|c| **c > current)
    } else {
        AUTOCLEAR_CHOICES.iter().rev().find(|c| **c < current)
    };
    match next {
        Some(c) => *c,
        None if step >= 0 => AUTOCLEAR_CHOICES[0],
        None => AUTOCLEAR_CHOICES[AUTOCLEAR_CHOICES.len() - 1],
    }
}

/// "Chat" row: the options of `CHAT_GROUPS`, each group under its title
/// (feature 067, subsections feature 073).
fn chat_lines(screen: &SettingsScreen) -> Vec<Line<'static>> {
    let mut lines = vec![Line::raw("")];
    for (title, fields) in CHAT_GROUPS {
        lines.push(Line::styled(
            title,
            Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
        ));
        for &field in fields {
            let (label, value) = chat_value(screen, field);
            lines.push(value_line(screen, field, label, value, false));
        }
    }
    lines.push(Line::styled(
        "Se aplica en vivo al chat, al orquestador y a la sesion de agente.",
        Style::new().fg(theme::TEXT_SECONDARY),
    ));
    lines
}

/// Label and current value of one Chat option.
fn chat_value(screen: &SettingsScreen, field: Field) -> (&'static str, String) {
    let chat = screen.config.chat;
    match field {
        Field::ChatHeaders => ("Cabeceras:      ", format!("< {} >", chat.headers.label())),
        Field::ChatDensity => ("Densidad:       ", format!("< {} >", chat.density.label())),
        Field::ChatSystem => (
            "Lineas sistema: ",
            format!("< {} >", chat.system_lines.label()),
        ),
        Field::ChatInputStyle => (
            "Entrada:        ",
            format!("< {} >", chat.input_style.label()),
        ),
        Field::ChatInputLines => ("Filas maximas:  ", format!("< {} >", chat.max_lines())),
        Field::ChatSeparator => (
            "Separador turno:",
            format!("< {} >", chat.turn_separator.label()),
        ),
        Field::ChatCodeFrames => (
            "Codigo:         ",
            format!("< {} >", chat.code_frames.label()),
        ),
        Field::ChatThinking => (
            "Pensando:       ",
            format!("< {} >", chat.thinking_indicator.label()),
        ),
        Field::ChatGroupTools => (
            "Agrupar tools:  ",
            format!("< {} >", config::yes_no(chat.group_tools)),
        ),
        Field::ChatFold => (
            "Plegar largas:  ",
            format!("< {} >", fold_label(chat.fold_long)),
        ),
        Field::ChatFooter => (
            "Pie de turno:   ",
            format!("< {} >", config::yes_no(chat.turn_footer)),
        ),
        Field::ChatQueueMode => (
            "Cola mensajes:  ",
            format!("< {} >", chat.queue_mode.label()),
        ),
        Field::ChatQueueMax => ("Tope de cola:   ", format!("< {} >", chat.queue_cap())),
        Field::ChatQueueSend => (
            "Envio de cola:  ",
            format!("< {} >", chat.queue_send.label()),
        ),
        Field::ChatQueuePanel => (
            "Panel de cola:  ",
            format!("< {} >", chat.queue_panel.label()),
        ),
        _ => ("", String::new()),
    }
}

/// Line of a Chat field inside `chat_lines` (titles and the leading blank
/// line included), or None when the field is not a Chat option.
fn chat_field_line(field: Field) -> Option<usize> {
    let mut line = 1; // leading blank line
    for (_, fields) in CHAT_GROUPS {
        line += 1; // group title
        for &candidate in fields {
            if candidate == field {
                return Some(line);
            }
            line += 1;
        }
    }
    None
}

/// Label of the fold threshold: rows, or "nunca" for 0.
fn fold_label(rows: u16) -> String {
    if rows == 0 {
        "nunca".to_string()
    } else {
        format!("{rows} lineas")
    }
}

/// Summary shown in the chat row of the list.
fn chat_summary(screen: &SettingsScreen) -> String {
    let chat = screen.config.chat;
    format!(
        "cabeceras {} · {} · entrada {}",
        chat.headers.label(),
        chat.density.label(),
        chat.input_style.label()
    )
}

/// Summary shown in the interface row of the list.
fn general_summary(screen: &SettingsScreen) -> String {
    if screen.reduced_motion() {
        "animacion reducida".to_string()
    } else {
        "animacion normal".to_string()
    }
}

/// Summary shown in the orchestrator row of the list.
fn orchestrator_summary(screen: &SettingsScreen) -> String {
    let orch = screen.orch();
    let agent = if orch.agent.is_empty() {
        "automatico"
    } else {
        orch.agent.as_str()
    };
    if orch.model.is_empty() {
        agent.to_string()
    } else {
        format!("{agent} · {}", orch.model)
    }
}

pub fn render(frame: &mut Frame, area: Rect, screen: &SettingsScreen) {
    let title = theme::panel_title(Icon::Settings, TITLE, Some(ADAPTER_NAMES.len()), true);
    let block = theme::panel_block(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let statuses = screen.statuses();
    // Table rows, a spacer, then the detail: one list that scrolls as a whole.
    let mut lines: Vec<Line> = (0..ROW_COUNT)
        .map(|index| {
            let selected = index == screen.selected;
            let (bar, name_style, row_style) = if selected {
                (
                    Span::styled(theme::selected_bar(), theme::selected_bar_style()),
                    theme::selected_row_style(),
                    Style::new().bg(theme::SURFACE_HIGH),
                )
            } else {
                (Span::raw(" "), Style::new().fg(theme::TEXT), Style::new())
            };
            let name = match index {
                CHAT_ROW => CHAT_NAME,
                GENERAL_ROW => GENERAL_NAME,
                ORCH_ROW => ORCH_NAME,
                _ => ADAPTER_NAMES[index],
            };
            let badge = if index == ORCH_ROW {
                Span::styled(
                    orchestrator_summary(screen),
                    Style::new().fg(theme::TEXT_SECONDARY),
                )
            } else if index == CHAT_ROW {
                Span::styled(chat_summary(screen), Style::new().fg(theme::TEXT_SECONDARY))
            } else if index == GENERAL_ROW {
                Span::styled(
                    general_summary(screen),
                    Style::new().fg(theme::TEXT_SECONDARY),
                )
            } else {
                let status = statuses.as_ref().and_then(|list| list.get(index));
                let (label, color) = badge_of(status);
                theme::labeled_badge(badge_icon(status), label, color)
            };
            Line::from(vec![
                bar,
                Span::styled(
                    format!(" {} ", icons::g(icons::agent_icon(name))),
                    Style::new().fg(theme::ACCENT),
                ),
                Span::styled(format!("{name:<12}"), name_style),
                Span::raw(" "),
                badge,
            ])
            .style(row_style)
        })
        .collect();
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(
            format!("{} ", icons::g(Icon::Folder)),
            Style::new().fg(theme::ACCENT),
        ),
        Span::styled(
            DETAIL_TITLE,
            Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
        ),
    ]));
    let table_len = lines.len();

    let (detail_lines, extra) = if screen.on_orchestrator() {
        (
            vec![Line::styled(
                "Orquestador de Enrage: agente, modelo y permisos del que coordina.",
                Style::new().fg(theme::TEXT),
            )],
            orchestrator_lines(screen),
        )
    } else if screen.on_general() {
        (
            vec![Line::styled(
                "Interfaz: opciones generales de la aplicacion.",
                Style::new().fg(theme::TEXT),
            )],
            general_lines(screen),
        )
    } else if screen.on_chat() {
        (
            vec![Line::styled(
                "Chat: aspecto de los mensajes en los tres chats.",
                Style::new().fg(theme::TEXT),
            )],
            chat_lines(screen),
        )
    } else {
        let lines = match statuses {
            None => vec![Line::styled(
                "Comprobando adaptadores...",
                Style::new().fg(theme::TEXT_SECONDARY),
            )],
            Some(list) => match list.get(screen.selected) {
                Some(status) => {
                    let (label, color) = badge_of(Some(status));
                    vec![
                        Line::from(vec![
                            Span::styled(
                                ADAPTER_NAMES[screen.selected],
                                Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
                            ),
                            Span::raw(" "),
                            theme::labeled_badge(badge_icon(Some(status)), label, color),
                        ]),
                        Line::styled(status.detail.clone(), Style::new().fg(theme::TEXT)),
                    ]
                }
                None => Vec::new(),
            },
        };
        (lines, adapter_lines(screen))
    };
    let width = usize::from(inner.width);
    let head = wrap_lines(detail_lines, width);
    let extra = wrap_lines(extra, width);
    // The focused field's line; the table row when the field is not a line.
    let focus = match detail_focus(screen) {
        Some(at) => table_len + head.len() + at,
        None => screen.selected,
    };
    lines.extend(head);
    lines.extend(extra);
    let total = lines.len();

    // With more lines than the panel, one line above and below hold the marks.
    let marks = u16::from(total > usize::from(inner.height));
    let [top, body, bottom] = Layout::vertical([
        Constraint::Length(marks),
        Constraint::Min(0),
        Constraint::Length(marks),
    ])
    .areas(inner);
    let height = usize::from(body.height);
    screen.view.set(height.max(1));

    let max_offset = total.saturating_sub(height);
    let mut offset = screen.scroll.get().min(max_offset);
    if screen.reveal.replace(false) {
        let rows = height.max(1);
        if focus < offset {
            offset = focus;
        } else if focus >= offset + rows {
            offset = focus + 1 - rows;
        }
        offset = offset.min(max_offset);
    }
    screen.scroll.set(offset);

    let mark_style = Style::new().fg(theme::TEXT_SECONDARY);
    if marks > 0 && offset > 0 {
        frame.render_widget(Line::styled(MORE_UP, mark_style), top);
    }
    if marks > 0 && offset < max_offset {
        frame.render_widget(Line::styled(MORE_DOWN, mark_style), bottom);
    }
    let visible: Vec<Line> = lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(visible), body);
}

/// Index, inside the detail lines after the table, of the focused field's line.
fn detail_focus(screen: &SettingsScreen) -> Option<usize> {
    if screen.on_chat() {
        chat_field_line(screen.field)
    } else {
        // Field lines follow a leading blank line, in `row_fields` order.
        screen
            .row_fields()
            .iter()
            .position(|f| *f == screen.field)
            .map(|at| 1 + at)
    }
}

/// Splits lines wider than `width` into several lines, so the detail text
/// stays readable without the paragraph wrap (feature 073). Only plain
/// single-span lines are split; the rest are kept as they are.
fn wrap_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        if width == 0 || line.width() <= width || line.spans.len() != 1 {
            out.push(line);
            continue;
        }
        let span_style = line.spans[0].style;
        let chars: Vec<char> = line.spans[0].content.chars().collect();
        for chunk in chars.chunks(width) {
            let text: String = chunk.iter().collect();
            out.push(Line::from(Span::styled(text, span_style)).style(line.style));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::path::PathBuf;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 20;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("dragon-settings-{tag}-{nanos}"))
    }

    fn pending() -> SettingsScreen {
        SettingsScreen::pending(temp_dir("none"))
    }

    fn seeded(selected: usize, statuses: Vec<AdapterStatus>) -> SettingsScreen {
        let screen = pending();
        *screen.results.lock().unwrap() = Some(statuses);
        SettingsScreen { selected, ..screen }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn sample_statuses() -> Vec<AdapterStatus> {
        vec![
            AdapterStatus {
                name: "Strata",
                state: AdapterState::Connected,
                detail: "GET /health -> 200 OK".into(),
            },
            AdapterStatus {
                name: "Claude Code",
                state: AdapterState::Missing,
                detail: "'claude' no esta en PATH".into(),
            },
            AdapterStatus {
                name: "Codex",
                state: AdapterState::Error("salida 1".into()),
                detail: "C:/bin/codex.cmd: salida 1".into(),
            },
            AdapterStatus {
                name: "Pi",
                state: AdapterState::Missing,
                detail: "'pi' no esta en PATH".into(),
            },
            AdapterStatus {
                name: "Opencode",
                state: AdapterState::Connected,
                detail: "1.4.2 (C:/bin/opencode.exe)".into(),
            },
        ]
    }

    fn render_screen(screen: &SettingsScreen) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), screen))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    /// Serves fixed status lines per request path. Unknown paths get 404.
    async fn spawn_stub(routes: &'static [(&'static str, &'static str)]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let status = routes
                        .iter()
                        .find(|(route, _)| *route == path)
                        .map(|(_, status)| *status)
                        .unwrap_or("404 Not Found");
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn strata_health_ok_is_connected() {
        let base = spawn_stub(&[("/health", "200 OK")]).await;
        let status = check_strata(&base).await;
        assert_eq!(status.name, "Strata");
        assert_eq!(status.state, AdapterState::Connected);
        assert!(status.detail.contains("/health"));
    }

    #[tokio::test]
    async fn strata_falls_back_to_models_when_health_is_404() {
        let base = spawn_stub(&[("/v1/models", "200 OK")]).await;
        let status = check_strata(&base).await;
        assert_eq!(status.state, AdapterState::Connected);
        assert!(status.detail.contains("/v1/models"));
    }

    #[tokio::test]
    async fn strata_server_error_is_error_state() {
        let base = spawn_stub(&[("/health", "503 Service Unavailable")]).await;
        let status = check_strata(&base).await;
        assert!(matches!(status.state, AdapterState::Error(_)));
    }

    #[tokio::test]
    async fn strata_connection_refused_is_missing() {
        // Bind then drop, so the port is free and nothing listens on it.
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let status = check_strata(&format!("http://{addr}")).await;
        assert_eq!(status.state, AdapterState::Missing);
    }

    #[test]
    fn cli_probe_success_is_connected_with_version() {
        let path = PathBuf::from("C:/bin/claude.cmd");
        let status = cli_status("Claude Code", &path, Ok("claude 2.1.0".into()));
        assert_eq!(status.state, AdapterState::Connected);
        assert!(status.detail.starts_with("claude 2.1.0"));
    }

    #[test]
    fn cli_probe_failure_is_error_state() {
        let path = PathBuf::from("C:/bin/codex.cmd");
        let status = cli_status("Codex", &path, Err("salida 2".into()));
        assert_eq!(status.state, AdapterState::Error("salida 2".into()));
    }

    #[test]
    fn badge_maps_each_state_to_its_color() {
        let connected = AdapterStatus {
            name: "Pi",
            state: AdapterState::Connected,
            detail: String::new(),
        };
        let missing = AdapterStatus {
            state: AdapterState::Missing,
            ..connected.clone()
        };
        let error = AdapterStatus {
            state: AdapterState::Error("x".into()),
            ..connected.clone()
        };
        assert_eq!(
            badge_of(Some(&connected)),
            ("CONECTADO", theme::STATUS_RUNNING)
        );
        assert_eq!(badge_of(Some(&missing)), ("AUSENTE", theme::STATUS_IDLE));
        assert_eq!(badge_of(Some(&error)), ("ERROR", theme::STATUS_ERROR));
        assert_eq!(badge_of(None), ("COMPROBANDO", theme::TEXT_SECONDARY));
    }

    #[test]
    fn render_while_checking_shows_all_adapter_names() {
        let text = buffer_text(&render_screen(&pending()));
        for name in ADAPTER_NAMES {
            assert!(text.contains(name), "missing {name}");
        }
        assert!(text.contains("Comprobando adaptadores"));
    }

    #[test]
    fn render_shows_all_five_adapters_and_selected_detail() {
        let screen = seeded(2, sample_statuses());
        let text = buffer_text(&render_screen(&screen));
        for name in ADAPTER_NAMES {
            assert!(text.contains(name), "missing {name}");
        }
        assert!(text.contains("CONECTADO"));
        assert!(text.contains("AUSENTE"));
        assert!(text.contains("ERROR"));
        assert!(text.contains("C:/bin/codex.cmd: salida 1"));
        assert!(
            !text.contains("GET /health -> 200 OK"),
            "only the selected detail shows"
        );
    }

    #[test]
    fn selection_moves_detail_pane_and_clamps() {
        let mut screen = seeded(0, sample_statuses());
        assert!(buffer_text(&render_screen(&screen)).contains("GET /health -> 200 OK"));

        screen.select_prev();
        assert_eq!(screen.selected, 0, "cannot go above the first adapter");

        for _ in 0..10 {
            screen.select_next();
        }
        assert_eq!(screen.selected, CHAT_ROW, "chat is the last row");
        screen.select_prev();
        assert_eq!(screen.selected, GENERAL_ROW);
        let text = buffer_text(&render_screen(&screen));
        assert!(text.contains("Reducir animacion"));
        assert!(!text.contains("GET /health -> 200 OK"));

        screen.select_prev();
        assert_eq!(screen.selected, ORCH_ROW);
        let text = buffer_text(&render_screen(&screen));
        assert!(text.contains("Orquestador de Enrage"));
        assert!(!text.contains("GET /health -> 200 OK"));

        screen.select_prev();
        assert_eq!(screen.selected, ADAPTER_NAMES.len() - 1);
        let text = buffer_text(&render_screen(&screen));
        assert!(text.contains("1.4.2 (C:/bin/opencode.exe)"));
        assert!(!text.contains("GET /health -> 200 OK"));
    }

    #[test]
    fn open_starts_pending_at_first_row() {
        let screen = pending();
        assert_eq!(screen.selected, 0);
        assert!(screen.statuses().is_none());
    }

    #[test]
    fn check_all_order_matches_display_order() {
        assert_eq!(
            ADAPTER_NAMES,
            ["Strata", "Claude Code", "Codex", "Pi", "Opencode"]
        );
        assert_eq!(CLI_BINARIES.len(), ADAPTER_NAMES.len() - 1);
    }

    #[test]
    fn badges_and_title_carry_icons() {
        let screen = seeded(0, sample_statuses());
        let text = buffer_text(&render_screen(&screen));
        assert!(text.contains("⚙ Ajustes - Adaptadores (5)"));
        assert!(text.contains("✔ CONECTADO"));
        assert!(text.contains("✖ ERROR"));
        assert!(text.contains("◐ AUSENTE"));
        assert!(text.contains("✦ Claude Code"), "agent icon per row");
        let ascii = crate::icons::with_ascii(true, || buffer_text(&render_screen(&screen)));
        assert!(ascii.contains("v CONECTADO"));
        assert!(!ascii.contains("✔"));
    }

    #[test]
    fn default_for_claude_is_safe_and_yolo_is_opt_in() {
        let screen = seeded(1, sample_statuses());
        let text = buffer_text(&render_screen(&screen));
        assert!(text.contains("Permisos:"));
        assert!(text.contains("Args extra:"));
        assert!(text.contains("< Por defecto >"));
        assert!(!text.contains("⚠ YOLO"));
        assert!(!text.contains("sin pedir permiso"));
    }

    #[test]
    fn unsupported_modes_are_hidden_for_pi() {
        let mut screen = seeded(3, sample_statuses());
        screen.cycle_mode(1);
        let text = buffer_text(&render_screen(&screen));
        assert!(text.contains("Por defecto (sin otros modos)"));
        assert!(!text.contains("⚠ YOLO"));
    }

    #[test]
    fn cycling_changes_mode_and_persists() {
        let dir = temp_dir("cycle");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = 1;
        assert_eq!(screen.config.mode("claude-code"), PermissionMode::Default);
        screen.cycle_mode(-1); // Default wraps to Yolo
        assert_eq!(screen.config.mode("claude-code"), PermissionMode::Yolo);
        screen.cycle_mode(-1); // Plan
        let (saved, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert_eq!(saved.mode("claude-code"), PermissionMode::Plan);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn orch(screen: &SettingsScreen) -> OrchestratorConfig {
        screen
            .config
            .enrage
            .orchestrator
            .clone()
            .unwrap_or_default()
    }

    #[test]
    fn reduced_motion_row_toggles_saves_and_tab_stays_on_it() {
        let dir = temp_dir("reduced-row");
        let mut screen = SettingsScreen::pending(dir.clone());
        for _ in 0..GENERAL_ROW {
            screen.select_next();
        }
        assert_eq!(screen.selected, GENERAL_ROW);
        assert!(!screen.reduced_motion(), "default off");
        screen.toggle_field();
        assert_eq!(screen.field, Field::Narrator, "Tab moves to the narrator");
        screen.toggle_field();
        assert_eq!(screen.field, Field::Patrol, "Tab moves to the patrol");
        screen.toggle_field();
        assert_eq!(screen.field, Field::AutoClear, "then the auto-clear");
        screen.toggle_field();
        assert_eq!(screen.field, Field::AutoClearTokens, "then its threshold");
        screen.toggle_field();
        assert_eq!(screen.field, Field::ReducedMotion, "five fields, Tab wraps");
        screen.activate();
        assert!(screen.reduced_motion());
        assert!(AppConfig::load(&dir).0.reduced_motion, "persisted");
        screen.step(-1);
        assert!(!screen.reduced_motion(), "arrows toggle too");
        assert!(screen.arrows_cycle());
        screen.select_prev();
        assert_eq!(screen.selected, ORCH_ROW);
        assert!(!screen.is_editing());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reduced_motion_row_shows_its_state() {
        let dir = temp_dir("reduced-view");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = GENERAL_ROW;
        screen.field = Field::ReducedMotion;
        let off = buffer_text(&render_screen(&screen));
        assert!(off.contains("< no >"), "{off}");
        screen.step(1);
        let on = buffer_text(&render_screen(&screen));
        assert!(on.contains("< si >"), "{on}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn narrator_row_cycles_auto_on_off_and_saves() {
        let dir = temp_dir("narrator-row");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = GENERAL_ROW;
        screen.field = Field::Narrator;
        let auto = buffer_text(&render_screen(&screen));
        assert!(auto.contains("< automatico >"), "{auto}");
        screen.activate();
        assert_eq!(
            AppConfig::load(&dir).0.narrator,
            crate::config::Narrator::On
        );
        screen.step(1);
        let off = buffer_text(&render_screen(&screen));
        assert!(off.contains("< apagado >"), "{off}");
        screen.step(1);
        assert_eq!(
            AppConfig::load(&dir).0.narrator,
            crate::config::Narrator::Auto,
            "wraps back to automatic"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn patrol_row_toggles_and_saves() {
        let dir = temp_dir("patrol-row");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = GENERAL_ROW;
        screen.field = Field::Patrol;
        assert!(screen.config.patrol, "default on");
        screen.activate();
        assert!(!AppConfig::load(&dir).0.patrol, "off and persisted");
        screen.step(-1);
        assert!(AppConfig::load(&dir).0.patrol, "arrows toggle back");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn autoclear_rows_toggle_and_cycle_and_save() {
        let dir = temp_dir("autoclear-row");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = GENERAL_ROW;
        screen.field = Field::AutoClear;
        assert!(screen.config.autoclear, "default on");
        screen.activate();
        assert!(!AppConfig::load(&dir).0.autoclear, "off and persisted");
        screen.field = Field::AutoClearTokens;
        screen.step(1);
        assert_eq!(AppConfig::load(&dir).0.autoclear_tokens, 180_000);
        screen.step(-1);
        screen.step(-1);
        assert_eq!(AppConfig::load(&dir).0.autoclear_tokens, 100_000);
        assert_eq!(
            step_autoclear_tokens(120_000, 1),
            150_000,
            "odd value snaps"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn orchestrator_row_tab_cycles_its_four_fields() {
        let mut screen = SettingsScreen::pending(temp_dir("orch-tab"));
        screen.selected = ORCH_ROW;
        screen.field = Field::Permission;
        let mut seen = Vec::new();
        for _ in 0..4 {
            screen.toggle_field();
            seen.push(screen.field);
        }
        assert_eq!(
            seen,
            [Field::Args, Field::Agent, Field::Model, Field::Permission]
        );
    }

    #[test]
    fn tab_cycles_permission_and_args_on_launch_adapters() {
        let mut screen = SettingsScreen::pending(temp_dir("tab-launch"));
        for selected in [1, 2, 3] {
            screen.selected = selected;
            screen.field = Field::Permission;
            screen.toggle_field();
            assert_eq!(screen.field, Field::Args, "row {selected}");
            screen.toggle_field();
            assert_eq!(screen.field, Field::Permission, "row {selected}");
        }
    }

    #[test]
    fn tab_skips_adapters_without_launch_options() {
        let dir = temp_dir("tab-skip");
        let mut screen = SettingsScreen::pending(dir.clone());
        for selected in [0, 4] {
            screen.selected = selected;
            screen.field = Field::Args;
            screen.sync_field();
            assert_eq!(screen.field, Field::Permission, "row {selected}");
            let before = screen.config.clone();
            screen.toggle_field();
            assert_eq!(screen.field, Field::Permission, "Tab does nothing");
            assert!(!screen.arrows_cycle(), "row {selected}");
            screen.step(1);
            screen.activate();
            assert!(!screen.is_editing(), "Args is not editable on {selected}");
            assert_eq!(screen.config, before, "no change on row {selected}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn strata_and_opencode_rows_show_no_aplica() {
        for selected in [0, 4] {
            let screen = seeded(selected, sample_statuses());
            let text = buffer_text(&render_screen(&screen));
            assert!(text.contains("Permisos:   no aplica"), "{text}");
            assert!(text.contains("Args extra: no aplica"), "{text}");
            assert!(!text.contains("sin otros modos"), "{text}");
            assert!(!text.contains("(vacio)"), "{text}");
        }
        let claude = buffer_text(&render_screen(&seeded(1, sample_statuses())));
        assert!(!claude.contains("no aplica"), "{claude}");
    }

    #[test]
    fn saved_args_of_a_skipped_adapter_are_kept_untouched() {
        let dir = temp_dir("skip-keep");
        let mut config = AppConfig::default();
        config.set_extra_args("opencode", vec!["--old".into()]);
        config.save(&dir).unwrap();
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = 4;
        screen.field = Field::Args;
        screen.activate();
        assert!(!screen.is_editing(), "no text input on a skipped row");
        screen.edit_key(key(KeyCode::Char('x')));
        screen.edit_key(key(KeyCode::Enter));
        assert_eq!(screen.config.extra_args("opencode"), ["--old"]);
        assert_eq!(AppConfig::load(&dir).0.extra_args("opencode"), ["--old"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn selecting_a_skipped_row_moves_focus_to_a_valid_field() {
        let dir = temp_dir("skip-focus");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = 2;
        screen.field = Field::Args;
        screen.select_prev();
        screen.select_prev();
        assert_eq!(screen.selected, 0);
        assert_eq!(screen.field, Field::Permission);
        assert!(!screen.arrows_cycle());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn orchestrator_agent_change_resets_model_and_mode() {
        let dir = temp_dir("orch-agent");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = ORCH_ROW;
        screen.field = Field::Agent;
        screen.step(1); // automatic -> first known agent
        let first = AgentKind::ALL[0].id();
        assert_eq!(orch(&screen).agent, first);

        let custom = screen.config.enrage.orchestrator.as_mut().unwrap();
        custom.model = "x".into();
        custom.permission_mode = Some(PermissionMode::Yolo);

        screen.field = Field::Agent;
        screen.step(1);
        let after = orch(&screen);
        assert_ne!(after.agent, first, "agent moved on");
        assert_eq!(after.model, "", "model back to the agent default");
        assert_eq!(
            after.permission_mode, None,
            "mode back to the agent default"
        );

        let (saved, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert_eq!(saved.enrage.orchestrator, screen.config.enrage.orchestrator);
    }

    #[test]
    fn orchestrator_mode_cycles_adapter_default_then_supported_modes() {
        let dir = temp_dir("orch-mode");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = ORCH_ROW;
        screen.config.enrage.orchestrator = Some(OrchestratorConfig {
            agent: "claude-code".into(),
            ..Default::default()
        });
        screen.field = Field::Permission;
        screen.step(-1); // None wraps to the last choice
        assert_eq!(orch(&screen).permission_mode, Some(PermissionMode::Yolo));
        screen.step(1); // Yolo -> back to the adapter default
        assert_eq!(orch(&screen).permission_mode, None);
        let (saved, _) = AppConfig::load(&dir);
        assert_eq!(saved.enrage.orchestrator.unwrap().permission_mode, None);
    }

    #[test]
    fn orchestrator_model_can_be_typed_and_args_edited() {
        let dir = temp_dir("orch-text");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = ORCH_ROW;
        screen.config.enrage.orchestrator = Some(OrchestratorConfig {
            agent: "claude-code".into(),
            ..Default::default()
        });
        screen.field = Field::Model;
        screen.step(-1); // default wraps to "Otro..." -> typing
        assert!(screen.is_editing());
        for c in "mi-modelo".chars() {
            screen.edit_key(key(KeyCode::Char(c)));
        }
        screen.edit_key(key(KeyCode::Enter));
        assert_eq!(orch(&screen).model, "mi-modelo");

        screen.field = Field::Args;
        screen.activate();
        for c in "--foo  bar".chars() {
            screen.edit_key(key(KeyCode::Char(c)));
        }
        screen.edit_key(key(KeyCode::Enter));
        assert_eq!(orch(&screen).extra_args, ["--foo", "bar"]);
        let (saved, _) = AppConfig::load(&dir);
        assert_eq!(saved.enrage.orchestrator, screen.config.enrage.orchestrator);
    }

    #[test]
    fn editing_args_saves_on_enter_and_cancels_on_esc() {
        let dir = temp_dir("args");
        let mut screen = SettingsScreen::pending(dir.clone());
        screen.selected = 2;
        screen.toggle_field();
        assert_eq!(screen.field, Field::Args);
        screen.activate();
        assert!(screen.is_editing());
        for c in "--foo bar".chars() {
            screen.edit_key(key(KeyCode::Char(c)));
        }
        screen.edit_key(key(KeyCode::Enter));
        assert!(!screen.is_editing());
        assert_eq!(
            AppConfig::load(&dir).0.extra_args("codex"),
            ["--foo", "bar"]
        );

        screen.activate();
        screen.edit_key(key(KeyCode::Char('x')));
        screen.edit_key(key(KeyCode::Esc));
        assert_eq!(
            AppConfig::load(&dir).0.extra_args("codex"),
            ["--foo", "bar"]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_config_shows_notice() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(config::CONFIG_FILE), "nope").unwrap();
        let screen = SettingsScreen::pending(dir.clone());
        assert!(screen.notice.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn chat_row_cycles_its_options_and_persists_them() {
        use crate::config::{Density, HeaderStyle, SystemLines};
        let dir = temp_dir("chat-row");
        let mut screen = SettingsScreen::pending(dir.clone());
        for _ in 0..CHAT_ROW {
            screen.select_next();
        }
        assert_eq!(screen.field, Field::ChatHeaders);
        assert!(screen.arrows_cycle());
        screen.step(1);
        assert_eq!(screen.config.chat.headers, HeaderStyle::Compact);
        screen.toggle_field();
        assert_eq!(screen.field, Field::ChatDensity);
        screen.activate();
        screen.toggle_field();
        assert_eq!(screen.field, Field::ChatSystem);
        screen.step(1);
        screen.toggle_field();
        assert_eq!(screen.field, Field::ChatInputStyle);
        screen.step(1);
        screen.toggle_field();
        assert_eq!(screen.field, Field::ChatInputLines);
        screen.step(1);
        screen.step(1);
        for field in [
            Field::ChatQueueMode,
            Field::ChatQueueMax,
            Field::ChatQueueSend,
            Field::ChatQueuePanel,
        ] {
            screen.toggle_field();
            assert_eq!(screen.field, field);
            screen.step(1);
        }
        let expect = [
            Field::ChatSeparator,
            Field::ChatCodeFrames,
            Field::ChatThinking,
            Field::ChatGroupTools,
            Field::ChatFold,
            Field::ChatFooter,
        ];
        for field in expect {
            screen.toggle_field();
            assert_eq!(screen.field, field);
            screen.step(1);
        }
        let saved = AppConfig::load(&dir).0.chat;
        assert_eq!(saved.turn_separator, crate::config::TurnSeparator::Space);
        assert_eq!(saved.code_frames, crate::config::CodeFrames::Simple);
        assert_eq!(
            saved.thinking_indicator,
            crate::config::ThinkingIndicator::Static
        );
        assert!(!saved.group_tools);
        assert_eq!(saved.fold_long, 80);
        assert!(!saved.turn_footer);
        assert_eq!(saved.queue_mode, crate::queue::QueueMode::Direct);
        assert_eq!(saved.queue_max, 20);
        assert_eq!(saved.queue_send, crate::queue::QueueSend::Manual);
        assert_eq!(saved.queue_panel, crate::queue::QueuePanel::Hidden);
        screen.toggle_field();
        assert_eq!(screen.field, Field::ChatHeaders, "tab wraps");
        assert_eq!(saved.input_style, crate::config::InputStyle::Line);
        assert_eq!(saved.input_max_lines, 7);
        assert_eq!(saved.headers, HeaderStyle::Compact);
        assert_eq!(saved.density, Density::Compact);
        assert_eq!(saved.system_lines, SystemLines::Hide);
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, 40)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &screen))
            .unwrap();
        let text = buffer_text(terminal.backend().buffer());
        assert!(
            text.contains("Cabeceras")
                && text.contains("< ocultar >")
                && text.contains("Pie de turno")
                && text.contains("< 80 lineas >"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Renders at `height` rows and returns the buffer text.
    fn text_at(screen: &SettingsScreen, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), screen))
            .unwrap();
        buffer_text(terminal.backend().buffer())
    }

    /// Settings on the Chat row with `field` focused and the view following it.
    fn on_chat_with(field: Field) -> SettingsScreen {
        let mut screen = pending();
        screen.selected = CHAT_ROW;
        screen.field = field;
        screen.reveal.set(true);
        screen
    }

    #[test]
    fn chat_selected_field_is_rendered_at_15_25_and_40_rows() {
        for height in [15, 25, 40] {
            for field in CHAT_FIELDS {
                let screen = on_chat_with(field);
                let (label, _) = chat_value(&screen, field);
                let text = text_at(&screen, height);
                assert!(text.contains(label.trim()), "{field:?} at {height} rows");
            }
        }
    }

    #[test]
    fn every_chat_field_is_reachable_by_tab_at_20_rows() {
        let mut screen = pending();
        for _ in 0..CHAT_ROW {
            screen.select_next();
        }
        for _ in CHAT_FIELDS {
            let (label, _) = chat_value(&screen, screen.field);
            let text = text_at(&screen, 20);
            assert!(text.contains(label.trim()), "{:?}", screen.field);
            screen.toggle_field();
        }
        assert_eq!(screen.field, CHAT_FIELDS[0], "tab wraps");
    }

    #[test]
    fn chat_options_are_grouped_under_titles() {
        let text = text_at(&on_chat_with(Field::ChatHeaders), 40);
        for title in ["Mensajes", "Entrada", "Cola", "Respuestas"] {
            assert!(text.contains(title), "{title}");
        }
        let flat: Vec<Field> = CHAT_GROUPS
            .iter()
            .flat_map(|(_, fields)| fields.iter().copied())
            .collect();
        assert_eq!(flat, CHAT_FIELDS.to_vec(), "groups list every Chat field");
    }

    #[test]
    fn more_marks_show_where_the_list_continues() {
        // Focus on the last field: content above, the Chat hint below.
        let text = text_at(&on_chat_with(Field::ChatFooter), 15);
        assert!(text.contains(MORE_UP) && text.contains(MORE_DOWN), "{text}");
        // Nothing scrolled yet: only the lower mark.
        let text = text_at(&pending(), 15);
        assert!(
            text.contains(MORE_DOWN) && !text.contains(MORE_UP),
            "{text}"
        );
    }

    #[test]
    fn page_keys_move_the_view_but_not_the_selection() {
        let screen = on_chat_with(Field::ChatHeaders);
        let _ = text_at(&screen, 15);
        let before = screen.scroll_offset();
        screen.page(1);
        let _ = text_at(&screen, 15);
        assert!(screen.scroll_offset() > before);
        assert_eq!(screen.field, Field::ChatHeaders);
        assert_eq!(screen.selected, CHAT_ROW);
    }

    #[test]
    fn wrap_lines_splits_long_plain_lines() {
        let lines = wrap_lines(vec![Line::raw("x".repeat(25))], 10);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2].width(), 5);
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    #[test]
    fn paste_into_edited_field_is_one_line() {
        let mut screen = SettingsScreen::open(std::env::temp_dir().join("dragon-070-settings"));
        assert!(!screen.paste("x"), "nothing is being edited");
        screen.editing = Some(String::new());
        assert!(!screen.paste("--a\r\n--b"));
        assert_eq!(screen.editing.as_deref(), Some("--a --b"));
    }
}
