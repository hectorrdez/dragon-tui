//! App configuration (`config.json`): per-adapter permission mode and extra
//! launch arguments. Loading is tolerant (never panics, bad data falls back to
//! defaults) and saving is atomic (temp file + rename).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::agent::{claude_code, codex, opencode, pi, strata};

pub const CONFIG_FILE: &str = "config.json";
/// Env override of the permission mode of every adapter (tests, one-off runs).
pub const ENV_PERMISSION_MODE: &str = "DRAGON_PERMISSION_MODE";

/// Adapter ids as stored in `SessionMeta::agent`, in display order.
pub const ADAPTER_IDS: [&str; 5] = ["strata", "claude-code", "codex", "pi", "opencode"];

/// Normalized permission mode, mapped to real CLI flags per adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    AcceptEdits,
    Plan,
    /// No permission checks at all. Dangerous; the user opts in explicitly.
    Yolo,
    /// The CLI's own default (asks before acting). Also what unknown values
    /// in the file deserialize to.
    #[serde(other)]
    #[default]
    Default,
}

impl PermissionMode {
    pub const ALL: [PermissionMode; 4] = [
        PermissionMode::Default,
        PermissionMode::AcceptEdits,
        PermissionMode::Plan,
        PermissionMode::Yolo,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PermissionMode::Default => "Por defecto",
            PermissionMode::AcceptEdits => "Aceptar ediciones",
            PermissionMode::Plan => "Plan (solo lectura)",
            PermissionMode::Yolo => "YOLO",
        }
    }

    /// Parses the `DRAGON_PERMISSION_MODE` spelling.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "accept_edits" | "acceptedits" | "accept-edits" => Some(Self::AcceptEdits),
            "plan" => Some(Self::Plan),
            "yolo" => Some(Self::Yolo),
            _ => None,
        }
    }
}

/// Launch flags of `mode` for adapter `id`. `None` = mode not supported there.
pub fn permission_args(id: &str, mode: PermissionMode) -> Option<Vec<String>> {
    match id {
        "claude-code" => claude_code::permission_args(mode),
        "codex" => codex::permission_args(mode),
        "pi" => pi::permission_args(mode),
        "opencode" => opencode::permission_args(mode),
        "strata" => strata::permission_args(mode),
        _ => None,
    }
}

/// Modes the adapter supports, in cycling order. Unsupported ones are hidden.
pub fn supported_modes(id: &str) -> Vec<PermissionMode> {
    PermissionMode::ALL
        .into_iter()
        .filter(|mode| permission_args(id, *mode).is_some())
        .collect()
}

/// Adapters whose launch options (permission mode, "Args extra") reach the
/// CLI. Strata and Opencode ignore them (feature 055): their rows are hidden
/// in Ajustes and any value already in the file is left untouched.
pub const LAUNCH_OPTION_IDS: [&str; 3] = ["claude-code", "codex", "pi"];

/// True when the adapter applies the launch options (see `LAUNCH_OPTION_IDS`).
pub fn applies_launch_options(id: &str) -> bool {
    LAUNCH_OPTION_IDS.contains(&id)
}

/// Adapters whose launch can switch the Claude Code narrator plugin (feature 084).
pub fn narrator_applies(id: &str) -> bool {
    id == "claude-code"
}

/// Narrator plugin of Claude Code (feature 084). Auto leaves Claude's own
/// settings alone; On and Off force `enabledPlugins` for the plugin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Narrator {
    #[default]
    Auto,
    On,
    Off,
}

impl Narrator {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Auto, Self::On, Self::Off], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "automatico",
            Self::On => "activo",
            Self::Off => "apagado",
        }
    }
}

/// Default mode of an adapter: always the CLI's own default (asks before
/// acting). YOLO is never a shipped default; the user opts in from Ajustes.
pub fn default_mode(_id: &str) -> PermissionMode {
    PermissionMode::Default
}

/// Splits a free-text "Args extra" field into arguments (whitespace separated).
pub fn split_extra_args(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterConfig {
    /// `None` = never chosen: the adapter's default applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    pub extra_args: Vec<String>,
}

/// Agent and model of the Enrage orchestrator. Empty field = pick a default.
/// Permission mode and extra args are overrides of the adapter's own values:
/// `None` / empty = the adapter default applies.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestratorConfig {
    pub agent: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    pub extra_args: Vec<String>,
}

/// Per-launch overrides on top of the adapter config (used by the orchestrator).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOverride {
    pub permission_mode: Option<PermissionMode>,
    pub extra_args: Vec<String>,
    /// Launch without the user's hooks/MCP/skills (the orchestrator, feature 045).
    pub isolate: bool,
    /// Working directory of the launch; `None` = the adapter's default.
    pub cwd: Option<std::path::PathBuf>,
}

impl OrchestratorConfig {
    /// The orchestrator's own launch overrides.
    pub fn launch(&self) -> LaunchOverride {
        LaunchOverride {
            permission_mode: self.permission_mode,
            extra_args: self.extra_args.clone(),
            ..LaunchOverride::default()
        }
    }
}

/// `enrage` section of `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnrageConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<OrchestratorConfig>,
}

/// Header of each chat message (feature 067).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeaderStyle {
    /// Bar, icon and name.
    #[default]
    Full,
    /// Bar and icon only.
    Compact,
    /// No header row.
    None,
}

/// Spacing between chat messages (feature 067).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    /// A blank row between messages.
    #[default]
    Comfortable,
    /// Messages back to back.
    Compact,
}

/// App-generated notes in the chat (feature 067).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemLines {
    #[default]
    Show,
    Hide,
}

/// Look of the message input of every chat (feature 068).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputStyle {
    /// Bordered box titled "Mensaje" that grows with its text.
    #[default]
    Box,
    /// One row with a "> " prefix.
    Line,
}

/// Separator drawn before each user turn (feature 069).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnSeparator {
    /// A thin rule.
    #[default]
    Line,
    /// An extra blank row.
    Space,
    /// Nothing.
    None,
}

/// Look of the code blocks of the chat (feature 069).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeFrames {
    /// Box with a language header.
    #[default]
    Frame,
    /// Indented rows, as before.
    Simple,
}

/// "Thinking..." row while an answer is awaited (feature 069).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingIndicator {
    /// Moving spinner (still when motion is reduced).
    #[default]
    Animated,
    /// Fixed glyph.
    Static,
    /// No row.
    Hidden,
}

/// Longest answer (rows) before "ver mas" folds it; 0 = never (feature 069).
pub const FOLD_STEPS: [u16; 4] = [0, 20, 40, 80];

/// Bounds of `ChatConfig::input_max_lines`.
pub const INPUT_LINES_MIN: u8 = 3;
pub const INPUT_LINES_MAX: u8 = 12;
const INPUT_LINES_DEFAULT: u8 = 5;

/// `chat` section of `config.json`. Defaults are the look of the normal chat
/// before the option existed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatConfig {
    pub headers: HeaderStyle,
    pub density: Density,
    pub system_lines: SystemLines,
    pub input_style: InputStyle,
    /// Most text rows the input box grows to (3 to 12).
    pub input_max_lines: u8,
    pub turn_separator: TurnSeparator,
    pub code_frames: CodeFrames,
    pub thinking_indicator: ThinkingIndicator,
    /// Consecutive tool calls collapse into one summary row.
    pub group_tools: bool,
    /// Rows an answer may have before it is folded; 0 = never (see `FOLD_STEPS`).
    pub fold_long: u16,
    /// Model, tokens and cost under each answer, when known.
    pub turn_footer: bool,
    /// Message queue while the agent works (feature 071).
    pub queue_mode: crate::queue::QueueMode,
    /// Most messages a queue holds: 5, 10 or 20.
    pub queue_max: u8,
    pub queue_send: crate::queue::QueueSend,
    /// When the queue panel shows above the input (feature 072).
    pub queue_panel: crate::queue::QueuePanel,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            headers: HeaderStyle::default(),
            density: Density::default(),
            system_lines: SystemLines::default(),
            input_style: InputStyle::default(),
            input_max_lines: INPUT_LINES_DEFAULT,
            turn_separator: TurnSeparator::default(),
            code_frames: CodeFrames::default(),
            thinking_indicator: ThinkingIndicator::default(),
            group_tools: true,
            fold_long: 40,
            turn_footer: true,
            queue_mode: crate::queue::QueueMode::default(),
            queue_max: crate::queue::DEFAULT_MAX as u8,
            queue_send: crate::queue::QueueSend::default(),
            queue_panel: crate::queue::QueuePanel::default(),
        }
    }
}

impl ChatConfig {
    /// `queue_max` snapped to 5, 10 or 20.
    pub fn queue_cap(&self) -> usize {
        usize::from(crate::queue::snap_max(self.queue_max))
    }

    /// Moves `queue_max` by `step` through 5, 10 and 20, wrapping.
    pub fn step_queue_max(&mut self, step: isize) {
        self.queue_max = crate::queue::step_max(self.queue_max, step);
    }

    /// `input_max_lines` kept inside its bounds (a hand-edited file may not).
    pub fn max_lines(&self) -> usize {
        usize::from(self.input_max_lines.clamp(INPUT_LINES_MIN, INPUT_LINES_MAX))
    }

    /// Moves `input_max_lines` by `step`, wrapping between the bounds.
    pub fn step_max_lines(&mut self, step: isize) {
        let span = isize::from(INPUT_LINES_MAX - INPUT_LINES_MIN) + 1;
        let at = self.max_lines() as isize - isize::from(INPUT_LINES_MIN);
        self.input_max_lines = (at + step).rem_euclid(span) as u8 + INPUT_LINES_MIN;
    }
}

impl ChatConfig {
    /// Moves `fold_long` through `FOLD_STEPS` (an unknown value counts as the first).
    pub fn step_fold(&mut self, step: isize) {
        self.fold_long = cycle(&FOLD_STEPS, self.fold_long, step);
    }

    /// Fold threshold in rows, `None` when answers are never folded.
    pub fn fold_rows(&self) -> Option<usize> {
        (self.fold_long > 0).then_some(usize::from(self.fold_long))
    }
}

/// Next of `all` after `current`, `step` positions away (wrapping).
fn cycle<T: Copy + PartialEq>(all: &[T], current: T, step: isize) -> T {
    let at = all.iter().position(|v| *v == current).unwrap_or(0) as isize;
    all[(at + step).rem_euclid(all.len() as isize) as usize]
}

impl HeaderStyle {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Full, Self::Compact, Self::None], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "completa",
            Self::Compact => "compacta",
            Self::None => "ninguna",
        }
    }
}

impl Density {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Comfortable, Self::Compact], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Comfortable => "comoda",
            Self::Compact => "compacta",
        }
    }
}

impl InputStyle {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Box, Self::Line], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Box => "caja",
            Self::Line => "linea",
        }
    }
}

impl TurnSeparator {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Line, Self::Space, Self::None], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Line => "linea",
            Self::Space => "espacio",
            Self::None => "ninguno",
        }
    }
}

impl CodeFrames {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Frame, Self::Simple], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Frame => "marco",
            Self::Simple => "simple",
        }
    }
}

impl ThinkingIndicator {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Animated, Self::Static, Self::Hidden], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Animated => "animado",
            Self::Static => "estatico",
            Self::Hidden => "oculto",
        }
    }
}

/// "si" / "no" label of an on/off chat option.
pub fn yes_no(on: bool) -> &'static str {
    if on { "si" } else { "no" }
}

impl SystemLines {
    pub fn step(self, step: isize) -> Self {
        cycle(&[Self::Show, Self::Hide], self, step)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Show => "mostrar",
            Self::Hide => "ocultar",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub adapters: BTreeMap<String, AdapterConfig>,
    pub enrage: EnrageConfig,
    /// Ajustes > Interfaz > "Reducir animacion": no Enrage sweep. Default off.
    /// The env `DRAGON_REDUCED_MOTION=1` forces it on regardless of this value.
    pub reduced_motion: bool,
    /// Ajustes > Chat: how every chat (normal, orchestrator, session) is drawn.
    pub chat: ChatConfig,
    /// Ajustes > General and the chat control: the Claude Code narrator (feature 084).
    pub narrator: Narrator,
    /// Ajustes > General: periodic review round of the orchestrator (feature 086).
    /// Default on; an old config without the key keeps it on.
    pub patrol: bool,
    /// Ajustes > General: clean an agent's context by handoff when it nears the
    /// limit (feature 087). Default on; an old config without the key keeps it on.
    pub autoclear: bool,
    /// Context tokens that trigger the clean-up (feature 087).
    pub autoclear_tokens: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            adapters: BTreeMap::new(),
            enrage: EnrageConfig::default(),
            reduced_motion: false,
            chat: ChatConfig::default(),
            narrator: Narrator::default(),
            patrol: true,
            autoclear: true,
            autoclear_tokens: crate::autoclear::AUTOCLEAR_THRESHOLD,
        }
    }
}

impl AppConfig {
    /// Reads `<dir>/config.json`. Missing file = defaults; unreadable or corrupt
    /// = defaults plus a notice. Never panics.
    pub fn load(dir: &Path) -> (Self, Option<String>) {
        let path = dir.join(CONFIG_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return (Self::default(), None),
            Err(err) => {
                return (
                    Self::default(),
                    Some(format!("no se pudo leer {CONFIG_FILE}: {err}")),
                );
            }
        };
        match serde_json::from_str(&text) {
            Ok(config) => (config, None),
            Err(err) => (
                Self::default(),
                Some(format!(
                    "{CONFIG_FILE} corrupto, usando valores por defecto: {err}"
                )),
            ),
        }
    }

    /// Writes the config atomically: temp file in the same dir, then rename.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{CONFIG_FILE}.tmp"));
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        fs::write(&tmp, json)?;
        fs::rename(&tmp, dir.join(CONFIG_FILE)).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    /// Stored mode if it is still supported, else the adapter default.
    pub fn mode(&self, id: &str) -> PermissionMode {
        self.adapters
            .get(id)
            .and_then(|entry| entry.permission_mode)
            .filter(|mode| permission_args(id, *mode).is_some())
            .unwrap_or_else(|| default_mode(id))
    }

    pub fn extra_args(&self, id: &str) -> Vec<String> {
        self.adapters
            .get(id)
            .map(|entry| entry.extra_args.clone())
            .unwrap_or_default()
    }

    pub fn set_mode(&mut self, id: &str, mode: PermissionMode) {
        self.adapters
            .entry(id.to_string())
            .or_default()
            .permission_mode = Some(mode);
    }

    pub fn set_extra_args(&mut self, id: &str, args: Vec<String>) {
        self.adapters.entry(id.to_string()).or_default().extra_args = args;
    }

    /// Mode of a launch: env override first, then the launch override's mode
    /// (ignored as Default when the adapter does not support it), then the
    /// adapter's own stored mode.
    pub fn effective_mode_for(
        &self,
        id: &str,
        over: Option<&str>,
        launch: Option<&LaunchOverride>,
    ) -> PermissionMode {
        let supported = |mode: PermissionMode| permission_args(id, mode).is_some();
        if let Some(mode) = over.and_then(PermissionMode::parse) {
            return if supported(mode) {
                mode
            } else {
                PermissionMode::Default
            };
        }
        match launch.and_then(|l| l.permission_mode) {
            Some(mode) if supported(mode) => mode,
            Some(_) => PermissionMode::Default,
            None => self.mode(id),
        }
    }

    /// Full launch flags for `id` with the env override and a launch override.
    /// The launch override's extra args replace the adapter's when non-empty.
    pub fn launch_args_for(
        &self,
        id: &str,
        over: Option<&str>,
        launch: Option<&LaunchOverride>,
    ) -> Vec<String> {
        let mode = self.effective_mode_for(id, over, launch);
        let mut args = permission_args(id, mode).unwrap_or_default();
        match launch {
            Some(l) if !l.extra_args.is_empty() => args.extend(l.extra_args.clone()),
            _ => args.extend(self.extra_args(id)),
        }
        args
    }

    /// True when the adapter would run without permission checks.
    pub fn is_yolo(&self, id: &str) -> bool {
        self.is_yolo_for(id, None)
    }

    /// True when a launch with `launch` would run without permission checks.
    pub fn is_yolo_for(&self, id: &str, launch: Option<&LaunchOverride>) -> bool {
        let over = std::env::var(ENV_PERMISSION_MODE).ok();
        self.effective_mode_for(id, over.as_deref(), launch) == PermissionMode::Yolo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("dragon-cfg-{tag}-{nanos}"))
    }

    #[test]
    fn serde_round_trip_and_persistence() {
        let dir = temp_dir("rt");
        let mut config = AppConfig::default();
        config.set_mode("claude-code", PermissionMode::Plan);
        config.set_extra_args("claude-code", vec!["--foo".into()]);
        config.save(&dir).unwrap();
        let (loaded, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert_eq!(loaded, config);
        assert!(!dir.join("config.json.tmp").exists(), "temp renamed away");
        // Overwriting works too.
        config.set_mode("claude-code", PermissionMode::Yolo);
        config.save(&dir).unwrap();
        assert_eq!(
            AppConfig::load(&dir).0.mode("claude-code"),
            PermissionMode::Yolo
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_file_gives_defaults_without_notice() {
        let (config, notice) = AppConfig::load(&temp_dir("none"));
        assert_eq!(config, AppConfig::default());
        assert_eq!(notice, None);
    }

    #[test]
    fn corrupt_json_gives_defaults_and_notice() {
        let dir = temp_dir("bad");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CONFIG_FILE), "{ not json").unwrap();
        let (config, notice) = AppConfig::load(&dir);
        assert_eq!(config, AppConfig::default());
        assert!(notice.unwrap().contains("corrupto"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_fields_and_unknown_mode_fall_back() {
        let dir = temp_dir("partial");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(CONFIG_FILE),
            r#"{"adapters":{"codex":{"extra_args":["-x"]},"claude-code":{"permission_mode":"bogus"}}}"#,
        )
        .unwrap();
        let (config, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert_eq!(
            config.mode("codex"),
            PermissionMode::Default,
            "absent = default"
        );
        assert_eq!(config.extra_args("codex"), ["-x"]);
        assert_eq!(config.mode("claude-code"), PermissionMode::Default);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn enrage_orchestrator_is_optional_and_round_trips() {
        let dir = temp_dir("orch");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CONFIG_FILE), r#"{"adapters":{}}"#).unwrap();
        let (config, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert_eq!(config.enrage.orchestrator, None);
        fs::write(
            dir.join(CONFIG_FILE),
            r#"{"enrage":{"orchestrator":{"agent":"codex"}}}"#,
        )
        .unwrap();
        let orch = AppConfig::load(&dir).0.enrage.orchestrator.unwrap();
        assert_eq!((orch.agent.as_str(), orch.model.as_str()), ("codex", ""));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn defaults_are_safe_for_every_adapter() {
        let config = AppConfig::default();
        for id in ADAPTER_IDS {
            assert_eq!(config.mode(id), PermissionMode::Default, "{id}");
            assert_eq!(default_mode(id), PermissionMode::Default, "{id}");
        }
    }

    #[test]
    fn unsupported_modes_are_hidden_and_stored_ones_ignored() {
        assert_eq!(supported_modes("pi"), [PermissionMode::Default]);
        assert_eq!(supported_modes("strata"), [PermissionMode::Default]);
        assert_eq!(supported_modes("claude-code").len(), 4);
        let mut config = AppConfig::default();
        config.set_mode("pi", PermissionMode::Plan);
        assert_eq!(config.mode("pi"), PermissionMode::Default);
    }

    #[test]
    fn launch_options_apply_only_where_they_reach_the_cli() {
        for id in ADAPTER_IDS {
            let expected = !matches!(id, "strata" | "opencode");
            assert_eq!(applies_launch_options(id), expected, "{id}");
        }
        assert!(!applies_launch_options("unknown"));
    }

    #[test]
    fn launch_args_combine_permission_and_extra() {
        let mut config = AppConfig::default();
        config.set_mode("claude-code", PermissionMode::Yolo);
        config.set_extra_args("claude-code", split_extra_args("--add-dir  ../x"));
        assert_eq!(
            config.launch_args_for("claude-code", None, None),
            ["--dangerously-skip-permissions", "--add-dir", "../x"]
        );
    }

    #[test]
    fn env_override_wins_when_supported() {
        let mut config = AppConfig::default();
        config.set_mode("claude-code", PermissionMode::Yolo);
        assert_eq!(
            config.launch_args_for("claude-code", Some("plan"), None),
            ["--permission-mode", "plan"]
        );
        assert!(config.launch_args_for("pi", Some("yolo"), None).is_empty());
        assert_eq!(
            config.effective_mode_for("claude-code", Some("nonsense"), None),
            PermissionMode::Yolo
        );
    }

    #[test]
    fn orchestrator_overrides_are_optional_and_tolerant() {
        let dir = temp_dir("orch-tol");
        fs::create_dir_all(&dir).unwrap();
        // 041-era file: only agent/model, no overrides.
        fs::write(
            dir.join(CONFIG_FILE),
            r#"{"enrage":{"orchestrator":{"agent":"codex","model":"gpt-5.5"}}}"#,
        )
        .unwrap();
        let (config, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        let orch = config.enrage.orchestrator.clone().unwrap();
        assert_eq!(orch.permission_mode, None);
        assert!(orch.extra_args.is_empty());
        // Unknown mode name falls back to Default, not to an error.
        fs::write(
            dir.join(CONFIG_FILE),
            r#"{"enrage":{"orchestrator":{"agent":"codex","permission_mode":"bogus","extra_args":["-x"]}}}"#,
        )
        .unwrap();
        let orch = AppConfig::load(&dir).0.enrage.orchestrator.unwrap();
        assert_eq!(orch.permission_mode, Some(PermissionMode::Default));
        assert_eq!(orch.extra_args, ["-x"]);
        // Round trip keeps the overrides.
        let mut config = AppConfig::default();
        config.enrage.orchestrator = Some(OrchestratorConfig {
            agent: "claude-code".into(),
            model: "opus".into(),
            permission_mode: Some(PermissionMode::Yolo),
            extra_args: vec!["--add-dir".into(), "../x".into()],
        });
        config.save(&dir).unwrap();
        assert_eq!(AppConfig::load(&dir).0, config);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reduced_motion_defaults_off_and_round_trips() {
        let dir = temp_dir("reduced");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CONFIG_FILE), r#"{"adapters":{}}"#).unwrap();
        let (config, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert!(!config.reduced_motion, "absent = off");
        let mut config = AppConfig {
            reduced_motion: true,
            ..AppConfig::default()
        };
        config.save(&dir).unwrap();
        let text = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(text.contains("\"reduced_motion\": true"), "{text}");
        assert!(AppConfig::load(&dir).0.reduced_motion);
        config.reduced_motion = false;
        config.save(&dir).unwrap();
        assert_eq!(AppConfig::load(&dir).0, config);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn launch_override_wins_over_adapter_and_env_wins_over_both() {
        let mut config = AppConfig::default();
        config.set_mode("claude-code", PermissionMode::Plan);
        config.set_extra_args("claude-code", vec!["--a".into()]);
        let launch = LaunchOverride {
            permission_mode: Some(PermissionMode::Yolo),
            extra_args: vec!["--b".into()],
            ..LaunchOverride::default()
        };
        assert_eq!(
            config.launch_args_for("claude-code", None, Some(&launch)),
            ["--dangerously-skip-permissions", "--b"]
        );
        // Empty override fields fall back to the adapter defaults.
        let partial = LaunchOverride::default();
        assert_eq!(
            config.launch_args_for("claude-code", None, Some(&partial)),
            ["--permission-mode", "plan", "--a"]
        );
        // The env variable still wins.
        assert_eq!(
            config.launch_args_for("claude-code", Some("accept_edits"), Some(&launch)),
            ["--permission-mode", "acceptEdits", "--b"]
        );
    }

    #[test]
    fn unsupported_launch_mode_is_ignored_as_default() {
        let config = AppConfig::default();
        let plan = LaunchOverride {
            permission_mode: Some(PermissionMode::Plan),
            extra_args: Vec::new(),
            ..LaunchOverride::default()
        };
        assert!(config.launch_args_for("pi", None, Some(&plan)).is_empty());
        assert_eq!(
            config.effective_mode_for("pi", None, Some(&plan)),
            PermissionMode::Default
        );
        assert!(!config.is_yolo_for("pi", None));
        let yolo = LaunchOverride {
            permission_mode: Some(PermissionMode::Yolo),
            extra_args: Vec::new(),
            ..LaunchOverride::default()
        };
        assert!(config.is_yolo_for("claude-code", Some(&yolo)));
    }

    #[test]
    fn chat_config_defaults_round_trip_and_old_files_load() {
        let dir = temp_dir("chat-cfg");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(CONFIG_FILE), r#"{"reduced_motion": true}"#).unwrap();
        let (old, notice) = AppConfig::load(&dir);
        assert!(notice.is_none());
        assert_eq!(old.chat, ChatConfig::default(), "absent key = defaults");
        assert!(old.reduced_motion);
        let config = AppConfig {
            chat: ChatConfig {
                headers: HeaderStyle::Compact,
                density: Density::Compact,
                system_lines: SystemLines::Hide,
                input_style: InputStyle::Line,
                input_max_lines: 9,
                turn_separator: TurnSeparator::Space,
                code_frames: CodeFrames::Simple,
                thinking_indicator: ThinkingIndicator::Hidden,
                group_tools: false,
                fold_long: 80,
                turn_footer: false,
                queue_mode: crate::queue::QueueMode::Direct,
                queue_max: 20,
                queue_send: crate::queue::QueueSend::Manual,
                queue_panel: crate::queue::QueuePanel::Hidden,
            },
            ..AppConfig::default()
        };
        config.save(&dir).unwrap();
        let text = std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(text.contains("\"headers\": \"compact\""), "{text}");
        assert_eq!(AppConfig::load(&dir).0.chat, config.chat);
        std::fs::write(dir.join(CONFIG_FILE), r#"{"chat": {"density": "compact"}}"#).unwrap();
        let partial = AppConfig::load(&dir).0.chat;
        assert_eq!(partial.density, Density::Compact);
        assert_eq!(partial.headers, HeaderStyle::Full);
        assert_eq!(partial.input_style, InputStyle::Box, "068 keys default");
        assert_eq!(partial.input_max_lines, 5);
        assert_eq!(
            partial.turn_separator,
            TurnSeparator::Line,
            "069 keys default"
        );
        assert_eq!(partial.code_frames, CodeFrames::Frame);
        assert_eq!(partial.thinking_indicator, ThinkingIndicator::Animated);
        assert!(partial.group_tools && partial.turn_footer);
        assert_eq!(partial.fold_long, 40);
        assert_eq!(
            partial.queue_mode,
            crate::queue::QueueMode::Queue,
            "071 keys"
        );
        assert_eq!(partial.queue_cap(), 10);
        assert_eq!(partial.queue_send, crate::queue::QueueSend::Automatic);
        std::fs::write(dir.join(CONFIG_FILE), r#"{"chat": {"queue_max": 7}}"#).unwrap();
        assert_eq!(AppConfig::load(&dir).0.chat.queue_cap(), 10, "snapped");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn narrator_defaults_to_auto_and_round_trips() {
        let dir = temp_dir("narrator");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(CONFIG_FILE), r#"{"reduced_motion": true}"#).unwrap();
        let (old, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert_eq!(old.narrator, Narrator::Auto, "absent key = automatic");
        let config = AppConfig {
            narrator: Narrator::Off,
            ..AppConfig::default()
        };
        config.save(&dir).unwrap();
        let text = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(text.contains("\"narrator\": \"off\""), "{text}");
        assert_eq!(AppConfig::load(&dir).0.narrator, Narrator::Off);
        fs::write(dir.join(CONFIG_FILE), r#"{"narrator": "bogus"}"#).unwrap();
        assert_eq!(AppConfig::load(&dir).0.narrator, Narrator::Auto, "tolerant");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn autoclear_defaults_and_round_trips() {
        let dir = temp_dir("autoclear");
        fs::create_dir_all(&dir).unwrap();
        let d = AppConfig::default();
        assert!(d.autoclear, "default on");
        assert_eq!(d.autoclear_tokens, 150_000);
        fs::write(dir.join(CONFIG_FILE), r#"{"patrol": false}"#).unwrap();
        let (old, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert!(old.autoclear, "old config without the keys keeps it on");
        assert_eq!(old.autoclear_tokens, 150_000);
        let config = AppConfig {
            autoclear: false,
            autoclear_tokens: 100_000,
            ..AppConfig::default()
        };
        config.save(&dir).unwrap();
        let back = AppConfig::load(&dir).0;
        assert!(!back.autoclear);
        assert_eq!(back.autoclear_tokens, 100_000);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn patrol_defaults_on_and_round_trips() {
        let dir = temp_dir("patrol");
        fs::create_dir_all(&dir).unwrap();
        assert!(AppConfig::default().patrol, "default on");
        fs::write(dir.join(CONFIG_FILE), r#"{"reduced_motion": true}"#).unwrap();
        let (old, notice) = AppConfig::load(&dir);
        assert_eq!(notice, None);
        assert!(old.patrol, "old config without the key keeps it on");
        let config = AppConfig {
            patrol: false,
            ..AppConfig::default()
        };
        config.save(&dir).unwrap();
        let text = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(text.contains("\"patrol\": false"), "{text}");
        assert!(!AppConfig::load(&dir).0.patrol);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn narrator_cycles_auto_on_off_and_applies_to_claude_only() {
        assert_eq!(Narrator::Auto.step(1), Narrator::On);
        assert_eq!(Narrator::On.step(1), Narrator::Off);
        assert_eq!(Narrator::Off.step(1), Narrator::Auto);
        assert_eq!(Narrator::Auto.step(-1), Narrator::Off);
        for id in ADAPTER_IDS {
            assert_eq!(narrator_applies(id), id == "claude-code", "{id}");
        }
    }

    #[test]
    fn polish_options_cycle_and_wrap() {
        let mut chat = ChatConfig::default();
        assert_eq!(chat.fold_rows(), Some(40));
        chat.step_fold(1);
        assert_eq!(chat.fold_long, 80);
        chat.step_fold(1);
        assert_eq!(chat.fold_long, 0);
        assert_eq!(chat.fold_rows(), None, "0 = never");
        chat.step_fold(-1);
        assert_eq!(chat.fold_long, 80);
        chat.fold_long = 33;
        chat.step_fold(1);
        assert_eq!(chat.fold_long, 20, "unknown value restarts the cycle");
        assert_eq!(TurnSeparator::None.step(1), TurnSeparator::Line);
        assert_eq!(TurnSeparator::Line.step(-1), TurnSeparator::None);
        assert_eq!(CodeFrames::Frame.step(1), CodeFrames::Simple);
        assert_eq!(CodeFrames::Simple.step(1), CodeFrames::Frame);
        assert_eq!(
            ThinkingIndicator::Hidden.step(1),
            ThinkingIndicator::Animated
        );
        assert_eq!(yes_no(true), "si");
        assert_eq!(yes_no(false), "no");
    }

    #[test]
    fn queue_max_steps_through_5_10_20() {
        let mut chat = ChatConfig::default();
        assert_eq!(chat.queue_max, 10);
        chat.step_queue_max(1);
        assert_eq!(chat.queue_max, 20);
        chat.step_queue_max(1);
        assert_eq!(chat.queue_max, 5);
        chat.step_queue_max(-1);
        assert_eq!(chat.queue_cap(), 20);
    }

    #[test]
    fn chat_options_cycle_and_wrap() {
        assert_eq!(HeaderStyle::Full.step(1), HeaderStyle::Compact);
        assert_eq!(HeaderStyle::Full.step(-1), HeaderStyle::None);
        assert_eq!(Density::Compact.step(1), Density::Comfortable);
        assert_eq!(SystemLines::Show.step(1), SystemLines::Hide);
        assert_eq!(SystemLines::Hide.step(1), SystemLines::Show);
        assert_eq!(InputStyle::Box.step(1), InputStyle::Line);
        assert_eq!(InputStyle::Box.step(-1), InputStyle::Line);
    }

    #[test]
    fn input_max_lines_steps_within_three_and_twelve_and_wraps() {
        let mut chat = ChatConfig::default();
        assert_eq!(chat.input_max_lines, 5);
        chat.step_max_lines(1);
        assert_eq!(chat.input_max_lines, 6);
        for _ in 0..6 {
            chat.step_max_lines(1);
        }
        assert_eq!(chat.input_max_lines, 12);
        chat.step_max_lines(1);
        assert_eq!(chat.input_max_lines, 3, "wraps to the minimum");
        chat.step_max_lines(-1);
        assert_eq!(chat.input_max_lines, 12);
    }
}
