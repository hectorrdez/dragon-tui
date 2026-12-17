//! Model choice of the "Nueva conversacion" dialog: static defaults per
//! agent, discovery from the agent itself where possible, and a session
//! cache so the UI never waits on the network or on a child process.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::agent::which::resolve_exe;
use crate::dialog::AgentKind;
use crate::live::STRATA_BASE_URL;

/// Upper bound for one discovery run (network or child process).
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_STEP: Duration = Duration::from_millis(50);

/// Models offered for one agent. Rows are `items` followed by the extra
/// "Otro…" row at index `items.len()`, which turns the field into text input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelList {
    pub items: Vec<String>,
    /// Row under the cursor; `items.len()` is the "Otro…" row.
    pub selected: usize,
    /// True when the "Otro…" row is selected: the field accepts typed text.
    pub custom: bool,
}

impl ModelList {
    /// List with the first item preselected. Without items only "Otro…"
    /// exists, so it is selected and the field is text input.
    pub fn new(items: Vec<String>) -> Self {
        let custom = items.is_empty();
        Self {
            items,
            selected: 0,
            custom,
        }
    }

    /// Number of rows, the "Otro…" row included.
    pub fn rows(&self) -> usize {
        self.items.len() + 1
    }

    /// Moves the cursor to `index`, clamped to the last row ("Otro…").
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.items.len());
        self.custom = self.selected == self.items.len();
    }

    /// Cursor up, wrapping from the first row to "Otro…".
    pub fn up(&mut self) {
        let rows = self.rows();
        self.select((self.selected + rows - 1) % rows);
    }

    /// Cursor down, wrapping from "Otro…" to the first row.
    pub fn down(&mut self) {
        self.select((self.selected + 1) % self.rows());
    }

    /// Model under the cursor; `None` on the "Otro…" row.
    pub fn chosen(&self) -> Option<&str> {
        self.items.get(self.selected).map(String::as_str)
    }

    /// Replaces the items. The cursor stays on the same model when it is
    /// still listed, otherwise goes to the first one. `keep_custom` keeps the
    /// cursor on "Otro…" (the user is typing).
    pub fn replace_items(&mut self, items: Vec<String>, keep_custom: bool) {
        let name = self.chosen().map(str::to_string);
        self.items = items;
        if keep_custom {
            self.select(self.items.len());
            return;
        }
        let index = name
            .and_then(|name| self.items.iter().position(|item| *item == name))
            .unwrap_or(0);
        self.select(index);
    }
}

/// Static model list of an agent, used until (or unless) discovery answers.
pub fn default_models(kind: AgentKind) -> Vec<String> {
    let names: &[&str] = match kind {
        // Filled by discovery; without a server the field is text input.
        AgentKind::Strata => &[],
        AgentKind::ClaudeCode => &[
            "sonnet",
            "opus",
            "haiku",
            "claude-sonnet-5-5",
            "claude-opus-5-5",
            "claude-haiku-5-5",
        ],
        AgentKind::Codex => &["gpt-5.5", "gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex"],
        AgentKind::Pi => &[
            "openai/gpt-5.5",
            "openai/gpt-5.4-mini",
            "openai/gpt-5-mini",
            "lmstudio/qwen3.8-27b",
        ],
        AgentKind::Opencode => &[
            "opencode/big-pickle",
            "strata/qwen4-35b-a3b-gsq-rco-iq3_xxs",
            "lmstudio/qwen3.8-27b",
        ],
    };
    names.iter().map(|name| name.to_string()).collect()
}

/// Whether the agent's list is fetched from the agent itself.
pub fn discovers(kind: AgentKind) -> bool {
    matches!(
        kind,
        AgentKind::Strata | AgentKind::Opencode | AgentKind::Codex | AgentKind::Pi
    )
}

/// Blocking discovery of one agent's models. Falls back to the static list.
/// Each run is bounded by `DISCOVERY_TIMEOUT`; callers run it off the UI thread.
pub fn discover(kind: AgentKind) -> Vec<String> {
    let found = match kind {
        AgentKind::Strata => fetch_strata(),
        AgentKind::Opencode => run_opencode(),
        AgentKind::Codex => fetch_codex(),
        AgentKind::Pi => run_pi(),
        other => return default_models(other),
    };
    if found.is_empty() {
        default_models(kind)
    } else {
        found
    }
}

fn fetch_codex() -> Vec<String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|home| std::path::PathBuf::from(home).join(".codex"))
        });
    home.and_then(|home| std::fs::read_to_string(home.join("models_cache.json")).ok())
        .map(|raw| parse_codex_models(&raw))
        .unwrap_or_default()
}

fn parse_codex_models(raw: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["visibility"].as_str() == Some("list"))
        .filter_map(|model| model["slug"].as_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

fn run_pi() -> Vec<String> {
    run_model_command("pi", &["--offline", "--list-models"], parse_pi_models)
}

fn parse_pi_models(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.len() < 6 || fields[0] == "provider" {
                return None;
            }
            Some(format!("{}/{}", fields[0], fields[1]))
        })
        .collect()
}

/// Model ids from a Strata `GET /v1/models` response: `data[].id`. The
/// response may use chunked framing, so the JSON object is cut out of the raw
/// text (first `{` to last `}`). Anything unparsable gives an empty list.
pub fn parse_strata_models(raw: &str) -> Vec<String> {
    let (Some(start), Some(end)) = (raw.find('{'), raw.rfind('}')) else {
        return Vec::new();
    };
    if end < start {
        return Vec::new();
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw[start..=end]) else {
        return Vec::new();
    };
    json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["id"].as_str())
        .map(str::to_string)
        .collect()
}

/// Model names from `opencode models`: one `provider/model` per line. Lines
/// with spaces (warnings, banners) and duplicates are skipped.
pub fn parse_opencode_models(output: &str) -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    for line in output.lines().map(str::trim) {
        if line.is_empty() || line.contains(char::is_whitespace) || !line.contains('/') {
            continue;
        }
        if !models.iter().any(|model| model == line) {
            models.push(line.to_string());
        }
    }
    models
}

/// `GET /v1/models` on the Strata server over a plain socket (no async
/// runtime, no HTTP crate). Empty on any failure.
fn fetch_strata() -> Vec<String> {
    let host = STRATA_BASE_URL.trim_start_matches("http://");
    let Ok(addr) = host.parse::<SocketAddr>() else {
        return Vec::new();
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, DISCOVERY_TIMEOUT) else {
        return Vec::new();
    };
    let _ = stream.set_read_timeout(Some(DISCOVERY_TIMEOUT));
    let _ = stream.set_write_timeout(Some(DISCOVERY_TIMEOUT));
    let request = format!(
        "GET /v1/models HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return Vec::new();
    }
    let mut raw = Vec::new();
    // A timeout after the body arrived still leaves a parsable response.
    let _ = stream.read_to_end(&mut raw);
    parse_strata_models(&String::from_utf8_lossy(&raw))
}

/// Runs `opencode models` with a deadline; the child is killed on timeout.
fn run_opencode() -> Vec<String> {
    run_model_command("opencode", &["models"], parse_opencode_models)
}

fn run_model_command(program: &str, args: &[&str], parse: fn(&str) -> Vec<String>) -> Vec<String> {
    let Some(exe) = resolve_exe(program) else {
        return Vec::new();
    };
    let Ok(mut child) = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let deadline = Instant::now() + DISCOVERY_TIMEOUT;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Vec::new();
    };
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut output = String::new();
        let result = stdout.read_to_string(&mut output).map(|_| output);
        let _ = sender.send(result);
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Vec::new();
                }
                return receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok()
                    .and_then(Result::ok)
                    .map(|output| parse(&output))
                    .unwrap_or_default();
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL_STEP),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Vec::new();
            }
        }
    }
}

/// Discovered lists per agent, shared by every dialog of the session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Slot {
    Pending,
    Ready(Vec<String>),
}

type Discoverer = fn(AgentKind) -> Vec<String>;

/// Session cache of model lists. Cloning shares the same storage. Discovery
/// runs on a std thread; `ready` never blocks.
#[derive(Clone)]
pub struct ModelCache {
    slots: Arc<Mutex<HashMap<&'static str, Slot>>>,
    discover: Discoverer,
}

impl ModelCache {
    pub fn with_discover(discover: Discoverer) -> Self {
        Self {
            slots: Arc::new(Mutex::new(HashMap::new())),
            discover,
        }
    }

    /// Starts discovery for `kind` unless it is already cached or running.
    /// Static agents are answered at once.
    pub fn request(&self, kind: AgentKind) {
        let mut slots = lock(&self.slots);
        if slots.contains_key(kind.id()) {
            return;
        }
        if !discovers(kind) {
            slots.insert(kind.id(), Slot::Ready(default_models(kind)));
            return;
        }
        slots.insert(kind.id(), Slot::Pending);
        drop(slots);

        let slots = Arc::clone(&self.slots);
        let discover = self.discover;
        // If the thread cannot start the slot stays Pending: static list.
        let _ = std::thread::Builder::new()
            .name(format!("models-{}", kind.id()))
            .spawn(move || {
                let list = discover(kind);
                lock(&slots).insert(kind.id(), Slot::Ready(list));
            });
    }

    /// Discovered list of `kind`, once it arrived.
    pub fn ready(&self, kind: AgentKind) -> Option<Vec<String>> {
        match lock(&self.slots).get(kind.id()) {
            Some(Slot::Ready(list)) => Some(list.clone()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn store(&self, kind: AgentKind, list: Vec<String>) {
        lock(&self.slots).insert(kind.id(), Slot::Ready(list));
    }
}

impl std::fmt::Debug for ModelCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelCache").finish_non_exhaustive()
    }
}

impl PartialEq for ModelCache {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.slots, &other.slots)
    }
}

impl Eq for ModelCache {}

/// Cache of the running session, with live discovery.
pub fn shared() -> ModelCache {
    static SHARED: OnceLock<ModelCache> = OnceLock::new();
    SHARED
        .get_or_init(|| ModelCache::with_discover(discover))
        .clone()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRATA_JSON: &str = r#"{"object": "list", "data": [{"id": "qwen4-35b-a3b-gsq-rco-iq3_xxs", "object": "model", "status": {"value": "loaded"}}, {"id": "coder-iq1", "object": "model"}]}"#;

    const OPENCODE_OUTPUT: &str = "Warning: update available\n\
        opencode/big-pickle\n\
        \n\
        lmstudio/qwen/qwen3-30b-a3b-2507\n\
        strata/qwen4-35b-a3b-gsq-rco-iq3_xxs\n\
        opencode/big-pickle\n";

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    fn no_discovery(_: AgentKind) -> Vec<String> {
        panic!("discovery must not run in this test");
    }

    fn fake_discover(kind: AgentKind) -> Vec<String> {
        match kind {
            AgentKind::Strata => names(&["qwen-a", "qwen-b"]),
            other => default_models(other),
        }
    }

    #[test]
    fn strata_defaults_are_empty_and_claude_lists_aliases_and_ids() {
        assert!(default_models(AgentKind::Strata).is_empty());
        let claude = default_models(AgentKind::ClaudeCode);
        assert_eq!(
            claude,
            names(&[
                "sonnet",
                "opus",
                "haiku",
                "claude-sonnet-5-5",
                "claude-opus-5-5",
                "claude-haiku-5-5",
            ])
        );
    }

    #[test]
    fn static_defaults_have_no_duplicates() {
        for kind in AgentKind::ALL {
            let list = default_models(kind);
            let mut unique = list.clone();
            unique.dedup();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), list.len(), "{kind:?} has duplicates");
        }
        assert!(!default_models(AgentKind::Codex).is_empty());
        assert!(!default_models(AgentKind::Pi).is_empty());
        assert!(!default_models(AgentKind::Opencode).is_empty());
    }

    #[test]
    fn only_strata_and_opencode_discover() {
        assert!(discovers(AgentKind::Strata));
        assert!(discovers(AgentKind::Opencode));
        assert!(!discovers(AgentKind::ClaudeCode));
        assert!(discovers(AgentKind::Codex));
        assert!(discovers(AgentKind::Pi));
    }

    #[test]
    fn codex_cache_excludes_hidden_models_and_invalid_data() {
        assert_eq!(
            parse_codex_models(
                r#"{"models":[{"slug":"gpt-a","visibility":"list"},{"slug":"secret","visibility":"hide"}]}"#
            ),
            names(&["gpt-a"])
        );
        assert!(parse_codex_models("invalid").is_empty());
    }

    #[test]
    fn pi_table_uses_provider_and_full_model_name() {
        assert_eq!(
            parse_pi_models(
                "provider model context max-out thinking images\nopenai gpt-5.5 272K 32K yes yes\nlmstudio prism/bonsai 32K 4K no no"
            ),
            names(&["openai/gpt-5.5", "lmstudio/prism/bonsai"])
        );
        assert!(parse_pi_models("error").is_empty());
    }

    #[test]
    fn up_and_down_wrap_over_items_and_otro_row() {
        let mut list = ModelList::new(names(&["a", "b", "c"]));
        assert_eq!(list.chosen(), Some("a"));
        assert!(!list.custom);

        list.up();
        assert_eq!(list.selected, 3, "up from first wraps to Otro");
        assert!(list.custom);
        assert_eq!(list.chosen(), None);

        list.down();
        assert_eq!(list.selected, 0, "down from Otro wraps to first");
        assert!(!list.custom);
    }

    #[test]
    fn select_clamps_to_otro_row() {
        let mut list = ModelList::new(names(&["a", "b"]));
        list.select(99);
        assert_eq!(list.selected, 2);
        assert!(list.custom);
    }

    #[test]
    fn empty_list_starts_on_otro_row() {
        let list = ModelList::new(Vec::new());
        assert!(list.custom);
        assert_eq!(list.rows(), 1);
    }

    #[test]
    fn replace_items_keeps_chosen_model_when_still_listed() {
        let mut list = ModelList::new(names(&["a", "b"]));
        list.down();
        list.replace_items(names(&["x", "b", "y"]), false);
        assert_eq!(list.chosen(), Some("b"));

        list.replace_items(names(&["p", "q"]), false);
        assert_eq!(
            list.chosen(),
            Some("p"),
            "missing model falls back to first"
        );
    }

    #[test]
    fn replace_items_keeps_otro_while_typing() {
        let mut list = ModelList::new(names(&["a"]));
        list.up();
        list.replace_items(names(&["x", "y"]), true);
        assert!(list.custom);
        assert_eq!(list.selected, 2);
    }

    #[test]
    fn strata_json_gives_model_ids() {
        assert_eq!(
            parse_strata_models(STRATA_JSON),
            names(&["qwen4-35b-a3b-gsq-rco-iq3_xxs", "coder-iq1"])
        );
    }

    #[test]
    fn strata_chunked_http_body_is_parsed() {
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{STRATA_JSON}\r\n0\r\n\r\n",
            STRATA_JSON.len()
        );
        assert_eq!(parse_strata_models(&raw).len(), 2);
    }

    #[test]
    fn strata_garbage_gives_empty_list() {
        assert!(parse_strata_models("").is_empty());
        assert!(parse_strata_models("<html>busy</html>").is_empty());
        assert!(parse_strata_models(r#"{"error": "x"}"#).is_empty());
        assert!(parse_strata_models("} {").is_empty());
    }

    #[test]
    fn opencode_output_keeps_provider_model_lines_once() {
        assert_eq!(
            parse_opencode_models(OPENCODE_OUTPUT),
            names(&[
                "opencode/big-pickle",
                "lmstudio/qwen/qwen3-30b-a3b-2507",
                "strata/qwen4-35b-a3b-gsq-rco-iq3_xxs",
            ])
        );
    }

    #[test]
    fn cache_answers_static_agents_at_once() {
        let cache = ModelCache::with_discover(no_discovery);
        cache.request(AgentKind::ClaudeCode);
        assert_eq!(
            cache.ready(AgentKind::ClaudeCode),
            Some(default_models(AgentKind::ClaudeCode))
        );
    }

    #[test]
    fn cache_discovers_in_background_and_keeps_result() {
        let cache = ModelCache::with_discover(fake_discover);
        assert_eq!(cache.ready(AgentKind::Strata), None);
        cache.request(AgentKind::Strata);
        let start = Instant::now();
        while cache.ready(AgentKind::Strata).is_none() {
            assert!(start.elapsed() < Duration::from_secs(5), "discovery stuck");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            cache.ready(AgentKind::Strata),
            Some(names(&["qwen-a", "qwen-b"]))
        );
    }

    #[test]
    fn cache_does_not_rediscover_known_agents() {
        let cache = ModelCache::with_discover(no_discovery);
        cache.store(AgentKind::Strata, names(&["kept"]));
        cache.request(AgentKind::Strata);
        assert_eq!(cache.ready(AgentKind::Strata), Some(names(&["kept"])));
    }

    #[test]
    fn cache_clones_share_storage() {
        let cache = ModelCache::with_discover(no_discovery);
        let other = cache.clone();
        cache.store(AgentKind::Opencode, names(&["m/x"]));
        assert_eq!(other.ready(AgentKind::Opencode), Some(names(&["m/x"])));
        assert_eq!(cache, other);
    }
}
