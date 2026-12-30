//! Live sessions: owns a tokio runtime, one adapter per conversation, and a
//! channel that carries `(session_id, LiveMsg)` back to the synchronous UI loop.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use futures::StreamExt;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::agent::adapter::AgentAdapter;
use crate::agent::claude_code::ClaudeCodeAdapter;
use crate::agent::codex::CodexAdapter;
use crate::agent::event::AgentEvent;
use crate::agent::opencode::{self, OpencodeAdapter};
use crate::agent::pi::PiAdapter;
use crate::agent::strata::StrataAdapter;
use crate::agent::which::resolve_exe;
use crate::config::{AppConfig, ENV_PERMISSION_MODE, LaunchOverride};
use crate::session::store::SessionMeta;

/// Default Strata server address.
pub const STRATA_BASE_URL: &str = "http://127.0.0.1:8080";

/// What a session task reports to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveMsg {
    Event(AgentEvent),
    Error(String),
    /// The adapter accepted the last message handed to the hub (feature 071).
    Sent,
}

/// Builds the adapter of a conversation. Injectable so tests never touch
/// the network or spawn processes.
pub trait AdapterFactory: Send + Sync {
    fn build(&self, meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String>;

    /// Like `build`, with per-launch overrides (the orchestrator's own mode and
    /// extra args). Default ignores the override.
    fn build_with(
        &self,
        meta: &SessionMeta,
        _launch: Option<&LaunchOverride>,
    ) -> Result<Box<dyn AgentAdapter>, String> {
        self.build(meta)
    }
}

/// Factory of the real adapters, chosen by `SessionMeta::agent`.
pub struct RealFactory {
    /// Directory holding `config.json` (permission modes, extra args).
    config_dir: PathBuf,
}

impl RealFactory {
    pub fn new(config_dir: PathBuf) -> Self {
        Self { config_dir }
    }
}

fn resolved(name: &str) -> Result<String, String> {
    resolve_exe(name)
        .map(|path| path.to_string_lossy().into_owned())
        .ok_or_else(|| format!("no se encontro '{name}' en el PATH"))
}

impl AdapterFactory for RealFactory {
    fn build(&self, meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String> {
        self.build_with(meta, None)
    }

    fn build_with(
        &self,
        meta: &SessionMeta,
        override_launch: Option<&LaunchOverride>,
    ) -> Result<Box<dyn AgentAdapter>, String> {
        let cwd = override_launch
            .and_then(|l| l.cwd.clone())
            .or_else(|| (!meta.cwd.trim().is_empty()).then(|| PathBuf::from(meta.cwd.trim())));
        let model = meta.model.trim();
        // Read on every build so Settings changes apply to new sessions and
        // Enrage instances (which go through this same factory).
        let launch = AppConfig::load(&self.config_dir).0.launch_args_for(
            meta.agent.as_str(),
            std::env::var(ENV_PERMISSION_MODE).ok().as_deref(),
            override_launch,
        );
        let isolated = override_launch.is_some_and(|l| l.isolate);
        Ok(match meta.agent.as_str() {
            "strata" => {
                let mut adapter = StrataAdapter::with_base_url(STRATA_BASE_URL);
                if !model.is_empty() {
                    adapter.model = model.to_string();
                }
                Box::new(adapter)
            }
            "claude-code" => {
                // Isolation first, so the user's own extra args stay last.
                let mut args = if isolated {
                    crate::agent::claude_code::isolation_args()
                } else {
                    Vec::new()
                };
                args.extend(launch);
                Box::new(
                    ClaudeCodeAdapter::new(cwd, None)
                        .with_program(resolved("claude")?)
                        .with_model(model)
                        .with_extra_args(args)
                        .with_config_dir(self.config_dir.clone()),
                )
            }
            "codex" => Box::new(
                CodexAdapter::new(cwd)
                    .with_program(resolved("codex")?)
                    .with_model(model)
                    .with_extra_args(launch),
            ),
            "pi" => Box::new(
                PiAdapter::with_program(resolved("pi")?)
                    .with_model(model)
                    .with_extra_args(launch),
            ),
            "opencode" => {
                let mut adapter = OpencodeAdapter::new(opencode::DEFAULT_BASE_URL);
                if let Some((provider, name)) = model.split_once('/') {
                    adapter = adapter.with_model(provider, name);
                }
                Box::new(adapter)
            }
            other => return Err(format!("agente desconocido: {other}")),
        })
    }
}

/// Codex runs one process per prompt, so its adapter is rebuilt every turn.
fn is_one_shot(meta: &SessionMeta) -> bool {
    meta.agent == "codex"
}

/// How often a session task asks its adapter whether a turn is still running.
const BUSY_POLL: Duration = Duration::from_millis(200);

pub struct Hub {
    factory: Arc<dyn AdapterFactory>,
    runtime: Option<Runtime>,
    tx: Sender<(String, LiveMsg)>,
    rx: Receiver<(String, LiveMsg)>,
    sessions: HashMap<String, UnboundedSender<String>>,
    /// Per session: whether its adapter is running a turn (see `AgentAdapter::is_busy`).
    busy: HashMap<String, Arc<AtomicBool>>,
}

impl Hub {
    pub fn new(factory: Arc<dyn AdapterFactory>) -> Self {
        let (tx, rx) = channel();
        Self {
            factory,
            runtime: None,
            tx,
            rx,
            sessions: HashMap::new(),
            busy: HashMap::new(),
        }
    }

    /// Real adapters reading `config.json` from `config_dir`.
    pub fn with_real_adapters_in(config_dir: PathBuf) -> Self {
        Self::new(Arc::new(RealFactory::new(config_dir)))
    }

    /// Queues `text` for the conversation, attaching its adapter on first use.
    pub fn send(&mut self, meta: &SessionMeta, text: String) -> Result<(), String> {
        if self.runtime.is_none() {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| format!("no se pudo crear el runtime: {e}"))?;
            self.runtime = Some(runtime);
        }
        let runtime = self.runtime.as_ref().ok_or("runtime no disponible")?;

        // Busy from the moment the message is handed over, so the UI never sees an
        // accepted turn as idle; the session task stores the real state afterwards.
        let busy = self
            .busy
            .entry(meta.id.clone())
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone();
        busy.store(true, Ordering::SeqCst);

        if let Some(cmd) = self.sessions.get(&meta.id)
            && cmd.send(text.clone()).is_ok()
        {
            return Ok(());
        }

        let (cmd_tx, cmd_rx) = unbounded_channel();
        if cmd_tx.send(text).is_err() {
            busy.store(false, Ordering::SeqCst);
            return Err("canal de sesion cerrado".to_string());
        }
        runtime.spawn(run_session(
            meta.clone(),
            self.factory.clone(),
            cmd_rx,
            self.tx.clone(),
            busy,
        ));
        self.sessions.insert(meta.id.clone(), cmd_tx);
        Ok(())
    }

    /// Detaches the conversation's adapter: dropping its command channel makes the
    /// session task stop the adapter. Idempotent; returns whether one was attached.
    pub fn close(&mut self, session_id: &str) -> bool {
        self.busy.remove(session_id);
        self.sessions.remove(session_id).is_some()
    }

    /// Whether the adapter of `session_id` is running a turn. False when none is attached.
    pub fn is_busy(&self, session_id: &str) -> bool {
        self.busy
            .get(session_id)
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    /// Drains pending messages without blocking.
    pub fn poll(&self) -> Vec<(String, LiveMsg)> {
        self.rx.try_iter().collect()
    }
}

async fn run_session(
    meta: SessionMeta,
    factory: Arc<dyn AdapterFactory>,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<String>,
    out: Sender<(String, LiveMsg)>,
    busy: Arc<AtomicBool>,
) {
    let report = |msg: LiveMsg| {
        let _ = out.send((meta.id.clone(), msg));
    };
    let one_shot = is_one_shot(&meta);
    let mut adapter: Option<Box<dyn AgentAdapter>> = None;
    let mut poll = tokio::time::interval(BUSY_POLL);

    loop {
        // `biased`: a queued message is taken before a poll can clear the busy flag
        // that `Hub::send` just set.
        let text = tokio::select! {
            biased;
            next = commands.recv() => match next {
                Some(text) => text,
                None => break,
            },
            _ = poll.tick() => {
                let running = adapter.as_mut().is_some_and(|a| a.is_busy());
                busy.store(running, Ordering::Relaxed);
                continue;
            }
        };
        if adapter.is_none() || one_shot {
            let mut fresh = match factory.build(&meta) {
                Ok(a) => a,
                Err(err) => {
                    busy.store(false, Ordering::SeqCst);
                    report(LiveMsg::Error(err));
                    continue;
                }
            };
            // One-shot adapters need the prompt before `start`.
            if one_shot && let Err(err) = fresh.send(text.clone()).await {
                busy.store(false, Ordering::SeqCst);
                report(LiveMsg::Error(err));
                continue;
            }
            let stream = match fresh.start().await {
                Ok(stream) => stream,
                Err(err) => {
                    busy.store(false, Ordering::SeqCst);
                    report(LiveMsg::Error(err));
                    continue;
                }
            };
            let id = meta.id.clone();
            let forward = out.clone();
            tokio::spawn(async move {
                let mut stream = stream;
                while let Some(event) = stream.next().await {
                    if forward.send((id.clone(), LiveMsg::Event(event))).is_err() {
                        break;
                    }
                }
            });
            adapter = Some(fresh);
            if one_shot {
                busy.store(fresh_running(adapter.as_mut()), Ordering::SeqCst);
                report(LiveMsg::Sent);
                continue;
            }
        }
        if let Some(current) = adapter.as_mut() {
            // Busy while `send` awaits (strata runs the whole turn inside it). Stored
            // before `Sent` is reported, so the UI never sees a sent turn as idle.
            let result = current.send(text).await;
            busy.store(current.is_busy(), Ordering::SeqCst);
            match result {
                Ok(()) => report(LiveMsg::Sent),
                Err(err) => report(LiveMsg::Error(err)),
            }
        }
    }
    if let Some(mut current) = adapter {
        let _ = current.stop().await;
    }
}

/// Busy state of an adapter, `false` when there is none.
fn fresh_running(adapter: Option<&mut Box<dyn AgentAdapter>>) -> bool {
    adapter.is_some_and(|a| a.is_busy())
}

/// Real-adapter smoke tests. Run by hand: `cargo test -- --ignored smoke --nocapture`.
#[cfg(test)]
mod smoke_tests {
    use super::*;
    use crate::session::store::SessionStore;
    use std::time::{Duration, Instant};

    const PROMPT: &str = "responde solo: ok";
    const TIMEOUT: Duration = Duration::from_secs(90);

    struct Outcome {
        events: Vec<AgentEvent>,
        errors: Vec<String>,
        persisted: usize,
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("dragon-smoke-{tag}-{nanos}"))
    }

    fn meta(agent: &str, model: &str, cwd: &str) -> SessionMeta {
        SessionMeta {
            id: format!("smoke-{agent}"),
            title: "smoke".into(),
            agent: agent.into(),
            model: model.into(),
            cwd: cwd.into(),
            created_at: 1,
        }
    }

    /// Sends the prompt and drains until a Text and a Usage event arrived
    /// (or the timeout). Events are persisted to a temp JSONL store.
    fn run_smoke(meta: SessionMeta, want_usage: bool) -> Outcome {
        let root = temp_dir(&meta.agent);
        let store = SessionStore::new(root.clone());
        store.create(&meta).expect("create session");
        let mut hub = Hub::with_real_adapters_in(SessionStore::default_root());
        hub.send(&meta, PROMPT.to_string()).expect("send");

        let mut events = Vec::new();
        let mut errors = Vec::new();
        let start = Instant::now();
        while start.elapsed() < TIMEOUT {
            for (id, msg) in hub.poll() {
                assert_eq!(id, meta.id);
                match msg {
                    LiveMsg::Event(e) => {
                        store.append(&id, &e).expect("append");
                        events.push(e);
                    }
                    LiveMsg::Error(e) => errors.push(e),
                    LiveMsg::Sent => {}
                }
            }
            let has_text = events.iter().any(|e| matches!(e, AgentEvent::Text(_)));
            let has_usage = events.iter().any(|e| matches!(e, AgentEvent::Usage { .. }));
            if !errors.is_empty() || (has_text && (has_usage || !want_usage)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Dropping the hub drops the command senders: the session task stops the adapter.
        drop(hub);
        let persisted = store.load(&meta.id).map(|(_, e)| e.len()).unwrap_or(0);
        let _ = std::fs::remove_dir_all(&root);
        Outcome {
            events,
            errors,
            persisted,
        }
    }

    fn check(name: &str, out: &Outcome, want_usage: bool) {
        println!("[{name}] errors={:?} events={:?}", out.errors, out.events);
        assert!(out.errors.is_empty(), "{name}: errors {:?}", out.errors);
        assert!(
            out.events.iter().any(|e| matches!(e, AgentEvent::Text(_))),
            "{name}: no Text event"
        );
        if want_usage {
            assert!(
                out.events
                    .iter()
                    .any(|e| matches!(e, AgentEvent::Usage { .. })),
                "{name}: no Usage event"
            );
        }
        assert!(out.persisted > 0, "{name}: JSONL has no events");
    }

    fn server_up() -> bool {
        let addr = STRATA_BASE_URL.trim_start_matches("http://");
        addr.parse()
            .ok()
            .and_then(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)).ok())
            .is_some()
    }

    #[test]
    #[ignore]
    fn smoke_strata() {
        if !server_up() {
            println!("skip: strata not reachable");
            return;
        }
        let out = run_smoke(meta("strata", "", ""), true);
        check("strata", &out, true);
    }

    #[test]
    #[ignore]
    fn smoke_claude_code() {
        if resolve_exe("claude").is_none() {
            println!("skip: claude not installed");
            return;
        }
        let cwd = temp_dir("cwd");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let out = run_smoke(meta("claude-code", "", &cwd.to_string_lossy()), true);
        let _ = std::fs::remove_dir_all(&cwd);
        check("claude-code", &out, true);
    }

    #[test]
    #[ignore]
    fn smoke_codex() {
        if resolve_exe("codex").is_none() {
            println!("skip: codex not installed");
            return;
        }
        let out = run_smoke(meta("codex", "", ""), false);
        check("codex", &out, false);
    }

    #[test]
    #[ignore]
    fn smoke_pi() {
        if resolve_exe("pi").is_none() {
            println!("skip: pi not installed");
            return;
        }
        let out = run_smoke(meta("pi", "", ""), false);
        check("pi", &out, false);
    }
}

#[cfg(test)]
mod busy_tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tokio::sync::Notify;

    /// Adapter whose `send` waits for `gate`, like strata, which runs the whole turn in `send`.
    struct GatedAdapter {
        gate: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl AgentAdapter for GatedAdapter {
        async fn start(&mut self) -> Result<crate::agent::adapter::EventStream, String> {
            Ok(Box::pin(futures::stream::empty()))
        }
        async fn send(&mut self, _message: String) -> Result<(), String> {
            self.gate.notified().await;
            Ok(())
        }
        async fn stop(&mut self) -> Result<(), String> {
            Ok(())
        }
    }

    struct GatedFactory {
        gate: Arc<Notify>,
    }

    impl AdapterFactory for GatedFactory {
        fn build(&self, _meta: &SessionMeta) -> Result<Box<dyn AgentAdapter>, String> {
            Ok(Box::new(GatedAdapter {
                gate: self.gate.clone(),
            }))
        }
    }

    fn meta() -> SessionMeta {
        SessionMeta {
            id: "s1".into(),
            title: "t".into(),
            agent: "strata".into(),
            model: String::new(),
            cwd: String::new(),
            created_at: 1,
        }
    }

    #[test]
    fn busy_while_send_is_awaiting_then_idle() {
        let gate = Arc::new(Notify::new());
        let mut hub = Hub::new(Arc::new(GatedFactory { gate: gate.clone() }));
        assert!(!hub.is_busy("s1"));

        hub.send(&meta(), "hola".into()).expect("send");
        assert!(
            hub.is_busy("s1"),
            "busy as soon as the message is handed over"
        );
        // Several poll intervals pass while send() is still awaiting: still busy.
        std::thread::sleep(Duration::from_millis(500));
        assert!(hub.is_busy("s1"));

        gate.notify_one();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut sent = false;
        while Instant::now() < deadline && !(sent && !hub.is_busy("s1")) {
            for (_, msg) in hub.poll() {
                sent |= msg == LiveMsg::Sent;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(sent, "the adapter accepted the message");
        assert!(!hub.is_busy("s1"), "idle once send() returned");
    }

    #[test]
    fn closing_the_session_clears_its_busy_state() {
        let gate = Arc::new(Notify::new());
        let mut hub = Hub::new(Arc::new(GatedFactory { gate: gate.clone() }));
        hub.send(&meta(), "hola".into()).expect("send");
        assert!(hub.is_busy("s1"));
        assert!(hub.close("s1"));
        assert!(!hub.is_busy("s1"));
        gate.notify_one();
    }
}
