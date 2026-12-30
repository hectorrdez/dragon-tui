use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use super::adapter::{AgentAdapter, EventStream, TURN_BUSY};
use super::event::{AgentEvent, questions_from_args};
use crate::config::{AppConfig, Narrator, PermissionMode};

const CLAUDE_BIN: &str = "claude";
/// Claude Code plugin that narrates by voice (feature 084). Its name is the
/// key of `enabledPlugins` in Claude's settings.
pub const NARRATOR_PLUGIN: &str = "narrator@better-claude";

/// `--settings` JSON that forces the narrator plugin on or off. `None` = Auto,
/// which adds nothing so Claude's own settings decide.
pub fn narrator_settings(state: Narrator) -> Option<Value> {
    let on = match state {
        Narrator::Auto => return None,
        Narrator::On => true,
        Narrator::Off => false,
    };
    Some(json!({ "enabledPlugins": { (NARRATOR_PLUGIN): on } }))
}

/// Flags that set the narrator for one launch: `--settings <file>` written
/// into `dir` (a file, not inline JSON: quotes do not survive `.cmd` shims on
/// Windows). Empty for Auto. The file is replaced atomically each time.
pub fn narrator_args(dir: &Path, state: Narrator) -> io::Result<Vec<String>> {
    let Some(json) = narrator_settings(state) else {
        return Ok(Vec::new());
    };
    let name = if state == Narrator::On { "on" } else { "off" };
    let path = dir.join(format!("claude-narrator-{name}.json"));
    let tmp = path.with_extension("json.tmp");
    fs::create_dir_all(dir)?;
    fs::write(&tmp, json.to_string())?;
    fs::rename(&tmp, &path)?;
    Ok(vec![
        "--settings".to_string(),
        path.to_string_lossy().into_owned(),
    ])
}

/// Drives the Claude Code CLI in headless mode (`claude -p --output-format stream-json`).
///
/// `start` returns the event stream. Each `send` spawns one CLI turn whose stdout
/// lines are mapped to `AgentEvent`s and pushed into that stream. The session id
/// reported by the CLI is kept so later turns can pass `--resume`.
pub struct ClaudeCodeAdapter {
    program: String,
    cwd: Option<PathBuf>,
    model: Option<String>,
    session_id: Arc<Mutex<Option<String>>>,
    tx: Option<mpsc::UnboundedSender<AgentEvent>>,
    child: Option<Child>,
    extra_args: Vec<String>,
    /// Directory of `config.json`; read every turn for the narrator (feature 084).
    config_dir: Option<PathBuf>,
}

/// Permission flags of `mode` (`claude --help`). `None` = unsupported.
pub fn permission_args(mode: PermissionMode) -> Option<Vec<String>> {
    let args: &[&str] = match mode {
        PermissionMode::Default => &[],
        PermissionMode::AcceptEdits => &["--permission-mode", "acceptEdits"],
        PermissionMode::Plan => &["--permission-mode", "plan"],
        PermissionMode::Yolo => &["--dangerously-skip-permissions"],
    };
    Some(args.iter().map(|a| a.to_string()).collect())
}

/// Arguments of one headless turn. Empty `model` keeps the CLI default.
/// `extra` (permission flags + user args) goes last.
pub fn turn_args(
    message: &str,
    resume: Option<&str>,
    model: Option<&str>,
    extra: &[String],
) -> Vec<String> {
    let mut args: Vec<String> = ["-p", message, "--output-format", "stream-json", "--verbose"]
        .map(str::to_string)
        .to_vec();
    if let Some(model) = model {
        args.extend(["--model".to_string(), model.to_string()]);
    }
    if let Some(id) = resume {
        args.extend(["--resume".to_string(), id.to_string()]);
    }
    args.extend(extra.iter().cloned());
    args
}

/// Flags that keep a launch free of the user's own hooks, MCP servers and
/// skills (feature 045): no settings source (hooks live there), only MCP
/// servers named by `--mcp-config` (none), no slash commands/skills. `--bare`
/// is NOT used: it also drops OAuth/keychain login. The `=` form keeps the
/// empty value alive through `.cmd` shims. Verified with `--resume` on the
/// installed CLI. Additive: callers put them before the user's extra args.
pub fn isolation_args() -> Vec<String> {
    [
        "--setting-sources=",
        "--strict-mcp-config",
        "--disable-slash-commands",
    ]
    .map(str::to_string)
    .to_vec()
}

impl ClaudeCodeAdapter {
    pub fn new(cwd: Option<PathBuf>, session_id: Option<String>) -> Self {
        Self {
            program: CLAUDE_BIN.to_string(),
            cwd,
            model: None,
            session_id: Arc::new(Mutex::new(session_id)),
            tx: None,
            child: None,
            extra_args: Vec::new(),
            config_dir: None,
        }
    }

    /// Permission flags and user args appended to every turn.
    pub fn with_extra_args(mut self, extra: Vec<String>) -> Self {
        self.extra_args = extra;
        self
    }

    /// Where `config.json` lives. The narrator setting is read on every turn,
    /// so a change applies to the live session as well as to new ones.
    pub fn with_config_dir(mut self, dir: PathBuf) -> Self {
        self.config_dir = Some(dir);
        self
    }

    /// Narrator flags of this turn (empty without a config dir or in Auto).
    fn narrator_flags(&self) -> Result<Vec<String>, String> {
        let Some(dir) = &self.config_dir else {
            return Ok(Vec::new());
        };
        let state = AppConfig::load(dir).0.narrator;
        narrator_args(dir, state)
            .map_err(|e| format!("no se pudo escribir el ajuste del narrador: {e}"))
    }

    /// Uses a specific executable (e.g. a resolved `claude.cmd` shim).
    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    /// Model alias or id passed as `--model`. Blank keeps the CLI default.
    pub fn with_model(mut self, model: impl AsRef<str>) -> Self {
        let model = model.as_ref().trim();
        self.model = (!model.is_empty()).then(|| model.to_string());
        self
    }

    /// Session id captured from the last init/result message, if any.
    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().ok().and_then(|id| id.clone())
    }
}

#[async_trait]
impl AgentAdapter for ClaudeCodeAdapter {
    async fn start(&mut self) -> Result<EventStream, String> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.tx = Some(tx);
        let stream = stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        });
        Ok(Box::pin(stream))
    }

    async fn send(&mut self, message: String) -> Result<(), String> {
        let tx = self
            .tx
            .clone()
            .ok_or_else(|| "start() must be called before send()".to_string())?;

        if let Some(child) = self.child.as_mut() {
            let still_running = child
                .try_wait()
                .map_err(|e| format!("failed to poll claude: {e}"))?
                .is_none();
            if still_running {
                return Err(TURN_BUSY.to_string());
            }
        }

        let session = self.session_id();
        let mut extra = self.narrator_flags()?;
        extra.extend(self.extra_args.iter().cloned());
        let args = turn_args(&message, session.as_deref(), self.model.as_deref(), &extra);
        let mut cmd = Command::new(&self.program);
        cmd.args(args);
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn claude: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "claude stdout was not captured".to_string())?;

        let session = Arc::clone(&self.session_id);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut mapper = StreamMapper::default();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(id) = session_id_of(&line)
                    && let Ok(mut slot) = session.lock()
                {
                    *slot = Some(id);
                }
                for event in mapper.map_line(&line) {
                    if tx.send(event).is_err() {
                        return;
                    }
                }
            }
        });

        self.child = Some(child);
        Ok(())
    }

    async fn stop(&mut self) -> Result<(), String> {
        if let Some(mut child) = self.child.take() {
            child
                .kill()
                .await
                .map_err(|e| format!("failed to stop claude: {e}"))?;
        }
        Ok(())
    }

    /// One CLI process per turn: busy while it runs.
    fn is_busy(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }
}

/// Turns the stream-json lines of one CLI turn into events. Keep one mapper per stream:
/// it remembers which assistant messages already reported usage.
///
/// Usage accounting (a single source per turn):
/// - Verbose stream-json repeats an assistant message (same `message.id`) on every
///   content block, each line carrying the same usage. Usage is tracked per message id
///   as the largest value seen, and only the growth is emitted: repeats add nothing,
///   and a later larger value (streaming output tokens) adds just the difference.
/// - The final `result` line carries the turn total. Its tokens are used only when no
///   assistant line reported usage, so they never double count the per-message values.
///   Its `total_cost_usd` is always reported (a usage event without tokens when needed).
/// - Input tokens are the real input only. Cache read and cache creation tokens are
///   reported in their own fields.
#[derive(Default)]
pub struct StreamMapper {
    /// Largest usage seen so far, per assistant `message.id`.
    per_message: HashMap<String, Totals>,
    saw_message_usage: bool,
    /// Ids of the tool_use blocks that spawned a subagent and have not ended yet.
    open_subagents: std::collections::HashSet<String>,
    /// Model of the latest assistant message of the main conversation.
    main_model: Option<String>,
}

impl StreamMapper {
    /// Maps one stream-json line to zero or more events. Malformed or unknown lines yield nothing.
    pub fn map_line(&mut self, line: &str) -> Vec<AgentEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match str_field(&value, "type") {
            Some("assistant") => {
                let mut events = map_assistant(&value);
                for event in &events {
                    if let AgentEvent::SubagentSpawn { id, .. } = event {
                        self.open_subagents.insert(id.clone());
                    }
                }
                let message = value.get("message").unwrap_or(&Value::Null);
                // Lines of a subagent carry the tool_use id that spawned it.
                let sidechain = str_field(&value, "parent_tool_use_id").is_some();
                if !sidechain && let Some(model) = str_field(message, "model") {
                    self.main_model = Some(model.to_string());
                }
                events.extend(self.message_usage(message).map(|mut event| {
                    if let AgentEvent::Usage { off_context, .. } = &mut event {
                        *off_context = sidechain;
                    }
                    event
                }));
                events
            }
            Some("user") => {
                let mut events = Vec::new();
                for event in map_user(&value) {
                    let end = match &event {
                        AgentEvent::ToolResult { id, .. } if self.open_subagents.remove(id) => {
                            Some(AgentEvent::SubagentEnd { id: id.clone() })
                        }
                        _ => None,
                    };
                    events.push(event);
                    events.extend(end);
                }
                events
            }
            Some("result") => {
                let mut events = self.result_usage(&value);
                events.extend(
                    context_window(&value, self.main_model.as_deref()).map(|window| {
                        AgentEvent::Context {
                            tokens: None,
                            window: Some(window),
                        }
                    }),
                );
                events
            }
            // Plan limits of the account; feeds the usage bar even for isolated sessions.
            Some("rate_limit_event") => {
                crate::usage::record_claude_rate_limit(&value);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Usage growth for an assistant message. Lines without a message id cannot be
    /// deduplicated, so their usage is reported as-is.
    fn message_usage(&mut self, message: &Value) -> Option<AgentEvent> {
        let totals = usage_totals(message.get("usage"))?;
        self.saw_message_usage = true;
        let Some(id) = str_field(message, "id") else {
            return Some(usage_event(totals, None));
        };
        let seen = self.per_message.entry(id.to_string()).or_default();
        let delta = totals.growth_since(*seen);
        *seen = seen.max_with(totals);
        (delta != Totals::default()).then(|| usage_event(delta, None))
    }

    /// The turn total: tokens only when no assistant message carried usage, and the
    /// cost whenever the result reports one.
    fn result_usage(&self, value: &Value) -> Vec<AgentEvent> {
        let cost = value.get("total_cost_usd").and_then(Value::as_f64);
        let tokens = if self.saw_message_usage {
            None
        } else {
            usage_totals(value.get("usage"))
        };
        if tokens.is_none() && cost.is_none() {
            return Vec::new();
        }
        let mut event = usage_event(tokens.unwrap_or_default(), cost);
        // A turn total is not the size of any prompt.
        if let AgentEvent::Usage { off_context, .. } = &mut event {
            *off_context = true;
        }
        vec![event]
    }
}

/// `contextWindow` of the main model in a `result` line. With several models
/// (subagents) only the entry matching `model` counts.
fn context_window(value: &Value, model: Option<&str>) -> Option<u64> {
    let models = value
        .get("modelUsage")
        .or_else(|| value.get("model_usage_since_last_result"))?
        .as_object()?;
    let entry = models
        .iter()
        .find(|(key, entry)| {
            model
                .is_some_and(|m| key.as_str() == m || str_field(entry, "canonicalModel") == Some(m))
        })
        .map(|(_, entry)| entry)
        .or_else(|| {
            (models.len() == 1)
                .then(|| models.values().next())
                .flatten()
        })?;
    entry.get("contextWindow").and_then(Value::as_u64)
}

/// Returns the session id carried by a `system/init` or `result` line.
pub fn session_id_of(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    let carries_session = match str_field(&value, "type")? {
        "result" => true,
        "system" => str_field(&value, "subtype") == Some("init"),
        _ => false,
    };
    if !carries_session {
        return None;
    }
    str_field(&value, "session_id").map(str::to_string)
}

fn map_assistant(value: &Value) -> Vec<AgentEvent> {
    let message = value.get("message").unwrap_or(&Value::Null);
    let mut events = Vec::new();
    for block in content_blocks(message) {
        match str_field(block, "type") {
            Some("text") => {
                if let Some(text) = str_field(block, "text") {
                    events.push(AgentEvent::Text(text.to_string()));
                }
            }
            Some("thinking") => {
                // Redacted reasoning arrives as an empty `thinking` plus a signature.
                if let Some(thinking) =
                    str_field(block, "thinking").filter(|text| !text.trim().is_empty())
                {
                    events.push(AgentEvent::Thinking(thinking.to_string()));
                }
            }
            Some("tool_use") => {
                let id = str_field(block, "id").unwrap_or_default().to_string();
                let name = str_field(block, "name").unwrap_or_default().to_string();
                let args = block
                    .get("input")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                if is_subagent_tool(&name) {
                    let subagent = args
                        .get("subagent_type")
                        .and_then(Value::as_str)
                        .unwrap_or(&name)
                        .to_string();
                    events.push(AgentEvent::ToolCall {
                        id: id.clone(),
                        name,
                        args,
                    });
                    events.push(AgentEvent::SubagentSpawn {
                        id,
                        parent_id: None,
                        name: subagent,
                    });
                } else if name == "AskUserQuestion" {
                    let questions = questions_from_args(&id, &args);
                    events.push(AgentEvent::ToolCall { id, name, args });
                    events.extend(questions);
                } else {
                    events.push(AgentEvent::ToolCall { id, name, args });
                }
            }
            _ => {}
        }
    }
    events
}

fn map_user(value: &Value) -> Vec<AgentEvent> {
    let message = value.get("message").unwrap_or(&Value::Null);
    content_blocks(message)
        .iter()
        .filter(|block| str_field(block, "type") == Some("tool_result"))
        .map(|block| AgentEvent::ToolResult {
            id: str_field(block, "tool_use_id")
                .unwrap_or_default()
                .to_string(),
            output: tool_result_text(block.get("content")),
            is_error: block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
        .collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Totals {
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
}

impl Totals {
    /// Field-wise largest of the two.
    fn max_with(self, other: Totals) -> Totals {
        Totals {
            input: self.input.max(other.input),
            output: self.output.max(other.output),
            cache_read: self.cache_read.max(other.cache_read),
            cache_creation: self.cache_creation.max(other.cache_creation),
        }
    }

    /// Field-wise growth of `self` over `seen`, never negative.
    fn growth_since(self, seen: Totals) -> Totals {
        Totals {
            input: self.input.saturating_sub(seen.input),
            output: self.output.saturating_sub(seen.output),
            cache_read: self.cache_read.saturating_sub(seen.cache_read),
            cache_creation: self.cache_creation.saturating_sub(seen.cache_creation),
        }
    }
}

/// Reads a `usage` object. Input stays the real input; cache tokens are kept apart.
fn usage_totals(usage: Option<&Value>) -> Option<Totals> {
    let usage = usage?;
    let field = |key: &str| usage.get(key).and_then(Value::as_u64);
    let input = field("input_tokens");
    let output = field("output_tokens");
    input.or(output)?;
    Some(Totals {
        input: input.unwrap_or(0),
        output: output.unwrap_or(0),
        cache_read: field("cache_read_input_tokens").unwrap_or(0),
        cache_creation: field("cache_creation_input_tokens").unwrap_or(0),
    })
}

fn usage_event(totals: Totals, cost_usd: Option<f64>) -> AgentEvent {
    AgentEvent::Usage {
        input_tokens: totals.input,
        output_tokens: totals.output,
        cache_read_tokens: totals.cache_read,
        cache_creation_tokens: totals.cache_creation,
        cost_usd,
        off_context: false,
    }
}

fn is_subagent_tool(name: &str) -> bool {
    matches!(name, "Task" | "Agent")
}

fn content_blocks(message: &Value) -> &[Value] {
    message
        .get("content")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Tool results carry either a plain string or an array of `{type, text}` blocks.
fn tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| str_field(item, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_args_without_model_or_session_keep_cli_default() {
        assert_eq!(
            turn_args("hola", None, None, &[]),
            ["-p", "hola", "--output-format", "stream-json", "--verbose"]
        );
    }

    #[test]
    fn permission_args_map_every_mode() {
        let args = |m| permission_args(m).unwrap();
        assert!(args(PermissionMode::Default).is_empty());
        assert_eq!(
            args(PermissionMode::AcceptEdits),
            ["--permission-mode", "acceptEdits"]
        );
        assert_eq!(args(PermissionMode::Plan), ["--permission-mode", "plan"]);
        assert_eq!(
            args(PermissionMode::Yolo),
            ["--dangerously-skip-permissions"]
        );
    }

    #[test]
    fn turn_args_append_extra_after_model_and_resume() {
        let extra = permission_args(PermissionMode::Yolo).unwrap();
        let args = turn_args("hola", Some("s1"), Some("opus"), &extra);
        assert_eq!(args.last().unwrap(), "--dangerously-skip-permissions");
        let model = args.iter().position(|a| a == "--model").unwrap();
        let resume = args.iter().position(|a| a == "--resume").unwrap();
        assert!(model < resume && resume < args.len() - 1);
    }

    #[test]
    fn turn_args_pass_model_before_resume() {
        assert_eq!(
            turn_args("hola", Some("sess-1"), Some("opus"), &[]),
            [
                "-p",
                "hola",
                "--output-format",
                "stream-json",
                "--verbose",
                "--model",
                "opus",
                "--resume",
                "sess-1",
            ]
        );
    }

    #[test]
    fn narrator_args_per_state() {
        let dir = std::env::temp_dir().join(format!("dragon-narrator-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        assert_eq!(narrator_settings(Narrator::Auto), None);
        assert!(narrator_args(&dir, Narrator::Auto).unwrap().is_empty());
        assert!(!dir.exists(), "auto writes nothing");
        for (state, on) in [(Narrator::On, true), (Narrator::Off, false)] {
            let args = narrator_args(&dir, state).unwrap();
            assert_eq!(args.len(), 2, "{state:?}");
            assert_eq!(args[0], "--settings");
            let value: Value =
                serde_json::from_str(&fs::read_to_string(&args[1]).unwrap()).unwrap();
            assert_eq!(value["enabledPlugins"][NARRATOR_PLUGIN], on, "{state:?}");
        }
        assert_eq!(NARRATOR_PLUGIN, "narrator@better-claude");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn blank_model_builder_means_cli_default() {
        let adapter = ClaudeCodeAdapter::new(None, None).with_model("   ");
        assert_eq!(adapter.model, None);
        let adapter = ClaudeCodeAdapter::new(None, None).with_model(" sonnet ");
        assert_eq!(adapter.model.as_deref(), Some("sonnet"));
    }

    /// Single-line mapping with a fresh mapper.
    fn map_line(line: &str) -> Vec<AgentEvent> {
        StreamMapper::default().map_line(line)
    }

    #[test]
    fn rate_limit_events_emit_nothing_for_the_chat() {
        // Real capture (isolated session); they only feed the usage bar.
        const LINE: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1797949800,"rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":0.03,"resetsAt":1797949800,"status":"allowed"},"seven_day":{"utilization":0.53,"resetsAt":1798074000,"status":"allowed"}}},"session_id":"s"}"#;
        assert!(map_line(LINE).is_empty());
    }

    /// Total (input, output) of all Usage events in `events`.
    fn usage_sum(events: &[AgentEvent]) -> (u64, u64) {
        events.iter().fold((0, 0), |(i, o), event| match event {
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
                ..
            } => (i + input_tokens, o + output_tokens),
            _ => (i, o),
        })
    }

    /// Total (cache_read, cache_creation, cost) of all Usage events in `events`.
    fn cache_and_cost(events: &[AgentEvent]) -> (u64, u64, f64) {
        events
            .iter()
            .fold((0, 0, 0.0), |(r, c, cost), event| match event {
                AgentEvent::Usage {
                    cache_read_tokens,
                    cache_creation_tokens,
                    cost_usd,
                    ..
                } => (
                    r + cache_read_tokens,
                    c + cache_creation_tokens,
                    cost + cost_usd.unwrap_or(0.0),
                ),
                _ => (r, c, cost),
            })
    }

    /// A Usage event with no cache and no cost, for the common cases.
    fn plain_usage(input_tokens: u64, output_tokens: u64) -> AgentEvent {
        AgentEvent::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: None,
            off_context: false,
        }
    }

    const INIT: &str = r#"{"type":"system","subtype":"init","cwd":"C:\\proj","session_id":"sess-1","tools":["Bash"],"model":"claude-sonnet-5-5"}"#;
    const THINKING: &str = r#"{"type":"assistant","message":{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"thinking","thinking":"plan the listing","signature":"sig"}],"usage":{"input_tokens":3,"cache_creation_input_tokens":0,"output_tokens":1}},"session_id":"sess-1"}"#;
    const REDACTED_THINKING: &str = r#"{"type":"assistant","message":{"id":"msg_4","type":"message","role":"assistant","content":[{"type":"thinking","thinking":"","signature":"sig-redacted"}],"usage":{"input_tokens":3,"output_tokens":1}},"session_id":"sess-1"}"#;
    const TEXT: &str = r#"{"type":"assistant","message":{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"text","text":"Hi. Ready. What need?"}],"usage":{"input_tokens":2,"output_tokens":4}},"session_id":"sess-1"}"#;
    const TOOL_USE: &str = r#"{"type":"assistant","message":{"id":"msg_2","type":"message","role":"assistant","content":[{"type":"tool_use","id":"toolu_01","name":"Bash","input":{"command":"ls -la"}}]},"session_id":"sess-1"}"#;
    const TASK_USE: &str = r#"{"type":"assistant","message":{"id":"msg_3","type":"message","role":"assistant","content":[{"type":"tool_use","id":"toolu_02","name":"Task","input":{"description":"scan","prompt":"look around","subagent_type":"Explore"}}]},"session_id":"sess-1"}"#;
    const TOOL_RESULT_OK: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_01","type":"tool_result","content":"Cargo.toml\nsrc","is_error":false}]},"session_id":"sess-1"}"#;
    const TOOL_RESULT_ERR: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_03","type":"tool_result","content":[{"type":"text","text":"exit 1"}],"is_error":true}]},"session_id":"sess-1"}"#;
    const BLOCK_A_CACHED: &str = r#"{"type":"assistant","message":{"id":"msg_9","content":[{"type":"text","text":"a"}],"usage":{"input_tokens":5,"cache_creation_input_tokens":10,"cache_read_input_tokens":20,"output_tokens":7}},"session_id":"s"}"#;
    const BLOCK_B_CACHED: &str = r#"{"type":"assistant","message":{"id":"msg_9","content":[{"type":"thinking","thinking":"b"}],"usage":{"input_tokens":5,"cache_creation_input_tokens":10,"cache_read_input_tokens":20,"output_tokens":7}},"session_id":"s"}"#;
    const RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1400,"result":"Hi. Ready. What need?","session_id":"sess-2","total_cost_usd":0.16,"usage":{"input_tokens":2,"cache_creation_input_tokens":41978,"cache_read_input_tokens":0,"output_tokens":13}}"#;

    #[test]
    fn maps_text_block() {
        assert_eq!(
            map_line(TEXT),
            vec![
                AgentEvent::Text("Hi. Ready. What need?".into()),
                plain_usage(2, 4),
            ]
        );
    }

    #[test]
    fn maps_thinking_block() {
        assert_eq!(
            map_line(THINKING),
            vec![
                AgentEvent::Thinking("plan the listing".into()),
                plain_usage(3, 1),
            ]
        );
    }

    #[test]
    fn redacted_empty_thinking_emits_no_thinking() {
        let events = map_line(REDACTED_THINKING);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::Thinking(_))),
            "empty thinking must not become an event: {events:?}"
        );
    }

    #[test]
    fn maps_tool_use_to_tool_call() {
        assert_eq!(
            map_line(TOOL_USE),
            vec![AgentEvent::ToolCall {
                id: "toolu_01".into(),
                name: "Bash".into(),
                args: serde_json::json!({"command": "ls -la"}),
            }]
        );
    }

    #[test]
    fn task_tool_also_emits_subagent_spawn() {
        assert_eq!(
            map_line(TASK_USE),
            vec![
                AgentEvent::ToolCall {
                    id: "toolu_02".into(),
                    name: "Task".into(),
                    args: serde_json::json!({
                        "description": "scan",
                        "prompt": "look around",
                        "subagent_type": "Explore"
                    }),
                },
                AgentEvent::SubagentSpawn {
                    id: "toolu_02".into(),
                    parent_id: None,
                    name: "Explore".into(),
                },
            ]
        );
    }

    #[test]
    fn tool_result_of_a_task_also_emits_subagent_end() {
        let mut mapper = StreamMapper::default();
        mapper.map_line(TASK_USE);
        let result = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_02","content":"done"}]}}"#;
        let events = mapper.map_line(result);
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[1],
            AgentEvent::SubagentEnd {
                id: "toolu_02".into()
            }
        );
        assert_eq!(mapper.map_line(result).len(), 1, "only once");
    }

    #[test]
    fn maps_tool_result_ok_and_error() {
        assert_eq!(
            map_line(TOOL_RESULT_OK),
            vec![AgentEvent::ToolResult {
                id: "toolu_01".into(),
                output: "Cargo.toml\nsrc".into(),
                is_error: false,
            }]
        );
        assert_eq!(
            map_line(TOOL_RESULT_ERR),
            vec![AgentEvent::ToolResult {
                id: "toolu_03".into(),
                output: "exit 1".into(),
                is_error: true,
            }]
        );
    }

    #[test]
    fn maps_result_usage_with_cache_tokens_apart() {
        assert_eq!(
            map_line(RESULT),
            vec![AgentEvent::Usage {
                input_tokens: 2,
                output_tokens: 13,
                cache_read_tokens: 0,
                cache_creation_tokens: 41978,
                cost_usd: Some(0.16),
                off_context: true,
            }]
        );
    }

    #[test]
    fn result_cost_is_reported_even_after_message_usage() {
        let mut mapper = StreamMapper::default();
        let mut events = mapper.map_line(TEXT);
        events.extend(mapper.map_line(RESULT));
        // Tokens come from the message only; the result adds just the cost.
        assert_eq!(usage_sum(&events), (2, 4));
        assert_eq!(cache_and_cost(&events), (0, 0, 0.16));
    }

    #[test]
    fn result_without_cost_or_usage_emits_nothing() {
        assert!(map_line(r#"{"type":"result","subtype":"success","session_id":"s"}"#).is_empty());
    }

    #[test]
    fn repeated_message_lines_do_not_repeat_cache_tokens() {
        let mut mapper = StreamMapper::default();
        let mut events = mapper.map_line(BLOCK_A_CACHED);
        events.extend(mapper.map_line(BLOCK_B_CACHED));
        events.extend(mapper.map_line(RESULT));
        // The result line adds the cost only; its tokens are already counted.
        assert_eq!(usage_sum(&events), (5, 7));
        assert_eq!(cache_and_cost(&events), (20, 10, 0.16));
    }

    #[test]
    fn repeated_lines_of_one_message_count_usage_once() {
        // Same message.id on two content blocks, identical usage on both lines.
        let mut mapper = StreamMapper::default();
        let mut events = mapper.map_line(BLOCK_A_CACHED);
        events.extend(mapper.map_line(BLOCK_B_CACHED));
        assert_eq!(usage_sum(&events), (5, 7));
        assert_eq!(cache_and_cost(&events), (20, 10, 0.0));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::Usage { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn growing_message_usage_adds_only_the_difference() {
        const EARLY: &str = r#"{"type":"assistant","message":{"id":"msg_4","content":[{"type":"text","text":"x"}],"usage":{"input_tokens":3,"output_tokens":4}}}"#;
        const LATE: &str = r#"{"type":"assistant","message":{"id":"msg_4","content":[{"type":"text","text":"x"}],"usage":{"input_tokens":3,"output_tokens":9}}}"#;
        let mut mapper = StreamMapper::default();
        let mut events = mapper.map_line(EARLY);
        events.extend(mapper.map_line(LATE));
        assert_eq!(usage_sum(&events), (3, 9));
    }

    #[test]
    fn two_message_ids_count_twice() {
        const OTHER: &str = r#"{"type":"assistant","message":{"id":"msg_7","content":[{"type":"text","text":"o"}],"usage":{"input_tokens":6,"output_tokens":8}},"session_id":"s"}"#;
        let mut mapper = StreamMapper::default();
        let mut events = mapper.map_line(TEXT); // msg_1: input 2, output 4
        events.extend(mapper.map_line(TOOL_USE)); // msg_2: no usage, nothing
        events.extend(mapper.map_line(OTHER)); // msg_7: input 6, output 8
        assert_eq!(usage_sum(&events), (8, 12));
        let usage_events = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::Usage { .. }))
            .count();
        assert_eq!(usage_events, 2);
    }

    #[test]
    fn result_after_assistant_usage_does_not_double_count() {
        let mut mapper = StreamMapper::default();
        let events = mapper.map_line(TEXT);
        assert_eq!(usage_sum(&events), (2, 4));
        // The result adds only the cost: its tokens are already counted.
        assert_eq!(
            mapper.map_line(RESULT),
            vec![AgentEvent::Usage {
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd: Some(0.16),
                off_context: true,
            }]
        );
    }

    #[test]
    fn subagent_usage_counts_for_totals_but_not_for_context() {
        const SIDE: &str = r#"{"type":"assistant","parent_tool_use_id":"toolu_1","message":{"id":"msg_s","model":"claude-haiku-4-5","content":[],"usage":{"input_tokens":9,"cache_read_input_tokens":90,"output_tokens":1}}}"#;
        let events = map_line(SIDE);
        assert_eq!(usage_sum(&events), (9, 1));
        assert_eq!(events.iter().find_map(crate::autoclear::context_of), None);
    }

    #[test]
    fn result_reports_the_window_of_the_main_model() {
        const MAIN: &str = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"m","model":"claude-sonnet-5-5","content":[]}}"#;
        const END: &str = r#"{"type":"result","modelUsage":{"claude-haiku-4-5":{"contextWindow":200000},"claude-sonnet-5-5":{"contextWindow":1000000}}}"#;
        let mut mapper = StreamMapper::default();
        mapper.map_line(MAIN);
        assert_eq!(
            mapper.map_line(END),
            vec![AgentEvent::Context {
                tokens: None,
                window: Some(1_000_000),
            }]
        );
        // Unknown main model among several: no guess.
        assert!(StreamMapper::default().map_line(END).is_empty());
    }

    #[test]
    fn cache_tokens_are_reported_apart_from_input() {
        const CACHED: &str = r#"{"type":"assistant","message":{"id":"msg_5","content":[{"type":"text","text":"c"}],"usage":{"input_tokens":3,"cache_creation_input_tokens":20,"cache_read_input_tokens":100,"output_tokens":6}}}"#;
        assert_eq!(
            map_line(CACHED),
            vec![
                AgentEvent::Text("c".into()),
                AgentEvent::Usage {
                    input_tokens: 3,
                    output_tokens: 6,
                    cache_read_tokens: 100,
                    cache_creation_tokens: 20,
                    cost_usd: None,
                    off_context: false,
                },
            ]
        );
    }

    #[test]
    fn init_and_unknown_lines_emit_nothing() {
        assert!(map_line(INIT).is_empty());
        assert!(map_line(r#"{"type":"rate_limit_event"}"#).is_empty());
    }

    #[test]
    fn malformed_lines_are_skipped() {
        assert!(map_line("").is_empty());
        assert!(map_line("not json").is_empty());
        assert!(map_line(r#"{"type":"assistant","message":"#).is_empty());
        assert!(map_line(r#"{"type":"assistant","message":{"content":42}}"#).is_empty());
    }

    #[test]
    fn session_id_comes_from_init_and_result() {
        assert_eq!(session_id_of(INIT).as_deref(), Some("sess-1"));
        assert_eq!(session_id_of(RESULT).as_deref(), Some("sess-2"));
        assert_eq!(session_id_of(TEXT), None);
        assert_eq!(session_id_of("garbage"), None);
    }

    #[tokio::test]
    async fn send_before_start_fails_without_spawning() {
        let mut adapter = ClaudeCodeAdapter::new(None, None);
        assert!(adapter.send("hi".into()).await.is_err());
    }

    #[tokio::test]
    async fn stop_without_turn_is_ok() {
        let mut adapter = ClaudeCodeAdapter::new(None, Some("sess-1".into()));
        assert_eq!(adapter.session_id().as_deref(), Some("sess-1"));
        assert!(adapter.stop().await.is_ok());
    }

    #[test]
    fn ask_user_question_maps_single_and_multi() {
        const ASK: &str = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"toolu_q","name":"AskUserQuestion","input":{"questions":[{"question":"Que base?","header":"DB","multiSelect":false,"options":[{"label":"PG","description":"postgres"},{"label":"SQLite","description":"local"}]},{"question":"Que extras?","header":"Extras","multiSelect":true,"options":[{"label":"A","description":"a"}]}]}}]}}"#;
        let events = StreamMapper::default().map_line(ASK);
        assert_eq!(events.len(), 3);
        assert!(
            matches!(&events[0], AgentEvent::ToolCall { name, .. } if name == "AskUserQuestion")
        );
        match (&events[1], &events[2]) {
            (
                AgentEvent::Question {
                    id: a,
                    header,
                    options,
                    multi_select: false,
                    ..
                },
                AgentEvent::Question {
                    id: b,
                    multi_select: true,
                    question,
                    ..
                },
            ) => {
                assert_eq!(a, "toolu_q-0");
                assert_eq!(b, "toolu_q-1");
                assert_eq!(header, "DB");
                assert_eq!(options.len(), 2);
                assert_eq!(options[1].label, "SQLite");
                assert_eq!(question, "Que extras?");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn isolation_args_are_additive_and_keep_user_args_last_after_resume() {
        let iso = isolation_args();
        for flag in [
            "--setting-sources=",
            "--strict-mcp-config",
            "--disable-slash-commands",
        ] {
            assert!(iso.iter().any(|a| a == flag), "{flag} missing");
        }
        assert!(!iso.iter().any(|a| a == "--bare"), "--bare breaks login");
        let mut extra = iso.clone();
        extra.extend([
            "--permission-mode".to_string(),
            "plan".to_string(),
            "--mine".to_string(),
        ]);
        let args = turn_args("hola", Some("s1"), Some("opus"), &extra);
        let pos = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert!(pos("--model") < pos("--resume"));
        assert_eq!(args[pos("--resume") + 1], "s1");
        assert!(pos("--resume") < pos("--setting-sources="));
        assert!(pos("--setting-sources=") < pos("--mine"));
        assert_eq!(args.last().unwrap(), "--mine");
    }

    /// Real capture (claude -p "hola" --output-format stream-json --verbose,
    /// hooks of the user enabled), trimmed: hook and init lines must not turn
    /// into chat text; only the assistant message does.
    #[test]
    fn real_stream_with_hooks_yields_only_the_assistant_text() {
        let fixture = include_str!("../../tests/fixtures/claude_stream_with_hooks.jsonl");
        let mut mapper = StreamMapper::default();
        let texts: Vec<String> = fixture
            .lines()
            .flat_map(|line| mapper.map_line(line))
            .filter_map(|event| match event {
                AgentEvent::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(texts.len(), 1, "{texts:?}");
        assert!(!texts[0].contains("hook") && !texts[0].contains("system-reminder"));
    }

    /// The same capture: its usage is real input 2 with the cache tokens apart, and
    /// the trimmed result line has no cost, so no cost is invented.
    #[test]
    fn real_stream_usage_keeps_cache_apart_and_cost_unknown() {
        let fixture = include_str!("../../tests/fixtures/claude_stream_with_hooks.jsonl");
        let mut mapper = StreamMapper::default();
        let events: Vec<AgentEvent> = fixture
            .lines()
            .flat_map(|line| mapper.map_line(line))
            .collect();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::Usage { .. }))
                .collect::<Vec<_>>(),
            vec![&AgentEvent::Usage {
                input_tokens: 2,
                output_tokens: 6,
                cache_read_tokens: 19070,
                cache_creation_tokens: 34265,
                cost_usd: None,
                off_context: false,
            }]
        );
    }
}
