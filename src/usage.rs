//! Subscription usage bar (feature 035).
//!
//! Sources are read-only and local; no network, no credentials:
//! - Claude Code: `~/.claude/usage.json`, written by the usage-budget statusline capture
//!   (`five_hour` / `seven_day` with `pct` and `resets_at`, epoch seconds).
//! - Codex: the newest rollout under `~/.codex/sessions`, last `rate_limits` entry
//!   (`primary` = 5 h, `secondary` = 7 d; `used_percent`, `resets_at`).
//!
//! - Claude Code also reports `rate_limit_event` lines in its own stream-json output
//!   (`rate_limit_info.unifiedWindows.{five_hour,seven_day}.utilization` as a 0..1 fraction),
//!   even in isolated sessions (`--setting-sources=`) that never run the statusline. The
//!   adapter feeds them through `record_claude_rate_limit`; the freshest of file and stream wins.
//! - Gemini CLI: recognised as a subscription agent, but it keeps no quota data locally
//!   (checked `~/.gemini`), so it has no source and no bar.
//!
//! Old data is shown with a `(viejo)` mark instead of hidden; the bar is absent only when a
//! source never produced data. Nothing here panics or blocks the UI.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Datelike, Days, Local, NaiveDate, Timelike};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;

use crate::{icons, theme};

/// How often the monitor re-reads its source.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
/// Captured data older than this is shown marked as old (`UsageSnapshot::stale`).
const MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// Cells of the full-size bar.
pub const BAR_WIDTH: usize = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct UsageWindow {
    pub label: String,
    pub percent: f32,
    pub resets_in: Option<Duration>,
    /// User-set cap (usage-budget `usage-limit.json`), drawn as a marker. Claude only.
    pub cap_percent: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsageSnapshot {
    pub windows: Vec<UsageWindow>,
    /// Last known values that are older than `MAX_AGE`: drawn with a `(viejo)` mark.
    pub stale: bool,
}

pub trait UsageSource: Send + Sync {
    fn read(&self) -> Option<UsageSnapshot>;
}

/// Agents billed through a subscription show the bar; local or pay-per-use ones do not.
pub fn is_subscription_agent(agent: &str) -> bool {
    let lower = agent.to_ascii_lowercase();
    lower.contains("claude") || lower.contains("codex") || lower.contains("gemini")
}

pub fn is_gemini_agent(agent: &str) -> bool {
    agent.to_ascii_lowercase().contains("gemini")
}

pub fn is_codex_agent(agent: &str) -> bool {
    agent.to_ascii_lowercase().contains("codex")
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Epoch seconds, tolerating millisecond values.
fn resets_in(resets_at: f64, now: u64) -> Option<Duration> {
    if !resets_at.is_finite() || resets_at <= 0.0 {
        return None;
    }
    let secs = if resets_at > 1e11 {
        resets_at / 1000.0
    } else {
        resets_at
    };
    Some(Duration::from_secs((secs as u64).saturating_sub(now)))
}

fn window(
    label: &str,
    percent: Option<f64>,
    resets_at: Option<f64>,
    now: u64,
) -> Option<UsageWindow> {
    let percent = percent.filter(|p| p.is_finite())?;
    Some(UsageWindow {
        label: label.to_string(),
        percent: percent.clamp(0.0, 100.0) as f32,
        resets_in: resets_at.and_then(|r| resets_in(r, now)),
        cap_percent: None,
    })
}

fn is_stale(at: u64, now: u64) -> bool {
    now.saturating_sub(at) > MAX_AGE.as_secs()
}

/// Capture file parsed with the moment it was written (`now` when it carries no `updated`).
fn claude_capture(json: &str, now: u64) -> Option<(UsageSnapshot, u64)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let at = v
        .get("updated")
        .and_then(Value::as_f64)
        .map_or(now, |ms| (ms / 1000.0) as u64);
    let mut windows = Vec::new();
    for (label, key) in [("5h", "five_hour"), ("7d", "seven_day")] {
        let Some(w) = v.get(key) else { continue };
        let pct = w
            .get("pct")
            .or_else(|| w.get("used_percentage"))
            .and_then(Value::as_f64);
        let reset = w.get("resets_at").and_then(Value::as_f64);
        windows.extend(window(label, pct, reset, now));
    }
    (!windows.is_empty()).then_some((
        UsageSnapshot {
            windows,
            stale: false,
        },
        at,
    ))
}

/// Parses the usage-budget capture file. Pure: `now` is epoch seconds. Old data is
/// returned with `stale` set, not dropped.
#[cfg(test)]
pub fn parse_claude_capture(json: &str, now: u64) -> Option<UsageSnapshot> {
    let (mut snap, at) = claude_capture(json, now)?;
    snap.stale = is_stale(at, now);
    Some(snap)
}

/// Windows of one `rate_limit_event` line: `(label, percent, resets_at)`.
fn parse_rate_limit_event(v: &Value) -> Vec<(&'static str, f64, Option<f64>)> {
    let Some(info) = v.get("rate_limit_info") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(unified) = info.get("unifiedWindows") {
        for (label, key) in [("5h", "five_hour"), ("7d", "seven_day")] {
            let Some(w) = unified.get(key) else { continue };
            if let Some(u) = w.get("utilization").and_then(Value::as_f64) {
                out.push((label, u * 100.0, w.get("resetsAt").and_then(Value::as_f64)));
            }
        }
    }
    if out.is_empty()
        && let Some(u) = info.get("utilization").and_then(Value::as_f64)
    {
        let label = match info.get("rateLimitType").and_then(Value::as_str) {
            Some("five_hour") => Some("5h"),
            Some(t) if t.starts_with("seven_day") => Some("7d"),
            _ => None,
        };
        if let Some(label) = label {
            out.push((
                label,
                u * 100.0,
                info.get("resetsAt").and_then(Value::as_f64),
            ));
        }
    }
    out
}

/// Latest limits seen in Claude streams (any session of this process), with the moment seen.
#[derive(Default)]
struct StreamStore {
    windows: Vec<(&'static str, f64, Option<f64>)>,
    at: u64,
}

impl StreamStore {
    fn record(&mut self, v: &Value, now: u64) {
        for w in parse_rate_limit_event(v) {
            self.windows.retain(|old| old.0 != w.0);
            self.windows.push(w);
            self.at = now;
        }
        self.windows.sort_by_key(|w| w.0 != "5h");
    }

    fn snapshot(&self, now: u64) -> Option<(UsageSnapshot, u64)> {
        let windows: Vec<_> = self
            .windows
            .iter()
            .filter_map(|&(label, pct, reset)| window(label, Some(pct), reset, now))
            .collect();
        (!windows.is_empty()).then_some((
            UsageSnapshot {
                windows,
                stale: false,
            },
            self.at,
        ))
    }
}

static CLAUDE_STREAM: Mutex<StreamStore> = Mutex::new(StreamStore {
    windows: Vec::new(),
    at: 0,
});

/// Called by the Claude adapter for every `rate_limit_event` line of a session stream.
pub fn record_claude_rate_limit(event: &Value) {
    if let Ok(mut store) = CLAUDE_STREAM.lock() {
        store.record(event, now_secs());
    }
}

/// Parses one Codex rollout line carrying `rate_limits`.
pub fn parse_codex_line(line: &str, now: u64) -> Option<UsageSnapshot> {
    let v: Value = serde_json::from_str(line).ok()?;
    let rl = v
        .pointer("/payload/rate_limits")
        .or_else(|| v.get("rate_limits"))?;
    let mut windows = Vec::new();
    for (label, key) in [("5h", "primary"), ("7d", "secondary")] {
        let Some(w) = rl.get(key) else { continue };
        let pct = w.get("used_percent").and_then(Value::as_f64);
        let reset = w.get("resets_at").and_then(Value::as_f64);
        windows.extend(window(label, pct, reset, now));
    }
    (!windows.is_empty()).then_some(UsageSnapshot {
        windows,
        stale: false,
    })
}

/// A cap from `usage-limit.json`: a fixed percent, or `daily[:MAX]` (weekly budget spread per day).
#[derive(Debug, Clone, PartialEq)]
enum Cap {
    Fixed(f32),
    Daily { max: f32 },
}

/// Parsed `~/.claude/usage-limit.json`. Reset fields are optional; `reset_day` is 0 = sunday.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsageLimits {
    five_hour: Option<Cap>,
    seven_day: Option<Cap>,
    reset_day: Option<u32>,
    reset_time: Option<(u32, u32)>,
}

const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn parse_daily(s: &str) -> Option<Cap> {
    let rest = s.strip_prefix("daily")?;
    if rest.is_empty() {
        return Some(Cap::Daily { max: 100.0 });
    }
    let digits = rest.strip_prefix(':')?;
    let ok = (1..=3).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    if !ok {
        return None;
    }
    digits.parse().ok().map(|max| Cap::Daily { max })
}

fn parse_cap(v: Option<&Value>) -> Option<Cap> {
    match v? {
        Value::Number(n) => n
            .as_f64()
            .map(|p| p as f32)
            .filter(|p| p.is_finite())
            .map(Cap::Fixed),
        Value::String(s) => {
            let s = s.trim();
            parse_daily(s).or_else(|| {
                s.parse::<f32>()
                    .ok()
                    .filter(|p| p.is_finite())
                    .map(Cap::Fixed)
            })
        }
        _ => None,
    }
}

fn parse_reset_day(s: &str) -> Option<u32> {
    let lower = s.trim().to_ascii_lowercase();
    let head = lower.get(..3)?;
    DAYS.iter().position(|d| *d == head).map(|i| i as u32)
}

fn parse_reset_time(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.trim().split_once(':')?;
    let valid = |t: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit())
    };
    if !valid(h, 1..=2) || !valid(m, 2..=2) {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 23 && m <= 59).then_some((h, m))
}

/// Parses `usage-limit.json`. Malformed JSON gives `None`; bad single fields are ignored.
pub fn parse_limits(json: &str) -> Option<UsageLimits> {
    let v: Value = serde_json::from_str(json).ok()?;
    v.as_object()?;
    Some(UsageLimits {
        five_hour: parse_cap(v.get("five_hour")),
        seven_day: parse_cap(v.get("seven_day")),
        reset_day: v
            .get("reset_day")
            .and_then(Value::as_str)
            .and_then(parse_reset_day),
        reset_time: v
            .get("reset_time")
            .and_then(Value::as_str)
            .and_then(parse_reset_time),
    })
}

/// Next occurrence of `day` (at `time`, else the live reset's time of day; midnight if
/// neither). Without `day`, the live reset. Mirrors `resetMs` in usage-budget.js.
fn reset_moment(
    day: Option<u32>,
    time: Option<(u32, u32)>,
    live: Option<DateTime<Local>>,
    now: DateTime<Local>,
) -> Option<DateTime<Local>> {
    let Some(day) = day else { return live };
    let (h, m) = match (time, live) {
        (Some(t), _) => t,
        (None, Some(r)) => (r.hour(), r.minute()),
        (None, None) => (0, 0),
    };
    let at = |date: NaiveDate| {
        date.and_hms_opt(h, m, 0)?
            .and_local_timezone(Local)
            .earliest()
    };
    let today = now.date_naive();
    let ahead = (day + 7 - today.weekday().num_days_from_sunday()) % 7;
    let mut c = at(today.checked_add_days(Days::new(ahead.into()))?)?;
    if c <= now {
        c = at(c.date_naive().checked_add_days(Days::new(7))?)?;
    }
    Some(c)
}

/// Percent cap for one window at `now`. `None` when a `daily` cap has no reset moment.
/// Mirrors `effCap` in usage-budget.js: cap = MAX/7 * (8 - days_left), days_left in 1..=7.
fn cap_value(
    cap: &Cap,
    limits: &UsageLimits,
    live: Option<DateTime<Local>>,
    now: DateTime<Local>,
) -> Option<f32> {
    match *cap {
        Cap::Fixed(p) => Some(p),
        Cap::Daily { max } => {
            let reset = reset_moment(limits.reset_day, limits.reset_time, live, now)?;
            let days = (reset - now).num_milliseconds() as f64 / 86_400_000.0;
            let left = days.ceil().clamp(1.0, 7.0) as f32;
            let value = (max / 7.0) * (8.0 - left);
            Some((value.min(max) * 10.0).round() / 10.0)
        }
    }
}

/// Sets `cap_percent` on the 5h / 7d windows of a Claude snapshot. Pure: `now` is injected.
pub fn apply_caps(snap: &mut UsageSnapshot, limits: &UsageLimits, now: DateTime<Local>) {
    for w in &mut snap.windows {
        let cap = match w.label.as_str() {
            "5h" => limits.five_hour.as_ref(),
            "7d" => limits.seven_day.as_ref(),
            _ => None,
        };
        let Some(cap) = cap else { continue };
        let live = w
            .resets_in
            .and_then(|d| now.checked_add_signed(chrono::Duration::from_std(d).ok()?));
        w.cap_percent = cap_value(cap, limits, live, now);
    }
}

/// Bar cell that holds the cap marker: `round(cap / 100 * width)`, clamped to the bar.
pub fn marker_cell(cap: f32, width: usize) -> Option<usize> {
    if width == 0 || !cap.is_finite() {
        return None;
    }
    let cell = (cap.clamp(0.0, 100.0) / 100.0 * width as f32).round() as usize;
    Some(cell.min(width - 1))
}

pub struct ClaudeCodeUsageSource {
    path: Option<PathBuf>,
    limit_path: Option<PathBuf>,
    /// Stream-reported limits; only the real source reads the process-wide store.
    stream: Option<&'static Mutex<StreamStore>>,
}

impl ClaudeCodeUsageSource {
    pub fn new() -> Self {
        let dir = home().map(|h| h.join(".claude"));
        Self {
            path: dir.as_ref().map(|d| d.join("usage.json")),
            limit_path: dir.map(|d| d.join("usage-limit.json")),
            stream: Some(&CLAUDE_STREAM),
        }
    }

    #[allow(dead_code)]
    pub fn with_path(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            limit_path: None,
            stream: None,
        }
    }

    #[cfg(test)]
    pub fn with_paths(path: PathBuf, limit_path: PathBuf) -> Self {
        Self {
            path: Some(path),
            limit_path: Some(limit_path),
            stream: None,
        }
    }
}

impl UsageSource for ClaudeCodeUsageSource {
    /// Runs in the refresh thread (every `REFRESH_INTERVAL`), never per frame.
    fn read(&self) -> Option<UsageSnapshot> {
        let now = now_secs();
        let file = self
            .path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|t| claude_capture(&t, now));
        let stream = self
            .stream
            .and_then(|m| m.lock().ok())
            .and_then(|s| s.snapshot(now));
        // The freshest of the statusline capture and the session streams wins.
        let (mut snap, at) = match (file, stream) {
            (Some(f), Some(s)) => {
                if s.1 > f.1 {
                    s
                } else {
                    f
                }
            }
            (f, s) => f.or(s)?,
        };
        snap.stale = is_stale(at, now);
        let limits = self
            .limit_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|t| parse_limits(&t));
        if let Some(limits) = limits {
            apply_caps(&mut snap, &limits, Local::now());
        }
        Some(snap)
    }
}

pub struct CodexUsageSource {
    root: Option<PathBuf>,
}

impl CodexUsageSource {
    pub fn new() -> Self {
        Self {
            root: home().map(|h| h.join(".codex").join("sessions")),
        }
    }

    #[allow(dead_code)]
    pub fn with_root(root: PathBuf) -> Self {
        Self { root: Some(root) }
    }
}

/// Up to `limit` newest `.jsonl` under `dir` (dated folders sort lexically), newest first.
pub(crate) fn newest_rollouts(dir: &Path, depth: usize, limit: usize, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = read.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries.into_iter().rev() {
        if out.len() >= limit {
            return;
        }
        let p = e.path();
        if depth == 0 {
            if p.extension().is_some_and(|x| x == "jsonl") {
                out.push(p);
            }
        } else if p.is_dir() {
            newest_rollouts(&p, depth - 1, limit, out);
        }
    }
}

/// Last `rate_limits` of one rollout plus the file's age basis (mtime, epoch seconds).
fn rollout_usage(file: &Path, now: u64) -> Option<(UsageSnapshot, u64)> {
    let mut f = fs::File::open(file).ok()?;
    let meta = f.metadata().ok()?;
    let len = meta.len();
    let at = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map_or(now, |d| d.as_secs());
    let tail = 512 * 1024;
    f.seek(SeekFrom::Start(len.saturating_sub(tail))).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    text.lines()
        .rev()
        .filter(|l| l.contains("rate_limits"))
        .find_map(|l| parse_codex_line(l, now))
        .map(|s| (s, at))
}

/// Recent rollouts inspected for a `rate_limits` entry: a fresh chat has none until its
/// first turn, so older rollouts fill in (feature 089).
const CODEX_ROLLOUTS: usize = 12;

impl UsageSource for CodexUsageSource {
    fn read(&self) -> Option<UsageSnapshot> {
        let mut files = Vec::new();
        newest_rollouts(self.root.as_ref()?, 3, CODEX_ROLLOUTS, &mut files);
        let now = now_secs();
        files.iter().find_map(|file| {
            let (mut snap, at) = rollout_usage(file, now)?;
            snap.stale = is_stale(at, now);
            Some(snap)
        })
    }
}

/// Refreshes a source on a std thread and caches the last snapshot.
pub struct UsageMonitor {
    cache: Arc<Mutex<Option<UsageSnapshot>>>,
    stop: Option<Sender<()>>,
}

impl UsageMonitor {
    pub fn start(source: Arc<dyn UsageSource>, interval: Duration) -> Self {
        let cache = Arc::new(Mutex::new(None));
        let (stop, rx) = mpsc::channel::<()>();
        let shared = Arc::clone(&cache);
        thread::spawn(move || {
            loop {
                let snap = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| source.read()))
                    .ok()
                    .flatten();
                if let Ok(mut guard) = shared.lock() {
                    match snap {
                        Some(fresh) => *guard = Some(fresh),
                        // Source went quiet: keep the last known value, marked old.
                        None => {
                            if let Some(old) = guard.as_mut() {
                                old.stale = true;
                            }
                        }
                    }
                }
                // Timeout = next refresh; a message or a dropped sender = stop.
                if !matches!(
                    rx.recv_timeout(interval),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
        });
        Self {
            cache,
            stop: Some(stop),
        }
    }

    /// Monitor with a fixed value and no thread (tests, or an agent without a source).
    #[allow(dead_code)]
    pub fn fixed(snapshot: Option<UsageSnapshot>) -> Self {
        Self {
            cache: Arc::new(Mutex::new(snapshot)),
            stop: None,
        }
    }

    pub fn snapshot(&self) -> Option<UsageSnapshot> {
        self.cache.lock().ok().and_then(|g| g.clone())
    }
}

impl Drop for UsageMonitor {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

/// Green below 60 %, amber from 60 %, red from 85 %.
pub fn color_for(percent: f32) -> Color {
    if percent >= 85.0 {
        theme::STATUS_ERROR
    } else if percent >= 60.0 {
        theme::STATUS_IDLE
    } else {
        theme::STATUS_RUNNING
    }
}

/// `2h10m`, `13h`, `45m`, `<1m`; from two days on `Nd`.
pub fn format_countdown(d: Duration) -> String {
    let mins = d.as_secs() / 60;
    let (h, m) = (mins / 60, mins % 60);
    if h >= 48 {
        format!("{}d", h / 24)
    } else if h >= 10 {
        format!("{h}h")
    } else if h >= 1 {
        format!("{h}h{m:02}m")
    } else if m >= 1 {
        format!("{m}m")
    } else {
        "<1m".to_string()
    }
}

/// Bar of `width` cells. Unicode uses eighth blocks, ASCII `#` and `-`.
pub fn bar_text(percent: f32, width: usize, ascii: bool) -> String {
    let pct = percent.clamp(0.0, 100.0);
    if ascii {
        let filled = ((pct / 100.0) * width as f32).round() as usize;
        return "#".repeat(filled) + &"-".repeat(width - filled.min(width));
    }
    const PARTIAL: [char; 7] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let eighths = ((pct / 100.0) * (width * 8) as f32).round() as usize;
    let (full, rem) = (eighths / 8, eighths % 8);
    let mut out = "█".repeat(full.min(width));
    let mut used = full.min(width);
    if rem > 0 && used < width {
        out.push(PARTIAL[rem - 1]);
        used += 1;
    }
    out + &"░".repeat(width - used)
}

fn reset_glyph(ascii: bool) -> &'static str {
    if ascii { "~" } else { "⟳" }
}

/// The bar cells of one window; with a cap, the cap cell is a white marker on top.
fn bar_spans(w: &UsageWindow, bar: usize, ascii: bool, color: Color) -> Vec<Span<'static>> {
    let style = Style::new().fg(color);
    let text = bar_text(w.percent, bar, ascii);
    let Some(cell) = w.cap_percent.and_then(|c| marker_cell(c, bar)) else {
        return vec![Span::styled(text, style)];
    };
    // Every bar glyph is one cell wide, so char index == cell index.
    let cells: Vec<char> = text.chars().collect();
    let before: String = cells[..cell].iter().collect();
    let after: String = cells[cell + 1..].iter().collect();
    let marker = if ascii { '|' } else { '│' };
    vec![
        Span::styled(before, style),
        Span::styled(
            marker.to_string(),
            Style::new()
                .fg(theme::CAP_MARKER)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(after, style),
    ]
}

/// Spans of the whole bar, two spaces between windows. `bar_width` 0 drops the bar cells.
pub fn spans(snapshot: &UsageSnapshot, bar_width: usize) -> Vec<Span<'static>> {
    let ascii = icons::ascii_mode();
    let mut out = Vec::new();
    for (i, w) in snapshot.windows.iter().enumerate() {
        if i > 0 {
            out.push(Span::raw("  "));
        }
        let color = color_for(w.percent);
        out.push(Span::styled(format!("{} ", w.label), theme::dim()));
        if bar_width > 0 {
            out.extend(bar_spans(w, bar_width, ascii, color));
        }
        out.push(Span::styled(
            format!("{}{:.0}%", if bar_width > 0 { " " } else { "" }, w.percent),
            Style::new().fg(color),
        ));
        if let Some(d) = w.resets_in {
            out.push(Span::styled(
                format!(" {}{}", reset_glyph(ascii), format_countdown(d)),
                theme::dim(),
            ));
        }
    }
    if snapshot.stale {
        out.push(Span::styled(" (viejo)", theme::dim()));
    }
    out
}

/// Display width of the bar at `bar_width`.
pub fn width(snapshot: &UsageSnapshot, bar_width: usize) -> u16 {
    Line::from(spans(snapshot, bar_width)).width() as u16
}

/// Draws the bar right-aligned in `area`; draws nothing when it does not fit.
#[allow(dead_code)]
pub fn render_bar(frame: &mut Frame, area: Rect, snapshot: &UsageSnapshot) {
    render_bar_width(frame, area, snapshot, BAR_WIDTH);
}

pub fn render_bar_width(frame: &mut Frame, area: Rect, snapshot: &UsageSnapshot, bar: usize) {
    if snapshot.windows.is_empty() {
        return;
    }
    let line = Line::from(spans(snapshot, bar));
    let w = line.width() as u16;
    if w > area.width {
        return;
    }
    let target = Rect::new(area.right() - w, area.y, w, 1.min(area.height));
    frame.render_widget(Paragraph::new(line), target);
}

/// Usage of one agent kind, `None` when the agent shows no bar (feature 080).
pub type UsageLookup<'a> = &'a dyn Fn(&str) -> Option<UsageSnapshot>;

/// Lookup for views that show no usage (tests).
#[cfg(test)]
pub fn no_usage(_agent: &str) -> Option<UsageSnapshot> {
    None
}

/// One-window snapshot for render tests of the views that take a `UsageLookup`.
#[cfg(test)]
pub fn sample(percent: f32, stale: bool) -> UsageSnapshot {
    UsageSnapshot {
        windows: vec![UsageWindow {
            label: "5h".into(),
            percent,
            resets_in: None,
            cap_percent: None,
        }],
        stale,
    }
}

/// Draws the bar at the right end of `row`, after the `used` cells the row already
/// shows, in the widest of `BAR_WIDTH`, 5 or 0 cells that fits. Nothing is drawn
/// when not even the labels fit. `base` styles the cells around the bar (e.g. a
/// selected row's background).
pub fn render_after(
    frame: &mut Frame,
    row: Rect,
    used: u16,
    snapshot: &UsageSnapshot,
    base: Style,
) {
    if row.height == 0 || snapshot.windows.is_empty() {
        return;
    }
    let start = row.x.saturating_add(used).saturating_add(1);
    let free = Rect::new(start, row.y, row.right().saturating_sub(start), 1);
    let Some(bar) = [BAR_WIDTH, 5, 0]
        .into_iter()
        .find(|&b| width(snapshot, b) <= free.width)
    else {
        return;
    };
    let line = Line::from(spans(snapshot, bar));
    let w = line.width() as u16;
    let target = Rect::new(free.right() - w, row.y, w, 1);
    frame.render_widget(Paragraph::new(line).style(base), target);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    struct Fake(Mutex<Option<UsageSnapshot>>);
    impl UsageSource for Fake {
        fn read(&self) -> Option<UsageSnapshot> {
            self.0.lock().unwrap().clone()
        }
    }

    fn snap(a: f32, b: f32) -> UsageSnapshot {
        UsageSnapshot {
            windows: vec![
                UsageWindow {
                    label: "5h".into(),
                    percent: a,
                    resets_in: Some(Duration::from_secs(2 * 3600 + 10 * 60)),
                    cap_percent: None,
                },
                UsageWindow {
                    label: "7d".into(),
                    percent: b,
                    resets_in: Some(Duration::from_secs(13 * 3600)),
                    cap_percent: None,
                },
            ],
            stale: false,
        }
    }

    fn text(s: &UsageSnapshot) -> String {
        spans(s, BAR_WIDTH)
            .iter()
            .map(|x| x.content.to_string())
            .collect()
    }

    #[test]
    fn countdown_formats() {
        assert_eq!(
            format_countdown(Duration::from_secs(2 * 3600 + 600)),
            "2h10m"
        );
        assert_eq!(format_countdown(Duration::from_secs(13 * 3600)), "13h");
        assert_eq!(format_countdown(Duration::from_secs(45 * 60)), "45m");
        assert_eq!(format_countdown(Duration::from_secs(5)), "<1m");
        assert_eq!(format_countdown(Duration::from_secs(72 * 3600)), "3d");
    }

    #[test]
    fn percent_and_countdown_in_text() {
        let t = icons::with_ascii(false, || text(&snap(45.0, 86.0)));
        assert!(t.contains("5h "), "{t}");
        assert!(t.contains("45%") && t.contains("86%"), "{t}");
        assert!(t.contains("⟳2h10m") && t.contains("⟳13h"), "{t}");
    }

    #[test]
    fn color_thresholds() {
        assert_eq!(color_for(0.0), theme::STATUS_RUNNING);
        assert_eq!(color_for(59.9), theme::STATUS_RUNNING);
        assert_eq!(color_for(60.0), theme::STATUS_IDLE);
        assert_eq!(color_for(84.9), theme::STATUS_IDLE);
        assert_eq!(color_for(85.0), theme::STATUS_ERROR);
        let s = icons::with_ascii(false, || spans(&snap(40.0, 85.0), 10));
        let colors: Vec<_> = s.iter().filter_map(|x| x.style.fg).collect();
        assert!(colors.contains(&theme::STATUS_RUNNING) && colors.contains(&theme::STATUS_ERROR));
    }

    #[test]
    fn bar_glyphs() {
        assert_eq!(bar_text(0.0, 10, false), "░░░░░░░░░░");
        assert_eq!(bar_text(100.0, 10, false), "██████████");
        assert_eq!(bar_text(45.0, 10, false), "████▌░░░░░");
        assert_eq!(bar_text(40.0, 10, true), "####------");
        assert_eq!(bar_text(250.0, 4, true), "####");
    }

    #[test]
    fn ascii_mode_has_no_unicode() {
        let t = icons::with_ascii(true, || text(&snap(45.0, 86.0)));
        assert!(t.is_ascii(), "{t}");
        assert!(t.contains('#') && t.contains('-'));
    }

    #[test]
    fn render_draws_and_empty_draws_nothing() {
        let mut term = Terminal::new(TestBackend::new(80, 1)).unwrap();
        term.draw(|f| render_bar(f, f.area(), &snap(40.0, 85.0)))
            .unwrap();
        let row: String = (0..80)
            .map(|x| term.backend().buffer()[(x, 0)].symbol().to_string())
            .collect();
        assert!(row.contains("40%") && row.contains("85%"), "{row}");
        let mut term = Terminal::new(TestBackend::new(80, 1)).unwrap();
        term.draw(|f| render_bar(f, f.area(), &UsageSnapshot::default()))
            .unwrap();
        let row: String = (0..80)
            .map(|x| term.backend().buffer()[(x, 0)].symbol().to_string())
            .collect();
        assert!(row.trim().is_empty());
    }

    #[test]
    fn monitor_picks_up_new_values() {
        let fake = Arc::new(Fake(Mutex::new(None)));
        let m = UsageMonitor::start(fake.clone(), Duration::from_millis(10));
        thread::sleep(Duration::from_millis(60));
        assert!(m.snapshot().is_none());
        *fake.0.lock().unwrap() = Some(snap(40.0, 85.0));
        let mut got = None;
        for _ in 0..100 {
            got = m.snapshot();
            if got.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(got, Some(snap(40.0, 85.0)));
    }

    #[test]
    fn subscription_agents() {
        assert!(is_subscription_agent("claude-code"));
        assert!(is_subscription_agent("Codex"));
        assert!(!is_subscription_agent("strata"));
        assert!(!is_subscription_agent("opencode"));
        assert!(!is_subscription_agent("pi"));
    }

    fn row_text(term: &Terminal<TestBackend>, width: u16) -> String {
        (0..width)
            .map(|x| term.backend().buffer()[(x, 0)].symbol().to_string())
            .collect()
    }

    #[test]
    fn render_after_fits_the_widest_bar_after_the_row_text() {
        icons::with_ascii(true, || {
            let s = snap(40.0, 85.0);
            // Full bar (48 cells) fits after 10 used cells: right-aligned, 11 cells blank before it.
            let mut term = Terminal::new(TestBackend::new(60, 1)).unwrap();
            term.draw(|f| render_after(f, f.area(), 10, &s, Style::new()))
                .unwrap();
            let row = row_text(&term, 60);
            assert!(row.starts_with(" ".repeat(10).as_str()), "{row:?}");
            assert!(
                row.contains("#---") && row.trim_end().ends_with("13h"),
                "{row:?}"
            );
            // 29 free cells: no 10-cell bar, the 0-cell labels fit (26 cells).
            let mut term = Terminal::new(TestBackend::new(40, 1)).unwrap();
            term.draw(|f| render_after(f, f.area(), 10, &s, Style::new()))
                .unwrap();
            let row = row_text(&term, 40);
            assert!(row.contains("85%") && !row.contains('#'), "{row:?}");
            // One free cell: nothing.
            let mut term = Terminal::new(TestBackend::new(12, 1)).unwrap();
            term.draw(|f| render_after(f, f.area(), 10, &s, Style::new()))
                .unwrap();
            assert!(row_text(&term, 12).trim().is_empty());
            // No data: nothing at all.
            let mut term = Terminal::new(TestBackend::new(60, 1)).unwrap();
            term.draw(|f| render_after(f, f.area(), 0, &UsageSnapshot::default(), Style::new()))
                .unwrap();
            assert!(row_text(&term, 60).trim().is_empty());
        });
    }

    #[test]
    fn parses_claude_capture() {
        let now = 1_797_430_000;
        let json = r#"{"updated":1797429990000,"five_hour":{"pct":53,"resets_at":1797433200},"seven_day":{"pct":86,"resets_at":1797469200}}"#;
        let s = parse_claude_capture(json, now).unwrap();
        assert_eq!(s.windows.len(), 2);
        assert_eq!(s.windows[0].label, "5h");
        assert_eq!(s.windows[0].percent, 53.0);
        assert_eq!(s.windows[0].resets_in, Some(Duration::from_secs(3200)));
        assert_eq!(s.windows[1].percent, 86.0);
    }

    #[test]
    fn claude_capture_marks_old_data_and_rejects_garbage() {
        let json = r#"{"updated":1000000,"five_hour":{"pct":53,"resets_at":1797433200}}"#;
        let old = parse_claude_capture(json, 1_797_430_000).unwrap();
        assert!(old.stale);
        assert_eq!(old.windows[0].percent, 53.0);
        let fresh = r#"{"updated":1797429990000,"five_hour":{"pct":53}}"#;
        assert!(!parse_claude_capture(fresh, 1_797_430_000).unwrap().stale);
        assert!(parse_claude_capture("not json", 1).is_none());
        assert!(parse_claude_capture("{}", 1).is_none());
    }

    #[test]
    fn claude_capture_past_reset_is_zero_and_raw_fields_work() {
        let json = r#"{"five_hour":{"used_percentage":10,"resets_at":5}}"#;
        let s = parse_claude_capture(json, 100).unwrap();
        assert_eq!(s.windows[0].resets_in, Some(Duration::ZERO));
    }

    #[test]
    fn parses_codex_line() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":0.0,"window_minutes":300,"resets_at":1797436790},"secondary":{"used_percent":19.0,"window_minutes":10080,"resets_at":1797790415}}}}"#;
        let s = parse_codex_line(line, 1_797_430_000).unwrap();
        assert_eq!(s.windows[1].label, "7d");
        assert_eq!(s.windows[1].percent, 19.0);
        assert!(parse_codex_line(r#"{"payload":{}}"#, 0).is_none());
    }

    #[test]
    fn missing_files_give_none() {
        let dir = std::env::temp_dir().join("dragon-usage-missing-xyz");
        assert!(
            ClaudeCodeUsageSource::with_path(dir.join("u.json"))
                .read()
                .is_none()
        );
        assert!(CodexUsageSource::with_root(dir).read().is_none());
    }

    const RATE_LIMIT_EVENT: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1797949800,"rateLimitType":"five_hour","unifiedWindows":{"five_hour":{"utilization":0.03,"resetsAt":1797949800,"status":"allowed"},"seven_day":{"utilization":0.53,"resetsAt":1798074000,"status":"allowed"}}}}"#;

    #[test]
    fn stream_rate_limit_event_gives_both_windows() {
        let v: Value = serde_json::from_str(RATE_LIMIT_EVENT).unwrap();
        let mut store = StreamStore::default();
        store.record(&v, 1_797_940_000);
        let (snap, at) = store.snapshot(1_797_940_000).unwrap();
        assert_eq!(at, 1_797_940_000);
        assert_eq!(snap.windows[0].label, "5h");
        assert!((snap.windows[0].percent - 3.0).abs() < 0.01);
        assert!((snap.windows[1].percent - 53.0).abs() < 0.01);
        assert_eq!(
            snap.windows[1].resets_in,
            Some(Duration::from_secs(134_000))
        );
    }

    #[test]
    fn stream_single_window_event_updates_only_its_window() {
        let mut store = StreamStore::default();
        store.record(&serde_json::from_str(RATE_LIMIT_EVENT).unwrap(), 10);
        let warn = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","rateLimitType":"seven_day","utilization":0.8,"resetsAt":1798074000}}"#;
        store.record(&serde_json::from_str(warn).unwrap(), 20);
        let (snap, at) = store.snapshot(20).unwrap();
        assert_eq!(at, 20);
        assert!((snap.windows[0].percent - 3.0).abs() < 0.01);
        assert!((snap.windows[1].percent - 80.0).abs() < 0.01);
        // Garbage lines change nothing.
        store.record(
            &serde_json::from_str(r#"{"type":"rate_limit_event"}"#).unwrap(),
            30,
        );
        assert_eq!(store.at, 20);
    }

    #[test]
    fn claude_source_prefers_the_fresher_stream_over_the_old_capture() {
        let dir = std::env::temp_dir().join(format!("dragon-usage-089-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("usage.json");
        // Capture from 1970: very old; the stream value is newer.
        fs::write(&file, r#"{"updated":1000000,"five_hour":{"pct":90}}"#).unwrap();
        let store: &'static Mutex<StreamStore> = Box::leak(Box::default());
        let src = ClaudeCodeUsageSource {
            path: Some(file.clone()),
            limit_path: None,
            stream: Some(store),
        };
        let old = src.read().unwrap();
        assert!(old.stale && old.windows[0].percent == 90.0);
        store
            .lock()
            .unwrap()
            .record(&serde_json::from_str(RATE_LIMIT_EVENT).unwrap(), now_secs());
        let live = src.read().unwrap();
        assert!(!live.stale);
        assert!((live.windows[0].percent - 3.0).abs() < 0.01);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn gemini_is_a_subscription_agent_without_a_source() {
        assert!(is_subscription_agent("gemini"));
        assert!(is_subscription_agent("Gemini-CLI"));
        assert!(is_gemini_agent("gemini") && !is_gemini_agent("codex"));
    }

    #[test]
    fn stale_snapshot_draws_the_old_mark_and_fresh_does_not() {
        let fresh = icons::with_ascii(false, || text(&snap(45.0, 86.0)));
        assert!(!fresh.contains("(viejo)"), "{fresh}");
        let mut old = snap(45.0, 86.0);
        old.stale = true;
        let t = icons::with_ascii(false, || text(&old));
        assert!(t.contains("45%") && t.ends_with("(viejo)"), "{t}");
        let mut term = Terminal::new(TestBackend::new(90, 1)).unwrap();
        term.draw(|f| render_bar(f, f.area(), &old)).unwrap();
        let row: String = (0..90)
            .map(|x| term.backend().buffer()[(x, 0)].symbol().to_string())
            .collect();
        assert!(row.contains("(viejo)"), "{row}");
    }

    #[test]
    fn monitor_keeps_the_last_value_marked_old_when_the_source_goes_quiet() {
        let fake = Arc::new(Fake(Mutex::new(Some(snap(40.0, 85.0)))));
        let m = UsageMonitor::start(fake.clone(), Duration::from_millis(10));
        let wait = |want_stale: bool| {
            for _ in 0..100 {
                if m.snapshot().is_some_and(|s| s.stale == want_stale) {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            panic!("never reached stale={want_stale}");
        };
        wait(false);
        *fake.0.lock().unwrap() = None;
        wait(true);
        let kept = m.snapshot().unwrap();
        assert_eq!(kept.windows[0].percent, 40.0);
        // A source that never had data stays empty.
        let never =
            UsageMonitor::start(Arc::new(Fake(Mutex::new(None))), Duration::from_millis(10));
        thread::sleep(Duration::from_millis(60));
        assert!(never.snapshot().is_none());
    }

    #[test]
    fn codex_falls_back_to_an_older_rollout_before_the_first_turn() {
        let root =
            std::env::temp_dir().join(format!("dragon-usage-089-codex-{}", std::process::id()));
        let day = |d: &str| root.join("2026").join("12").join(d);
        fs::create_dir_all(day("20")).unwrap();
        fs::create_dir_all(day("22")).unwrap();
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":12.0,"resets_at":1797436790},"secondary":{"used_percent":19.0,"resets_at":1797790415}}}}"#;
        fs::write(day("20").join("rollout-a.jsonl"), format!("{line}\n")).unwrap();
        // Newest rollout: a chat that has not taken its first turn (no rate_limits yet).
        fs::write(
            day("22").join("rollout-b.jsonl"),
            "{\"type\":\"session_meta\"}\n",
        )
        .unwrap();
        let snap = CodexUsageSource::with_root(root.clone()).read().unwrap();
        assert_eq!(snap.windows[0].percent, 12.0);
        assert!(!snap.stale, "just written");
        fs::remove_dir_all(&root).ok();
    }

    fn local(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Local> {
        use chrono::TimeZone;
        Local.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    fn cap_of(
        json: &str,
        now: DateTime<Local>,
        label: &str,
        resets_in: Option<Duration>,
    ) -> Option<f32> {
        let limits = parse_limits(json).unwrap();
        let mut snap = UsageSnapshot {
            windows: vec![UsageWindow {
                label: label.into(),
                percent: 10.0,
                resets_in,
                cap_percent: None,
            }],
            stale: false,
        };
        apply_caps(&mut snap, &limits, now);
        snap.windows[0].cap_percent
    }

    #[test]
    fn parses_limit_number_and_daily() {
        let l = parse_limits(
            r#"{"five_hour":40,"seven_day":"daily:60","reset_day":"Thu","reset_time":"09:30"}"#,
        )
        .unwrap();
        assert_eq!(l.five_hour, Some(Cap::Fixed(40.0)));
        assert_eq!(l.seven_day, Some(Cap::Daily { max: 60.0 }));
        assert_eq!(l.reset_day, Some(4));
        assert_eq!(l.reset_time, Some((9, 30)));
        let l = parse_limits(r#"{"seven_day":"daily"}"#).unwrap();
        assert_eq!(l.seven_day, Some(Cap::Daily { max: 100.0 }));
        assert_eq!(l.five_hour, None);
    }

    #[test]
    fn malformed_limits_are_none_or_ignored() {
        assert!(parse_limits("not json").is_none());
        assert!(parse_limits("[1,2]").is_none());
        let l = parse_limits(
            r#"{"five_hour":"daily:x","seven_day":true,"reset_day":"xyz","reset_time":"25:00"}"#,
        )
        .unwrap();
        assert_eq!(l, UsageLimits::default());
    }

    #[test]
    fn fixed_cap_sets_marker_value() {
        let now = local(2026, 12, 20, 12, 0);
        assert_eq!(cap_of(r#"{"five_hour":40}"#, now, "5h", None), Some(40.0));
        assert_eq!(cap_of(r#"{"five_hour":40}"#, now, "7d", None), None);
    }

    #[test]
    fn daily_cap_follows_days_until_reset() {
        // 2026-12-20 is a Sunday. Next thursday 00:00 is 3.5 days away: ceil 4, so 100/7*4.
        let now = local(2026, 12, 20, 12, 0);
        let c = cap_of(
            r#"{"seven_day":"daily","reset_day":"thu"}"#,
            now,
            "7d",
            None,
        );
        assert_eq!(c, Some(57.1));
        // daily:50 with 4 days left: 50/7*4.
        let c = cap_of(
            r#"{"seven_day":"daily:50","reset_day":"thu"}"#,
            now,
            "7d",
            None,
        );
        assert_eq!(c, Some(28.6));
        // Reset is tomorrow (1 day left): full budget.
        let wed = local(2026, 12, 23, 12, 0);
        let c = cap_of(
            r#"{"seven_day":"daily:50","reset_day":"thu"}"#,
            wed,
            "7d",
            None,
        );
        assert_eq!(c, Some(50.0));
        // Same weekday, time already passed: next week, 7 days left, one seventh.
        let c = cap_of(
            r#"{"seven_day":"daily","reset_day":"sun","reset_time":"00:00"}"#,
            now,
            "7d",
            None,
        );
        assert_eq!(c, Some(14.3));
    }

    #[test]
    fn daily_without_any_reset_has_no_cap() {
        let now = local(2026, 12, 20, 12, 0);
        assert_eq!(cap_of(r#"{"seven_day":"daily"}"#, now, "7d", None), None);
        // No reset_day: the live reset of the window is used.
        let live = Some(Duration::from_secs(3 * 86400 + 12 * 3600));
        let c = cap_of(r#"{"seven_day":"daily"}"#, now, "7d", live);
        assert_eq!(c, Some(57.1));
    }

    #[test]
    fn marker_cell_position_and_clamp() {
        assert_eq!(marker_cell(50.0, 10), Some(5));
        assert_eq!(marker_cell(0.0, 10), Some(0));
        assert_eq!(marker_cell(100.0, 10), Some(9));
        assert_eq!(marker_cell(250.0, 10), Some(9));
        assert_eq!(marker_cell(-5.0, 10), Some(0));
        assert_eq!(marker_cell(45.0, 5), Some(2));
        assert_eq!(marker_cell(50.0, 0), None);
        assert_eq!(marker_cell(f32::NAN, 10), None);
    }

    #[test]
    fn marker_is_drawn_in_the_cap_cell() {
        let mut s = snap(40.0, 0.0);
        s.windows[0].cap_percent = Some(50.0);
        s.windows[1].cap_percent = None;
        let t = icons::with_ascii(true, || text(&s));
        assert!(t.contains("####-|----"), "{t}");
        assert_eq!(t.matches('|').count(), 1, "{t}");
        let mut s = snap(45.0, 0.0);
        s.windows[0].cap_percent = Some(80.0);
        let t = icons::with_ascii(false, || text(&s));
        assert!(t.contains("████▌░░░│░"), "{t}");
        // Marker keeps the bar width, so the layout width does not change.
        let plain = snap(45.0, 0.0);
        assert_eq!(width(&s, BAR_WIDTH), width(&plain, BAR_WIDTH));
    }

    #[test]
    fn marker_is_white_and_bold() {
        let mut s = snap(40.0, 0.0);
        s.windows[0].cap_percent = Some(50.0);
        let spans = icons::with_ascii(false, || spans(&s, BAR_WIDTH));
        let m = spans.iter().find(|x| x.content == "│").unwrap();
        assert_eq!(m.style.fg, Some(theme::CAP_MARKER));
        assert!(m.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn no_cap_no_marker() {
        let t = icons::with_ascii(true, || text(&snap(40.0, 85.0)));
        assert!(!t.contains('|'), "{t}");
    }

    #[test]
    fn claude_source_reads_caps_from_limit_file() {
        let dir = std::env::temp_dir().join("dragon-usage-cap-test");
        fs::create_dir_all(&dir).unwrap();
        let usage = dir.join("usage.json");
        let limit = dir.join("usage-limit.json");
        let future = now_secs() + 3600;
        fs::write(
            &usage,
            format!(r#"{{"five_hour":{{"pct":40,"resets_at":{future}}}}}"#),
        )
        .unwrap();
        let src = ClaudeCodeUsageSource::with_paths(usage.clone(), limit.clone());
        // No limit file: no marker, no panic.
        assert_eq!(src.read().unwrap().windows[0].cap_percent, None);
        fs::write(&limit, r#"{"five_hour":50}"#).unwrap();
        assert_eq!(src.read().unwrap().windows[0].cap_percent, Some(50.0));
        fs::write(&limit, "{broken").unwrap();
        assert_eq!(src.read().unwrap().windows[0].cap_percent, None);
        let _ = fs::remove_dir_all(&dir);
    }
}
