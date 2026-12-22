//! Bottom viewer of Enrage (feature 042): tabs that show an agent session
//! (live detail + transcript, via `interact::render_session`) or a read-only
//! file with line numbers and scroll.
//!
//! Files are only read when their canonical path lies inside the project root.

use std::cell::{Cell, Ref, RefCell};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::actions::resolve_in_cwd;
use crate::icons::{self, Icon};
use crate::interact::{self, Interact};
use crate::markdown;
use crate::text_input::is_text_key;
use crate::theme;

/// Biggest file shown; longer files are cut and flagged.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Bytes inspected for a NUL to tell binaries from text.
const BINARY_SNIFF: usize = 8192;

pub const KEY_HINTS: &str = " [ ] tabs   w cerrar tab   Ctrl+O abrir ruta   Arriba/Abajo PgUp/PgDn Home/End desplazar   Tab foco   Esc salir";

/// Where a feature tab reads its markdown from, and the file time it last read.
#[derive(Debug)]
pub struct FeatureSource {
    /// Pipeline card id of the feature.
    pub feature: String,
    root: PathBuf,
    rel: String,
    mtime: Option<SystemTime>,
}

/// Read-only text of a file tab. Feature tabs (`feature` set) show their
/// markdown rendered; other tabs show the raw lines with numbers.
#[derive(Debug)]
pub struct Doc {
    pub lines: Vec<String>,
    pub scroll: usize,
    /// Warning shown in the tab (e.g. the file was truncated).
    pub note: Option<String>,
    pub feature: Option<FeatureSource>,
    /// Rows shown by the last render; sizes page jumps.
    height: Cell<usize>,
    /// Width of the body drawn last; markdown wraps to it.
    width: Cell<usize>,
    /// Markdown rendering of `lines`, valid while `md_width` matches.
    md: RefCell<Vec<Line<'static>>>,
    md_width: Cell<Option<usize>>,
}

impl Doc {
    fn new(text: &str, note: Option<String>) -> Self {
        Self::build(text, note, None)
    }

    fn build(text: &str, note: Option<String>, feature: Option<FeatureSource>) -> Self {
        Self {
            lines: text
                .split('\n')
                .map(|l| l.trim_end_matches('\r').replace('\t', "    "))
                .collect(),
            scroll: 0,
            note,
            feature,
            height: Cell::new(20),
            width: Cell::new(80),
            md: RefCell::new(Vec::new()),
            md_width: Cell::new(None),
        }
    }

    /// Markdown lines of the text wrapped to `width`, rendered on first use
    /// and again whenever the width or the text changes.
    fn rendered(&self, width: usize) -> Ref<'_, Vec<Line<'static>>> {
        let width = width.max(1);
        if self.md_width.get() != Some(width) {
            *self.md.borrow_mut() = markdown::render(&self.lines.join("\n"), width);
            self.md_width.set(Some(width));
        }
        self.md.borrow()
    }

    /// Number of rows the content takes at the width of the last render.
    fn rows(&self) -> usize {
        if self.feature.is_some() {
            self.rendered(self.width.get()).len()
        } else {
            self.lines.len()
        }
    }

    fn max_scroll(&self) -> usize {
        self.rows().saturating_sub(self.height.get().max(1))
    }

    /// Re-reads a feature tab when its file changed since it was read. The
    /// scroll is kept, or follows the end when the view was at the end.
    fn refresh(&mut self) {
        let fresh = {
            let Some(src) = &self.feature else { return };
            if file_mtime(&src.root, &src.rel) == src.mtime {
                return;
            }
            feature_doc(&src.root, &src.feature, &src.rel)
        };
        let max_before = self.max_scroll();
        self.lines = fresh.lines;
        self.note = fresh.note;
        self.feature = fresh.feature;
        self.md_width.set(None);
        self.scroll = scroll_after_reload(self.scroll, max_before, self.max_scroll());
    }

    /// Moves the view `lines` towards the top, never above line 0.
    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_sub(lines);
    }

    /// Moves the view `lines` towards the end, never past the last page.
    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_add(lines).min(self.max_scroll());
    }

    fn handle_key(&mut self, code: KeyCode) {
        let page = self.height.get().max(1);
        match code {
            KeyCode::Up => self.scroll_up(1),
            KeyCode::Down => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(page),
            KeyCode::PageDown => self.scroll_down(page),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.max_scroll(),
            _ => {}
        }
    }
}

#[derive(Debug)]
pub enum Content {
    /// Live session of the pool instance with this id.
    Agent(String),
    File(Doc),
}

#[derive(Debug)]
pub struct Tab {
    /// Identity used to deduplicate (`agent:id`, `file:<canonical path>`, `text:title`).
    pub key: String,
    pub title: String,
    pub content: Content,
    /// Agent tab whose instance is gone but is kept because it is active.
    pub closed: bool,
}

/// What the path prompt did with a key.
#[derive(Debug, PartialEq, Eq)]
pub enum PromptOutcome {
    Pending,
    Cancel,
    Submit(String),
}

#[derive(Debug, Default)]
pub struct EnrageViewer {
    pub tabs: Vec<Tab>,
    pub active: usize,
    prompt: Option<String>,
}

impl EnrageViewer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// Instance id of the active tab when it is an agent.
    pub fn active_agent(&self) -> Option<&str> {
        match &self.active_tab()?.content {
            Content::Agent(id) => Some(id),
            Content::File(_) => None,
        }
    }

    /// Opens (or focuses, never duplicating) the tab of instance `id`.
    pub fn open_agent(&mut self, id: &str) {
        let key = format!("agent:{id}");
        if !self.focus_key(&key) {
            self.tabs.push(Tab {
                key,
                title: id.to_string(),
                content: Content::Agent(id.to_string()),
                closed: false,
            });
            self.active = self.tabs.len() - 1;
        }
    }

    /// Opens a file of the project. `raw` is relative to `root` (or absolute
    /// inside it). Errors: missing, outside the root, not a file, binary.
    pub fn open_file(&mut self, root: &Path, raw: &str) -> Result<(), String> {
        let real = resolve_in_cwd(root, raw)?;
        let key = format!("file:{}", real.display());
        if self.focus_key(&key) {
            return Ok(());
        }
        let meta = fs::metadata(&real).map_err(|e| format!("no se pudo leer {raw}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("no es un archivo: {raw}"));
        }
        let (text, note) = read_text(&real, raw)?;
        let title = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw.to_string());
        self.tabs.push(Tab {
            key,
            title,
            content: Content::File(Doc::new(&text, note)),
            closed: false,
        });
        self.active = self.tabs.len() - 1;
        Ok(())
    }

    /// Opens (or focuses) the tab of feature `feature` showing its file `rel`
    /// under `root`, as rendered markdown. A missing or unreadable file gives an
    /// empty tab with a note, never an error. Changes are picked up by
    /// `refresh_features`.
    pub fn open_feature(&mut self, root: &Path, feature: &str, rel: &str) {
        let key = format!("feature:{feature}");
        if self.focus_key(&key) {
            return;
        }
        let title = Path::new(rel)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| rel.to_string());
        self.tabs.push(Tab {
            key,
            title,
            content: Content::File(feature_doc(root, feature, rel)),
            closed: false,
        });
        self.active = self.tabs.len() - 1;
    }

    /// Re-reads every feature tab whose file changed. Called once per frame.
    pub fn refresh_features(&mut self) {
        for tab in &mut self.tabs {
            if let Content::File(doc) = &mut tab.content {
                doc.refresh();
            }
        }
    }

    /// Pipeline id of the feature shown by the active tab, if it is a feature.
    pub fn active_feature(&self) -> Option<&str> {
        match &self.active_tab()?.content {
            Content::File(doc) => doc.feature.as_ref().map(|s| s.feature.as_str()),
            Content::Agent(_) => None,
        }
    }

    /// Opens (or replaces) a tab holding `text` under `title` (output of a block).
    pub fn open_text(&mut self, title: &str, text: &str) {
        let key = format!("text:{title}");
        let name = Path::new(title)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| title.to_string());
        let doc = Doc::new(text, None);
        match self.tabs.iter().position(|t| t.key == key) {
            Some(index) => {
                self.tabs[index].content = Content::File(doc);
                self.active = index;
            }
            None => {
                self.tabs.push(Tab {
                    key,
                    title: name,
                    content: Content::File(doc),
                    closed: false,
                });
                self.active = self.tabs.len() - 1;
            }
        }
    }

    fn focus_key(&mut self, key: &str) -> bool {
        match self.tabs.iter().position(|t| t.key == key) {
            Some(index) => {
                self.active = index;
                true
            }
            None => false,
        }
    }

    /// Closes the active tab.
    pub fn close_active(&mut self) {
        if self.active < self.tabs.len() {
            self.tabs.remove(self.active);
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
    }

    /// Moves to the next (or previous) tab, wrapping around.
    pub fn cycle(&mut self, forward: bool) {
        let len = self.tabs.len();
        if len == 0 {
            return;
        }
        self.active = if forward {
            (self.active + 1) % len
        } else {
            (self.active + len - 1) % len
        };
    }

    /// Drops agent tabs whose instance no longer satisfies `alive`, except the
    /// active one: that stays, marked closed, until the user leaves it.
    pub fn retain_agents(&mut self, alive: impl Fn(&str) -> bool) {
        let active_key = self.active_tab().map(|t| t.key.clone());
        self.tabs.retain_mut(|t| {
            let Content::Agent(id) = &t.content else {
                return true;
            };
            if alive(id) {
                t.closed = false;
                return true;
            }
            t.closed = true;
            Some(&t.key) == active_key.as_ref()
        });
        self.active = active_key
            .and_then(|k| self.tabs.iter().position(|t| t.key == k))
            .unwrap_or_else(|| self.active.min(self.tabs.len().saturating_sub(1)));
    }

    /// Selects the tab drawn under column `x` of the tab row (relative to its start).
    pub fn select_tab_at(&mut self, x: u16) -> bool {
        let mut start = 0usize;
        for (index, tab) in self.tabs.iter().enumerate() {
            let width = tab_label(tab, false).chars().count();
            if (x as usize) >= start && (x as usize) < start + width {
                self.active = index;
                return true;
            }
            start += width + 1;
        }
        false
    }

    /// Keys while the viewer has the focus: `w` closes the tab, scroll keys
    /// move a file. Returns true when consumed.
    pub fn handle_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Char('w') => {
                self.close_active();
                true
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                if let Some(Tab {
                    content: Content::File(doc),
                    ..
                }) = self.tabs.get_mut(self.active)
                {
                    doc.handle_key(code);
                }
                true
            }
            _ => false,
        }
    }

    pub fn prompting(&self) -> bool {
        self.prompt.is_some()
    }

    /// Pasted text goes to the file path prompt, on one line (feature 070).
    pub fn paste(&mut self, text: &str) -> bool {
        match self.prompt.as_mut() {
            Some(buf) => crate::text_input::paste_line(buf, text),
            None => false,
        }
    }

    pub fn open_prompt(&mut self) {
        self.prompt = Some(String::new());
    }

    pub fn prompt_key(&mut self, key: KeyEvent) -> PromptOutcome {
        let Some(text) = self.prompt.as_mut() else {
            return PromptOutcome::Cancel;
        };
        match key.code {
            KeyCode::Esc => {
                self.prompt = None;
                return PromptOutcome::Cancel;
            }
            KeyCode::Enter => {
                let path = std::mem::take(text);
                self.prompt = None;
                return PromptOutcome::Submit(path);
            }
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) if is_text_key(&key).is_some() => text.push(c),
            _ => {}
        }
        PromptOutcome::Pending
    }
}

/// Text of a tab. `marked` (the agent waits for the user, 085) swaps the
/// leading space for `!`, so the width and the click hit test stay the same.
fn tab_label(tab: &Tab, marked: bool) -> String {
    let lead = if marked { '!' } else { ' ' };
    if tab.closed {
        format!("{lead}{} (cerrado) ", tab.title)
    } else {
        format!("{lead}{} ", tab.title)
    }
}

/// Text of a file for the viewer: at most `MAX_FILE_BYTES`, never a binary.
/// Returns the text and a note when it was cut. `raw` names the file in errors.
fn read_text(real: &Path, raw: &str) -> Result<(String, Option<String>), String> {
    let mut data = Vec::new();
    File::open(real)
        .and_then(|f| f.take(MAX_FILE_BYTES + 1).read_to_end(&mut data))
        .map_err(|e| format!("no se pudo leer {raw}: {e}"))?;
    if data.iter().take(BINARY_SNIFF).any(|b| *b == 0) {
        return Err(format!("archivo binario, no se muestra: {raw}"));
    }
    let truncated = data.len() as u64 > MAX_FILE_BYTES;
    if truncated {
        data.truncate(MAX_FILE_BYTES as usize);
    }
    let note = truncated.then(|| format!("truncado a {} KB", MAX_FILE_BYTES / 1024));
    Ok((String::from_utf8_lossy(&data).into_owned(), note))
}

/// Canonical path of the regular file `rel` under `root`. None when it does
/// not exist, is not a file, or lies outside `root`.
fn feature_path(root: &Path, rel: &str) -> Option<PathBuf> {
    resolve_in_cwd(root, rel).ok().filter(|p| p.is_file())
}

fn mtime_of(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Modification time of feature file `rel`; None while it is missing.
fn file_mtime(root: &Path, rel: &str) -> Option<SystemTime> {
    feature_path(root, rel).and_then(|p| mtime_of(&p))
}

/// Feature tab for `rel` under `root`: its markdown, or an empty doc with a
/// note when the file is missing or cannot be read.
fn feature_doc(root: &Path, feature: &str, rel: &str) -> Doc {
    let path = feature_path(root, rel);
    let mtime = path.as_deref().and_then(mtime_of);
    let (text, note) = match path.as_deref() {
        None => (String::new(), Some(format!("aun no existe: {rel}"))),
        Some(real) => read_text(real, rel).unwrap_or_else(|e| (String::new(), Some(e))),
    };
    let source = FeatureSource {
        feature: feature.to_string(),
        root: root.to_path_buf(),
        rel: rel.to_string(),
        mtime,
    };
    Doc::build(&text, note, Some(source))
}

/// Scroll after a feature file was re-read: a view at the end follows the new
/// end; any other view keeps its line, clamped to the new length.
pub fn scroll_after_reload(scroll: usize, old_max: usize, new_max: usize) -> usize {
    if scroll >= old_max {
        new_max
    } else {
        scroll.min(new_max)
    }
}

/// Tabs row, content and open-path prompt rows of the viewer drawn in `area`
/// (inside its border). Shared by `render` and the mouse hit test.
pub(crate) fn parts(viewer: &EnrageViewer, area: Rect) -> [Rect; 3] {
    let inner = theme::panel_block(Line::default(), false).inner(area);
    let prompt_rows = u16::from(viewer.prompting() && inner.height > 2);
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(prompt_rows),
    ])
    .areas(inner)
}

/// Draws the viewer panel (tabs row + content) into `area`. `usage` gives the
/// usage bar of each session's agent (feature 080).
pub fn render(
    frame: &mut Frame,
    area: Rect,
    viewer: &EnrageViewer,
    interact: &Interact,
    focused: bool,
    cwd: &Path,
    usage: crate::usage::UsageLookup,
) {
    let block = theme::panel_block(
        theme::panel_title(Icon::View, "Visor", Some(viewer.tabs.len()), focused),
        focused,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let [tabs_area, content, prompt_area] = parts(viewer, area);

    let mut spans: Vec<Span> = Vec::new();
    for (index, tab) in viewer.tabs.iter().enumerate() {
        let marked = match &tab.content {
            Content::Agent(id) => interact.orch.escalation(id).is_some(),
            Content::File(_) => false,
        };
        let style = if marked {
            Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD)
        } else if index == viewer.active {
            theme::selected_row_style()
        } else {
            theme::dim()
        };
        spans.push(Span::styled(tab_label(tab, marked), style));
        spans.push(Span::raw(" "));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), tabs_area);

    match viewer.active_tab().map(|t| &t.content) {
        None => frame.render_widget(
            crate::wrap::paragraph(Line::styled(
                " Sin elementos: v abre la tarjeta, Ctrl+O una ruta, [ ] elige un agente",
                theme::dim(),
            )),
            content,
        ),
        Some(Content::Agent(id)) => {
            interact::render_session(frame, content, interact, id, cwd, usage)
        }
        Some(Content::File(doc)) => render_doc(frame, content, doc),
    }

    if let Some(text) = &viewer.prompt {
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("Abrir ruta: {text}_"),
                Style::new().fg(theme::ACCENT),
            )),
            prompt_area,
        );
    }
}

fn render_doc(frame: &mut Frame, area: Rect, doc: &Doc) {
    let note_rows = u16::from(doc.note.is_some() && area.height > 1);
    let [note_area, body] =
        Layout::vertical([Constraint::Length(note_rows), Constraint::Fill(1)]).areas(area);
    if let Some(note) = &doc.note {
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!(" aviso: {note}"),
                Style::new().fg(theme::STATUS_IDLE),
            )),
            note_area,
        );
    }
    doc.height.set(body.height as usize);
    doc.width.set(body.width as usize);
    if doc.feature.is_some() {
        let start = doc.scroll.min(doc.max_scroll());
        let lines: Vec<Line<'static>> = doc
            .rendered(body.width as usize)
            .iter()
            .skip(start)
            .take(body.height as usize)
            .cloned()
            .collect();
        frame.render_widget(Paragraph::new(lines), body);
        return;
    }
    let digits = doc.lines.len().to_string().len();
    let text_width = (body.width as usize).saturating_sub(digits + 3);
    let start = doc.scroll.min(doc.max_scroll());
    let lines: Vec<Line> = doc
        .lines
        .iter()
        .enumerate()
        .skip(start)
        .take(body.height as usize)
        .map(|(i, text)| {
            let shown: String = text.chars().take(text_width).collect();
            Line::from(vec![
                Span::styled(format!("{:>digits$} ", i + 1), theme::dim()),
                Span::styled(
                    format!("{} ", icons::g(Icon::Bar)),
                    Style::new().fg(theme::BORDER_UNFOCUSED),
                ),
                Span::styled(shown, Style::new().fg(theme::TEXT)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), body);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir =
                std::env::temp_dir().join(format!("dragon-tui-eviewer-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn agent_tabs_open_dedupe_cycle_and_close() {
        let mut v = EnrageViewer::new();
        v.open_agent("programador-1");
        v.open_agent("tester-1");
        v.open_agent("programador-1");
        assert_eq!(v.tabs.len(), 2, "deduplicated");
        assert_eq!(v.active_agent(), Some("programador-1"));
        v.cycle(true);
        assert_eq!(v.active_agent(), Some("tester-1"));
        v.cycle(true);
        assert_eq!(v.active_agent(), Some("programador-1"), "wraps");
        v.cycle(false);
        assert_eq!(v.active_agent(), Some("tester-1"));
        assert!(v.handle_key(KeyCode::Char('w')));
        assert_eq!(v.tabs.len(), 1);
        assert_eq!(v.active_agent(), Some("programador-1"));
        v.close_active();
        v.close_active();
        assert!(v.tabs.is_empty());
        v.cycle(true);
    }

    #[test]
    fn open_text_file_dedupes_by_canonical_path() {
        let dir = TempDir::new();
        fs::write(dir.0.join("a.md"), "uno\ndos\n").unwrap();
        let mut v = EnrageViewer::new();
        v.open_file(&dir.0, "a.md").unwrap();
        v.open_file(&dir.0, "./a.md").unwrap();
        assert_eq!(v.tabs.len(), 1);
        let Content::File(doc) = &v.tabs[0].content else {
            panic!("file tab expected");
        };
        assert_eq!(doc.lines[..2], ["uno", "dos"]);
        assert!(doc.note.is_none());
        assert_eq!(v.tabs[0].title, "a.md");
    }

    #[test]
    fn large_file_is_truncated_with_note() {
        let dir = TempDir::new();
        let big = vec![b'a'; MAX_FILE_BYTES as usize + 500];
        fs::write(dir.0.join("big.txt"), big).unwrap();
        let mut v = EnrageViewer::new();
        v.open_file(&dir.0, "big.txt").unwrap();
        let Content::File(doc) = &v.tabs[0].content else {
            panic!("file tab expected");
        };
        assert_eq!(doc.lines[0].len(), MAX_FILE_BYTES as usize);
        assert!(doc.note.as_deref().unwrap().contains("truncado"));
    }

    #[test]
    fn binary_missing_directory_and_outside_paths_are_rejected() {
        let dir = TempDir::new();
        let outside = TempDir::new();
        fs::write(dir.0.join("b.bin"), [1u8, 0, 2, 3]).unwrap();
        fs::create_dir_all(dir.0.join("sub")).unwrap();
        fs::write(outside.0.join("secret.txt"), "x").unwrap();
        let mut v = EnrageViewer::new();
        assert!(
            v.open_file(&dir.0, "b.bin")
                .unwrap_err()
                .contains("binario")
        );
        assert!(
            v.open_file(&dir.0, "nope.txt")
                .unwrap_err()
                .contains("no existe")
        );
        assert!(
            v.open_file(&dir.0, "sub")
                .unwrap_err()
                .contains("no es un archivo")
        );
        let abs = outside.0.join("secret.txt");
        assert!(
            v.open_file(&dir.0, &abs.to_string_lossy())
                .unwrap_err()
                .contains("fuera")
        );
        assert!(v.open_file(&dir.0, "../secret.txt").is_err());
        assert!(v.tabs.is_empty());
    }

    #[test]
    fn scroll_keys_move_and_clamp() {
        let mut v = EnrageViewer::new();
        let text: String = (0..100).map(|i| format!("l{i}\n")).collect();
        v.open_text("out.txt", &text);
        let Content::File(doc) = &v.tabs[0].content else {
            panic!()
        };
        doc.height.set(10);
        v.handle_key(KeyCode::Down);
        v.handle_key(KeyCode::PageDown);
        let scroll = |v: &EnrageViewer| match &v.tabs[0].content {
            Content::File(d) => d.scroll,
            _ => unreachable!(),
        };
        assert_eq!(scroll(&v), 11);
        v.handle_key(KeyCode::End);
        assert_eq!(scroll(&v), 101 - 10);
        v.handle_key(KeyCode::Down);
        assert_eq!(scroll(&v), 91, "clamped");
        v.handle_key(KeyCode::PageUp);
        assert_eq!(scroll(&v), 81);
        v.handle_key(KeyCode::Home);
        v.handle_key(KeyCode::Up);
        assert_eq!(scroll(&v), 0);
    }

    #[test]
    fn open_text_replaces_same_title() {
        let mut v = EnrageViewer::new();
        v.open_text("a/b.txt", "uno");
        v.open_text("a/b.txt", "dos");
        assert_eq!(v.tabs.len(), 1);
        assert_eq!(v.tabs[0].title, "b.txt");
        let Content::File(doc) = &v.tabs[0].content else {
            panic!()
        };
        assert_eq!(doc.lines[0], "dos");
    }

    #[test]
    fn prompt_collects_text_and_submits_or_cancels() {
        let mut v = EnrageViewer::new();
        v.open_prompt();
        assert!(v.prompting());
        for c in "a.md".chars() {
            v.prompt_key(KeyEvent::from(KeyCode::Char(c)));
        }
        v.prompt_key(KeyEvent::from(KeyCode::Backspace));
        assert_eq!(
            v.prompt_key(KeyEvent::from(KeyCode::Enter)),
            PromptOutcome::Submit("a.m".into())
        );
        assert!(!v.prompting());
        v.open_prompt();
        assert_eq!(
            v.prompt_key(KeyEvent::from(KeyCode::Esc)),
            PromptOutcome::Cancel
        );
    }

    #[test]
    fn retain_agents_drops_dead_instances_keeping_files() {
        let mut v = EnrageViewer::new();
        v.open_agent("a-1");
        v.open_text("f.txt", "x");
        v.open_agent("a-2");
        v.retain_agents(|id| id == "a-2");
        assert_eq!(v.tabs.len(), 2);
        assert_eq!(v.active_agent(), Some("a-2"));
        assert!(v.tabs.iter().all(|t| t.key != "agent:a-1"));
    }

    #[test]
    fn retain_agents_removes_dead_inactive_tab() {
        let mut v = EnrageViewer::new();
        v.open_agent("a-1");
        v.open_agent("a-2");
        v.retain_agents(|id| id == "a-2");
        assert_eq!(v.tabs.len(), 1);
        assert_eq!(v.active_agent(), Some("a-2"));
        assert!(!v.tabs[0].closed);
    }

    #[test]
    fn retain_agents_keeps_dead_active_tab_marked_closed() {
        let mut v = EnrageViewer::new();
        v.open_agent("a-1");
        v.retain_agents(|_| false);
        assert_eq!(v.tabs.len(), 1);
        assert_eq!(v.active_agent(), Some("a-1"));
        assert!(v.tabs[0].closed);
        assert_eq!(tab_label(&v.tabs[0], false), " a-1 (cerrado) ");
        let marked = tab_label(&v.tabs[0], true);
        assert_eq!(marked, "!a-1 (cerrado) ");
        assert_eq!(marked.len(), tab_label(&v.tabs[0], false).len());
    }

    #[test]
    fn retain_agents_removes_dead_tab_once_user_switches_away() {
        let mut v = EnrageViewer::new();
        v.open_agent("a-1");
        v.open_text("f.txt", "x");
        v.active = 0;
        v.retain_agents(|_| false);
        assert_eq!(v.tabs.len(), 2, "active dead tab kept while open");
        v.cycle(true);
        v.retain_agents(|_| false);
        assert_eq!(v.tabs.len(), 1);
        assert_eq!(v.tabs[0].key, "text:f.txt");
        assert!(matches!(v.tabs[0].content, Content::File(_)));
    }

    #[test]
    fn retain_agents_keeps_live_tabs_unmarked() {
        let mut v = EnrageViewer::new();
        v.open_agent("a-1");
        v.open_agent("a-2");
        v.retain_agents(|_| true);
        assert_eq!(v.tabs.len(), 2);
        assert!(v.tabs.iter().all(|t| !t.closed));
    }

    #[test]
    fn retain_agents_leaves_file_tabs_intact() {
        let mut v = EnrageViewer::new();
        v.open_text("a.txt", "x");
        v.open_agent("a-1");
        v.open_text("b.txt", "y");
        v.retain_agents(|_| false);
        let keys: Vec<&str> = v.tabs.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, vec!["text:a.txt", "text:b.txt"]);
        assert!(v.tabs.iter().all(|t| !t.closed));
    }

    #[test]
    fn select_tab_at_hits_tab_columns() {
        let mut v = EnrageViewer::new();
        v.open_agent("ab"); // " ab " = 4 cols, separator, next starts at 5
        v.open_agent("cd");
        assert!(v.select_tab_at(1));
        assert_eq!(v.active_agent(), Some("ab"));
        assert!(v.select_tab_at(6));
        assert_eq!(v.active_agent(), Some("cd"));
        assert!(!v.select_tab_at(4));
        assert!(!v.select_tab_at(40));
    }

    fn file_doc(v: &mut EnrageViewer, index: usize) -> &mut Doc {
        match &mut v.tabs[index].content {
            Content::File(doc) => doc,
            Content::Agent(_) => panic!("tab {index} is not a file"),
        }
    }

    fn plain(lines: &[Line<'static>]) -> String {
        lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect::<Vec<_>>()
            .join("")
    }

    /// Writes `text` to `path` and moves its mtime a minute forward, so a
    /// reload sees a change even on a coarse clock.
    fn write_later(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    fn paragraphs(n: usize) -> String {
        (0..n)
            .map(|i| format!("parrafo {i}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    #[test]
    fn scroll_after_reload_follows_end_or_keeps_the_line() {
        // At the end: follow the new end. Elsewhere: keep, clamped to the new length.
        assert_eq!(scroll_after_reload(10, 10, 15), 15);
        assert_eq!(scroll_after_reload(3, 10, 15), 3);
        assert_eq!(scroll_after_reload(12, 10, 4), 4);
        assert_eq!(scroll_after_reload(0, 0, 0), 0);
    }

    #[test]
    fn missing_feature_file_opens_an_empty_tab_with_a_note() {
        let dir = TempDir::new();
        let mut v = EnrageViewer::new();
        v.open_feature(&dir.0, "002", ".claude/features/002_x.md");
        assert_eq!(v.tabs.len(), 1);
        assert_eq!(v.tabs[0].title, "002_x.md");
        assert_eq!(v.active_feature(), Some("002"));
        let doc = file_doc(&mut v, 0);
        assert!(doc.note.as_deref().unwrap().contains("aun no existe"));
        assert!(doc.feature.as_ref().unwrap().mtime.is_none());
        // Opening the same feature again focuses the tab, never duplicates it.
        v.open_feature(&dir.0, "002", ".claude/features/002_x.md");
        assert_eq!(v.tabs.len(), 1);
    }

    #[test]
    fn feature_tab_renders_markdown_and_reloads_when_the_file_changes() {
        let dir = TempDir::new();
        let path = dir.0.join("001_a.md");
        fs::write(&path, "# Titulo\n\ntexto **uno**").unwrap();
        let mut v = EnrageViewer::new();
        v.open_feature(&dir.0, "001", "001_a.md");
        let doc = file_doc(&mut v, 0);
        let shown = plain(&doc.rendered(80));
        assert!(shown.contains("Titulo"), "{shown}");
        assert!(!shown.contains('#'), "heading marker kept: {shown}");
        assert!(!shown.contains("**"), "bold marker kept: {shown}");

        write_later(&path, "# Nuevo\n\notro texto");
        v.refresh_features();
        let shown = plain(&file_doc(&mut v, 0).rendered(80));
        assert!(shown.contains("Nuevo"), "{shown}");
        assert!(!shown.contains("Titulo"), "{shown}");
        assert!(file_doc(&mut v, 0).note.is_none());
    }

    #[test]
    fn feature_tab_picks_up_a_file_written_after_opening() {
        let dir = TempDir::new();
        let path = dir.0.join("003_b.md");
        let mut v = EnrageViewer::new();
        v.open_feature(&dir.0, "003", "003_b.md");
        assert!(file_doc(&mut v, 0).note.is_some());
        write_later(&path, "ya existe");
        v.refresh_features();
        let doc = file_doc(&mut v, 0);
        assert!(doc.note.is_none());
        assert!(plain(&doc.rendered(80)).contains("ya existe"));
    }

    #[test]
    fn refresh_keeps_scroll_unless_the_view_was_at_the_end() {
        let dir = TempDir::new();
        let path = dir.0.join("004_c.md");
        fs::write(&path, paragraphs(40)).unwrap();
        let mut v = EnrageViewer::new();
        v.open_feature(&dir.0, "004", "004_c.md");

        // Not at the end: the position stays.
        file_doc(&mut v, 0).scroll = 5;
        write_later(&path, &paragraphs(60));
        v.refresh_features();
        assert_eq!(file_doc(&mut v, 0).scroll, 5);

        // At the end: the view follows the new end.
        let end = file_doc(&mut v, 0).max_scroll();
        file_doc(&mut v, 0).scroll = end;
        write_later(&path, &paragraphs(90));
        v.refresh_features();
        let doc = file_doc(&mut v, 0);
        assert!(doc.max_scroll() > end);
        assert_eq!(doc.scroll, doc.max_scroll());
    }

    #[test]
    fn refresh_without_a_change_leaves_the_tab_alone() {
        let dir = TempDir::new();
        let path = dir.0.join("005_d.md");
        fs::write(&path, "uno").unwrap();
        let mut v = EnrageViewer::new();
        v.open_feature(&dir.0, "005", "005_d.md");
        file_doc(&mut v, 0).scroll = 0;
        file_doc(&mut v, 0).lines.push("marca".into());
        v.refresh_features();
        assert!(file_doc(&mut v, 0).lines.iter().any(|l| l == "marca"));
    }
}
