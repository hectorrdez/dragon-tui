//! Subscription usage bar (feature 035).
//!
//! Sources are read-only and local; no network, no credentials:
//! - Claude Code: `~/.claude/usage.json`, written by the usage-budget statusline capture
//!   (`five_hour` / `seven_day` with `pct` and `resets_at`, epoch seconds).
//! - Codex: the newest rollout under `~/.codex/sessions`, last `rate_limits` entry
//!   (`primary` = 5 h, `secondary` = 7 d; `used_percent`, `resets_at`).
//!
//! No data (file missing, stale, malformed) means no bar; nothing here panics or blocks the UI.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use serde_json::Value;

use crate::{icons, theme};

/// How often the monitor re-reads its source.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
/// Captured data older than this is ignored (the statusline stopped updating).
const MAX_AGE: Duration = Duration::from_secs(30 * 60);
/// Cells of the full-size bar.
pub const BAR_WIDTH: usize = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct UsageWindow {
    pub label: String,
    pub percent: f32,
    pub resets_in: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UsageSnapshot {
    pub windows: Vec<UsageWindow>,
}

pub trait UsageSource: Send + Sync {
    fn read(&self) -> Option<UsageSnapshot>;
}

/// Agents billed through a subscription show the bar; local or pay-per-use ones do not.
pub fn is_subscription_agent(agent: &str) -> bool {
    let lower = agent.to_ascii_lowercase();
    lower.contains("claude") || lower.contains("codex")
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
    })
}

/// Parses the usage-budget capture file. Pure: `now` is epoch seconds.
pub fn parse_claude_capture(json: &str, now: u64) -> Option<UsageSnapshot> {
    let v: Value = serde_json::from_str(json).ok()?;
    if let Some(updated_ms) = v.get("updated").and_then(Value::as_f64) {
        let age = now.saturating_sub((updated_ms / 1000.0) as u64);
        if age > MAX_AGE.as_secs() {
            return None;
        }
    }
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
    (!windows.is_empty()).then_some(UsageSnapshot { windows })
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
    (!windows.is_empty()).then_some(UsageSnapshot { windows })
}

pub struct ClaudeCodeUsageSource {
    path: Option<PathBuf>,
}

impl ClaudeCodeUsageSource {
    pub fn new() -> Self {
        Self {
            path: home().map(|h| h.join(".claude").join("usage.json")),
        }
    }

    #[allow(dead_code)]
    pub fn with_path(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }
}

impl UsageSource for ClaudeCodeUsageSource {
    fn read(&self) -> Option<UsageSnapshot> {
        let text = fs::read_to_string(self.path.as_ref()?).ok()?;
        parse_claude_capture(&text, now_secs())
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

/// Newest `.jsonl` under `dir` (dated folders sort lexically), searched newest first.
fn newest_rollout(dir: &Path, depth: usize) -> Option<PathBuf> {
    let mut entries: Vec<_> = fs::read_dir(dir).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries.into_iter().rev() {
        let p = e.path();
        if depth == 0 {
            if p.extension().is_some_and(|x| x == "jsonl") {
                return Some(p);
            }
        } else if p.is_dir()
            && let Some(found) = newest_rollout(&p, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

impl UsageSource for CodexUsageSource {
    fn read(&self) -> Option<UsageSnapshot> {
        let file = newest_rollout(self.root.as_ref()?, 3)?;
        let mut f = fs::File::open(&file).ok()?;
        let len = f.metadata().ok()?.len();
        let tail = 512 * 1024;
        f.seek(SeekFrom::Start(len.saturating_sub(tail))).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        let now = now_secs();
        text.lines()
            .rev()
            .filter(|l| l.contains("rate_limits"))
            .find_map(|l| parse_codex_line(l, now))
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
                    *guard = snap;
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
            out.push(Span::styled(
                bar_text(w.percent, bar_width, ascii),
                Style::new().fg(color),
            ));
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
                },
                UsageWindow {
                    label: "7d".into(),
                    percent: b,
                    resets_in: Some(Duration::from_secs(13 * 3600)),
                },
            ],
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
    fn claude_capture_rejects_stale_and_garbage() {
        let json = r#"{"updated":1000000,"five_hour":{"pct":53,"resets_at":1797433200}}"#;
        assert!(parse_claude_capture(json, 1_797_430_000).is_none());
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
}
