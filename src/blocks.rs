//! Chat blocks (feature 036): text, tool calls and fenced code, with collapse
//! state, a pure fence parser and a layout that also records a hit-map.

use std::collections::HashSet;
use std::path::Path;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use unicode_width::UnicodeWidthChar;

use crate::actions::{self, Action};
use crate::app::{ChatMessage, Role};
use crate::config::{ChatConfig, Density, HeaderStyle, SystemLines};
use crate::icons::{self, Icon};
use crate::markdown;
use crate::stitch::{self, StitchRef};
use crate::theme;

/// Tallest expanded body (in rows) before "ver mas" cuts it.
pub const MAX_BODY_LINES: usize = 12;

/// Columns the expanded body is indented by.
const BODY_INDENT: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Text(String),
    Tool {
        id: String,
        name: String,
        args: Value,
        result: Option<(String, bool)>,
    },
    Code {
        lang: String,
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Ok,
    Error,
}

impl Block {
    /// Status of a tool call; `None` for the other blocks.
    pub fn status(&self) -> Option<ToolStatus> {
        match self {
            Block::Tool { result: None, .. } => Some(ToolStatus::Running),
            Block::Tool {
                result: Some((_, true)),
                ..
            } => Some(ToolStatus::Error),
            Block::Tool { .. } => Some(ToolStatus::Ok),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- fences

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Code {
        lang: String,
        text: String,
        closed: bool,
    },
}

fn is_closing_fence(trimmed: &str) -> bool {
    trimmed.starts_with("```") && trimmed.trim_start_matches('`').trim().is_empty()
}

/// Splits agent text into prose and fenced code. An unclosed fence (text still
/// streaming in) yields a `Code` piece with `closed: false`.
pub fn split_fences(input: &str) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut text: Vec<&str> = Vec::new();
    let mut code: Option<(String, Vec<&str>)> = None;

    fn flush(out: &mut Vec<Piece>, text: &mut Vec<&str>) {
        let joined = text.join("\n");
        text.clear();
        if !joined.trim().is_empty() {
            out.push(Piece::Text(joined));
        }
    }

    for line in input.split('\n') {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        match code.take() {
            Some((lang, mut body)) => {
                if is_closing_fence(trimmed) {
                    out.push(Piece::Code {
                        lang,
                        text: body.join("\n"),
                        closed: true,
                    });
                } else {
                    body.push(line);
                    code = Some((lang, body));
                }
            }
            None => {
                if let Some(rest) = trimmed.strip_prefix("```") {
                    flush(&mut out, &mut text);
                    let lang = rest.split_whitespace().next().unwrap_or("").to_string();
                    code = Some((lang, Vec::new()));
                } else {
                    text.push(line);
                }
            }
        }
    }
    match code {
        Some((lang, body)) => out.push(Piece::Code {
            lang,
            text: body.join("\n"),
            closed: false,
        }),
        None => flush(&mut out, &mut text),
    }
    out
}

// ---------------------------------------------------------------- tools

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Edit,
    Write,
    Shell,
    Read,
    Search,
    List,
    Skill,
    Other,
}

fn kind_of(name: &str) -> Kind {
    let lower = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if lower == "skill" {
        Kind::Skill
    } else if matches!(lower.as_str(), "ls" | "list" | "list_directory") {
        Kind::List
    } else if has(&["edit", "patch", "replace"]) {
        Kind::Edit
    } else if has(&["write", "create"]) {
        Kind::Write
    } else if has(&["bash", "shell", "exec", "run", "command"]) {
        Kind::Shell
    } else if has(&["grep", "glob", "search", "find"]) {
        Kind::Search
    } else if has(&["read", "view", "cat"]) {
        Kind::Read
    } else {
        Kind::Other
    }
}

fn arg_str(args: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match args.get(*k) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Array(items)) if !items.is_empty() => Some(
            items
                .iter()
                .map(|i| i.as_str().map_or_else(|| i.to_string(), str::to_string))
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    })
}

fn count_lines(s: &str) -> usize {
    s.lines().count()
}

/// File path argument of a tool call, as the agent wrote it.
pub fn path_of(block: &Block) -> Option<String> {
    match block {
        Block::Tool { name, args, .. } => match kind_of(name) {
            Kind::Edit | Kind::Write | Kind::Read => {
                arg_str(args, &["file_path", "path", "filePath", "notebook_path"])
            }
            _ => None,
        },
        _ => None,
    }
}

/// Content the agent itself produced (code block, written or edited text).
pub fn agent_content(block: &Block) -> Option<String> {
    let text = match block {
        Block::Code { text, .. } => text.clone(),
        Block::Tool { name, args, .. } => match kind_of(name) {
            Kind::Write => arg_str(args, &["content", "text"])?,
            Kind::Edit => arg_str(args, &["new_string", "newString", "new_text", "content"])?,
            _ => return None,
        },
        Block::Text(_) => return None,
    };
    (!text.is_empty()).then_some(text)
}

/// Text the Copiar button puts on the clipboard.
pub fn copy_text(block: &Block) -> Option<String> {
    agent_content(block).or_else(|| match block {
        Block::Tool { name, args, .. } if kind_of(name) == Kind::Shell => {
            arg_str(args, &["command", "cmd", "script"])
        }
        _ => None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub icon: Icon,
    pub name: String,
    pub text: String,
    pub added: usize,
    pub removed: usize,
}

fn one_line(s: &str, max: usize) -> String {
    let first = s.lines().next().unwrap_or("");
    let flat = first.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate(&flat, max)
}

/// Recognize simple commands emitted by shell-only adapters. Compound commands
/// keep their command preview because a single action would hide other work.
fn shell_action(command: &str) -> Option<(Kind, String)> {
    let command = command.trim();
    let (program, rest) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    let rest = rest.trim();
    let program = program
        .trim_matches(['"', '\''])
        .rsplit(['/', '\\'])
        .next()?;
    let program = program.to_ascii_lowercase();
    let program = program.trim_end_matches(".exe");
    if matches!(program, "rtk" | "powershell" | "pwsh" | "bash" | "sh") {
        let rest = rest.strip_prefix("proxy ").unwrap_or(rest);
        let script = ["-Command ", "-c ", "-lc "]
            .iter()
            .find_map(|prefix| rest.strip_prefix(prefix));
        if let Some(script) = script {
            let script = script.trim();
            let script = script
                .strip_prefix('"')
                .and_then(|inner| inner.strip_suffix('"'))
                .unwrap_or(script);
            return shell_action(script);
        }
        return (program == "rtk").then(|| shell_action(rest)).flatten();
    }
    if rest.contains([';', '|', '&', '<', '>', '`', '$', '\r', '\n']) {
        return None;
    }
    let kind = match program {
        "get-content" | "gc" | "cat" | "type" | "head" | "tail" => Kind::Read,
        "rg" | "grep" | "select-string" | "findstr" => Kind::Search,
        "ls" | "dir" | "get-childitem" => Kind::List,
        _ => return None,
    };
    let target = rest
        .strip_prefix("-LiteralPath ")
        .or_else(|| rest.strip_prefix("-Path "))
        .or_else(|| rest.strip_prefix("-- "))
        .unwrap_or(rest)
        .trim();
    let target = match target.as_bytes() {
        [quote @ (b'"' | b'\''), .., last] if quote == last => &target[1..target.len() - 1],
        _ => target,
    };
    Some((kind, target.to_string()))
}

fn action_label(kind: Kind, status: ToolStatus) -> &'static str {
    let labels = match kind {
        Kind::Read => ["Leyendo archivo", "Archivo leído", "Error al leer archivo"],
        Kind::Write => [
            "Escribiendo archivo",
            "Archivo escrito",
            "Error al escribir archivo",
        ],
        Kind::Edit => [
            "Editando archivo",
            "Archivo editado",
            "Error al editar archivo",
        ],
        Kind::Search => ["Buscando", "Búsqueda completada", "Error en la búsqueda"],
        Kind::List => [
            "Listando archivos",
            "Archivos listados",
            "Error al listar archivos",
        ],
        Kind::Skill => ["Cargando skill", "Skill cargada", "Error al cargar skill"],
        Kind::Shell => [
            "Ejecutando comando",
            "Comando completado",
            "Error al ejecutar comando",
        ],
        Kind::Other => ["Ejecutando", "Tool completada", "Error en tool"],
    };
    labels[match status {
        ToolStatus::Running => 0,
        ToolStatus::Ok => 1,
        ToolStatus::Error => 2,
    }]
}

/// Collapsed-row summary of a block.
pub fn summary(block: &Block) -> Summary {
    match block {
        Block::Code { lang, text } => Summary {
            icon: Icon::Code,
            name: if lang.is_empty() {
                "codigo".into()
            } else {
                lang.clone()
            },
            text: format!("{} lineas", count_lines(text)),
            added: 0,
            removed: 0,
        },
        Block::Text(text) => Summary {
            icon: Icon::Chat,
            name: "texto".into(),
            text: one_line(text, 80),
            added: 0,
            removed: 0,
        },
        Block::Tool { name, args, .. } => {
            let kind = kind_of(name);
            let path = arg_str(args, &["file_path", "path", "filePath", "notebook_path"]);
            let pattern = arg_str(args, &["pattern", "query", "q"]);
            let (mut added, mut removed) = (0, 0);
            let text = match kind {
                Kind::Edit | Kind::Write => {
                    if kind == Kind::Write {
                        added =
                            count_lines(&arg_str(args, &["content", "text"]).unwrap_or_default());
                    } else if let Some(edits) = args.get("edits").and_then(Value::as_array) {
                        for e in edits {
                            removed +=
                                count_lines(&arg_str(e, &["old_string"]).unwrap_or_default());
                            added += count_lines(&arg_str(e, &["new_string"]).unwrap_or_default());
                        }
                    } else {
                        removed = count_lines(
                            &arg_str(args, &["old_string", "oldString", "old_text"])
                                .unwrap_or_default(),
                        );
                        added = count_lines(
                            &arg_str(args, &["new_string", "newString", "new_text"])
                                .unwrap_or_default(),
                        );
                    }
                    path.unwrap_or_else(|| "(sin ruta)".into())
                }
                Kind::Shell => one_line(
                    &arg_str(args, &["command", "cmd", "script"]).unwrap_or_default(),
                    80,
                ),
                Kind::Read => path.or(pattern).unwrap_or_default(),
                Kind::Search => pattern.or(path).unwrap_or_default(),
                Kind::List => path.unwrap_or_default(),
                Kind::Skill => arg_str(args, &["skill", "name"]).unwrap_or_default(),
                Kind::Other => args
                    .as_object()
                    .and_then(|o| o.values().find_map(|v| v.as_str().map(str::to_string)))
                    .map(|s| one_line(&s, 80))
                    .unwrap_or_default(),
            };
            let (mut kind, mut text) = if kind == Kind::Shell {
                arg_str(args, &["command", "cmd", "script"])
                    .and_then(|command| shell_action(&command))
                    .unwrap_or((kind, text))
            } else {
                (kind, text)
            };
            if kind == Kind::Read {
                let mut parts = text.rsplit(['/', '\\']);
                if parts
                    .next()
                    .is_some_and(|file| file.eq_ignore_ascii_case("SKILL.md"))
                    && let Some(skill) = parts.next().filter(|part| !part.is_empty())
                {
                    kind = Kind::Skill;
                    text = skill.to_string();
                }
            }
            if kind == Kind::Other {
                text = format!("{name} {text}").trim_end().to_string();
            }
            Summary {
                icon: icons::tool_icon(name),
                name: action_label(kind, block.status().expect("tool status")).into(),
                text,
                added,
                removed,
            }
        }
    }
}

// ---------------------------------------------------------------- state

/// Collapse / focus state of the chat blocks. Lives as long as the app.
#[derive(Debug, Default, Clone)]
pub struct BlockState {
    pub expanded: HashSet<String>,
    /// Blocks whose body ignores the height cap ("ver mas").
    pub full: HashSet<String>,
    pub focus: Option<String>,
}

impl BlockState {
    pub fn is_expanded(&self, key: &str) -> bool {
        self.expanded.contains(key)
    }

    pub fn toggle(&mut self, key: &str) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_string());
        }
    }

    pub fn toggle_full(&mut self, key: &str) {
        if !self.full.remove(key) {
            self.full.insert(key.to_string());
        }
    }

    pub fn expand_all(&mut self, keys: impl IntoIterator<Item = String>) {
        self.expanded.extend(keys);
    }

    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.full.clear();
    }
}

pub fn block_key(session: &str, message: usize, block: usize, piece: usize) -> String {
    format!("{session}/{message}/{block}/{piece}")
}

/// Every collapsible block of the chat, in order, with its key.
pub fn items(messages: &[ChatMessage], session: &str) -> Vec<(String, Block)> {
    let mut out = Vec::new();
    for (mi, message) in messages.iter().enumerate() {
        if message.role != Role::Agent {
            continue;
        }
        for (bi, block) in message.blocks.iter().enumerate() {
            match block {
                Block::Text(text) => {
                    for (pi, piece) in split_fences(text).into_iter().enumerate() {
                        if let Piece::Code { lang, text, .. } = piece {
                            out.push((block_key(session, mi, bi, pi), Block::Code { lang, text }));
                        }
                    }
                }
                other => out.push((block_key(session, mi, bi, 0), other.clone())),
            }
        }
    }
    out
}

// ---------------------------------------------------------------- layout

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitTarget {
    Toggle(String),
    More(String),
    Action(String, Action),
}

/// A clickable span on one layout row; columns are relative to the chat area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub row: usize,
    pub x0: u16,
    pub x1: u16,
    pub target: HitTarget,
}

/// Rows reserved under a Stitch link line for its thumbnail box.
pub const THUMB_ROWS: usize = 5;

/// Blank rows of the layout where a Stitch thumbnail is drawn over (057).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbSlot {
    /// First reserved row; the box spans `THUMB_ROWS` rows.
    pub row: usize,
    pub reference: StitchRef,
}

pub struct ChatLayout {
    pub lines: Vec<Line<'static>>,
    pub hits: Vec<Hit>,
    pub thumbs: Vec<ThumbSlot>,
    /// Row of each block's summary line.
    pub block_rows: Vec<(String, usize)>,
}

impl ChatLayout {
    /// Target of a click at (`col`, `row`) of the layout.
    pub fn hit_at(&self, col: u16, row: usize) -> Option<&HitTarget> {
        self.hits
            .iter()
            .filter(|h| h.row == row && col >= h.x0 && col < h.x1)
            .map(|h| &h.target)
            .next_back()
    }
}

pub struct LayoutInput<'a> {
    pub messages: &'a [ChatMessage],
    pub session: &'a str,
    pub width: usize,
    pub agent: &'a str,
    pub state: &'a BlockState,
    pub cwd: &'a Path,
    pub chat: ChatConfig,
}

fn cw(c: char) -> usize {
    c.width().unwrap_or(0)
}

fn text_width(s: &str) -> usize {
    s.chars().map(cw).sum()
}

/// Cuts `s` to `max` columns, ending in an ellipsis when it was shortened.
pub fn truncate(s: &str, max: usize) -> String {
    if text_width(s) <= max {
        return s.to_string();
    }
    let ellipsis = if icons::ascii_mode() { "..." } else { "…" };
    let room = max.saturating_sub(text_width(ellipsis));
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        if used + cw(c) > room {
            break;
        }
        used += cw(c);
        out.push(c);
    }
    out.push_str(ellipsis);
    out
}

fn split_lines(s: &str) -> Vec<String> {
    let mut lines: Vec<String> = s
        .split('\n')
        .map(|l| l.trim_end_matches('\r').replace('\t', "    "))
        .collect();
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Breaks `line` every `width` columns, keeping spaces (code and tool bodies).
pub fn wrap_hard(line: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = vec![String::new()];
    let mut used = 0;
    for c in line.chars() {
        if used + cw(c) > width {
            rows.push(String::new());
            used = 0;
        }
        used += cw(c);
        rows.last_mut().expect("one row").push(c);
    }
    rows
}

/// Greedy word wrap of prose; words longer than a row are hard-broken.
pub fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    for segment in split_lines(text) {
        let mut row = String::new();
        let mut used = 0;
        let mut any = false;
        for word in segment.split_whitespace() {
            any = true;
            let len = text_width(word);
            if used > 0 && used + 1 + len <= width {
                row.push(' ');
                row.push_str(word);
                used += 1 + len;
                continue;
            }
            if used > 0 {
                rows.push(std::mem::take(&mut row));
            }
            if len <= width {
                row = word.to_string();
                used = len;
            } else {
                let mut parts = wrap_hard(word, width);
                row = parts.pop().unwrap_or_default();
                used = text_width(&row);
                rows.extend(parts);
            }
        }
        if any || segment.trim().is_empty() {
            rows.push(row);
        }
    }
    rows
}

#[derive(Clone, Copy)]
enum Tone {
    Normal,
    Add,
    Del,
    Dim,
    Error,
}

fn tone_style(tone: Tone) -> Style {
    match tone {
        Tone::Normal => Style::new().fg(theme::TEXT),
        Tone::Add => Style::new().fg(theme::STATUS_RUNNING),
        Tone::Del | Tone::Error => Style::new().fg(theme::STATUS_ERROR),
        Tone::Dim => theme::dim(),
    }
}

/// What an expanded block shows above its result.
fn body_lines(block: &Block) -> Vec<(String, Tone)> {
    let plain = |s: &str| {
        split_lines(s)
            .into_iter()
            .map(|l| (l, Tone::Normal))
            .collect::<Vec<_>>()
    };
    match block {
        Block::Code { text, .. } => plain(text),
        Block::Text(text) => plain(text),
        Block::Tool { name, args, .. } => match kind_of(name) {
            Kind::Shell => plain(&arg_str(args, &["command", "cmd", "script"]).unwrap_or_default()),
            Kind::Write => plain(&arg_str(args, &["content", "text"]).unwrap_or_default()),
            Kind::Edit => {
                let mut out = Vec::new();
                let mut pairs: Vec<(String, String)> = Vec::new();
                if let Some(edits) = args.get("edits").and_then(Value::as_array) {
                    for e in edits {
                        pairs.push((
                            arg_str(e, &["old_string"]).unwrap_or_default(),
                            arg_str(e, &["new_string"]).unwrap_or_default(),
                        ));
                    }
                } else {
                    pairs.push((
                        arg_str(args, &["old_string", "oldString", "old_text"]).unwrap_or_default(),
                        arg_str(args, &["new_string", "newString", "new_text", "content"])
                            .unwrap_or_default(),
                    ));
                }
                for (old, new) in pairs {
                    if !old.is_empty() {
                        out.extend(
                            split_lines(&old)
                                .into_iter()
                                .map(|l| (format!("- {l}"), Tone::Del)),
                        );
                    }
                    if !new.is_empty() {
                        out.extend(
                            split_lines(&new)
                                .into_iter()
                                .map(|l| (format!("+ {l}"), Tone::Add)),
                        );
                    }
                }
                out
            }
            _ => match args.as_object() {
                Some(map) => map
                    .iter()
                    .map(|(k, v)| {
                        let value = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                        (format!("{k}: {}", value.replace('\n', " ")), Tone::Normal)
                    })
                    .collect(),
                None => Vec::new(),
            },
        },
    }
}

struct Builder {
    width: usize,
    lines: Vec<Line<'static>>,
    hits: Vec<Hit>,
    thumbs: Vec<ThumbSlot>,
    block_rows: Vec<(String, usize)>,
}

impl Builder {
    fn blank(&mut self) {
        self.lines.push(Line::default());
    }

    fn text_rows(&mut self, text: &str, md: bool) {
        if md {
            self.lines.extend(markdown::render(text, self.width));
            return;
        }
        for row in wrap_words(text, self.width) {
            self.lines
                .push(Line::styled(row, Style::new().fg(theme::TEXT)));
        }
    }

    /// Text rows plus, for each Stitch reference in `text`, a highlighted link
    /// line and (when the reference has an id) blank rows for its thumbnail.
    /// `md` renders Markdown (assistant prose only, feature 065).
    fn text_with_refs(&mut self, text: &str, md: bool) {
        self.text_rows(text, md);
        for r in stitch::extract_refs(text) {
            let shown = r.link.clone().or_else(|| r.id.clone()).unwrap_or_default();
            let label = if shown.is_empty() { r.title() } else { shown };
            self.lines.push(Line::from(vec![
                Span::styled("  ", Style::new()),
                Span::styled(
                    truncate(&label, self.width.saturating_sub(2)),
                    Style::new()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::UNDERLINED),
                ),
            ]));
            if r.id.is_some() {
                self.thumbs.push(ThumbSlot {
                    row: self.lines.len(),
                    reference: r,
                });
                for _ in 0..THUMB_ROWS {
                    self.blank();
                }
            }
        }
    }

    fn section(&mut self, key: &str, rows: Vec<(String, Tone)>, full: bool) {
        let inner = self.width.saturating_sub(BODY_INDENT).max(1);
        let wrapped: Vec<(String, Tone)> = rows
            .into_iter()
            .flat_map(|(line, tone)| {
                wrap_hard(&line, inner)
                    .into_iter()
                    .map(move |r| (r, tone))
                    .collect::<Vec<_>>()
            })
            .collect();
        let total = wrapped.len();
        let shown = if full {
            total
        } else {
            total.min(MAX_BODY_LINES)
        };
        for (row, tone) in wrapped.into_iter().take(shown) {
            self.lines.push(Line::from(vec![
                Span::raw(" ".repeat(BODY_INDENT)),
                Span::styled(row, tone_style(tone)),
            ]));
        }
        if total > MAX_BODY_LINES {
            let label = if full {
                "ver menos".to_string()
            } else {
                format!("... {} lineas mas - ver mas", total - MAX_BODY_LINES)
            };
            self.hits.push(Hit {
                row: self.lines.len(),
                x0: 0,
                x1: self.width as u16,
                target: HitTarget::More(key.to_string()),
            });
            self.lines.push(Line::from(vec![
                Span::raw(" ".repeat(BODY_INDENT)),
                Span::styled(label, Style::new().fg(theme::ACCENT)),
            ]));
        }
    }

    fn item(&mut self, key: String, block: &Block, state: &BlockState, cwd: &Path) {
        let expanded = state.is_expanded(&key);
        let focused = state.focus.as_deref() == Some(key.as_str());
        let s = summary(block);
        let status = block.status();

        let mut right = String::new();
        let mut right_spans: Vec<Span<'static>> = Vec::new();
        if let Some(status) = status {
            let (icon, color) = match status {
                ToolStatus::Running => (Icon::Running, theme::STATUS_IDLE),
                ToolStatus::Ok => (Icon::Ok, theme::STATUS_RUNNING),
                ToolStatus::Error => (Icon::Error, theme::STATUS_ERROR),
            };
            let t = format!("  {}", icons::g(icon));
            right.push_str(&t);
            right_spans.push(Span::styled(t, Style::new().fg(color)));
        }
        if s.added > 0 {
            let t = format!(" +{}", s.added);
            right.push_str(&t);
            right_spans.push(Span::styled(t, Style::new().fg(theme::STATUS_RUNNING)));
        }
        if s.removed > 0 {
            let t = format!(" -{}", s.removed);
            right.push_str(&t);
            right_spans.push(Span::styled(t, Style::new().fg(theme::STATUS_ERROR)));
        }

        let marker = icons::g(if expanded {
            Icon::Expanded
        } else {
            Icon::Collapsed
        });
        let lead = if focused { theme::selected_bar() } else { " " };
        let prefix_w = 1 + 1 + 1 + 1 + 1 + 1 + text_width(&s.name) + 1;
        let budget = self
            .width
            .saturating_sub(prefix_w + text_width(&right))
            .max(4);
        let mut spans = vec![
            Span::styled(lead, Style::new().fg(theme::ACCENT)),
            Span::raw(" "),
            Span::styled(marker, Style::new().fg(theme::ACCENT)),
            Span::raw(" "),
            Span::styled(icons::g(s.icon), Style::new().fg(theme::ACCENT)),
            Span::raw(" "),
            Span::styled(
                s.name.clone(),
                Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(truncate(&s.text, budget), theme::dim()),
        ];
        spans.extend(right_spans);
        let mut line = Line::from(spans);
        if focused {
            line = line.style(Style::new().bg(theme::SURFACE_HIGH));
        }
        let row = self.lines.len();
        self.block_rows.push((key.clone(), row));
        self.hits.push(Hit {
            row,
            x0: 0,
            x1: self.width as u16,
            target: HitTarget::Toggle(key.clone()),
        });
        self.lines.push(line);
        if !expanded {
            return;
        }

        let available = actions::available(block, cwd);
        if !available.is_empty() {
            let mut spans = vec![Span::raw(" ".repeat(BODY_INDENT))];
            let mut x = BODY_INDENT;
            for action in available {
                let label = format!(
                    "[{} {} ({})]",
                    icons::g(action.icon()),
                    action.label(),
                    action.key()
                );
                let w = text_width(&label);
                self.hits.push(Hit {
                    row: self.lines.len(),
                    x0: x as u16,
                    x1: (x + w) as u16,
                    target: HitTarget::Action(key.clone(), action),
                });
                spans.push(Span::styled(
                    label,
                    Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::raw(" "));
                x += w + 1;
            }
            self.lines.push(Line::from(spans));
        }

        let full = state.full.contains(&key);
        let body = body_lines(block);
        if !body.is_empty() {
            self.section(&key, body, full);
        }
        if let Block::Tool { result, .. } = block {
            match result {
                None => self.section(&key, vec![("(ejecutando...)".into(), Tone::Dim)], full),
                Some((output, is_error)) => {
                    let tone = if *is_error { Tone::Error } else { Tone::Dim };
                    let mut rows = vec![(
                        if *is_error { "error:" } else { "resultado:" }.to_string(),
                        tone,
                    )];
                    let tone = if *is_error { Tone::Error } else { Tone::Normal };
                    rows.extend(split_lines(output).into_iter().map(|l| (l, tone)));
                    self.section(&key, rows, full);
                }
            }
        }
    }
}

impl Builder {
    /// Dim icon row(s) of an app-generated note; errors use the error color.
    fn system_rows(&mut self, text: &str) {
        let error = text.starts_with("ERR");
        let (icon, style) = if error {
            (Icon::Error, Style::new().fg(theme::STATUS_ERROR))
        } else {
            (Icon::Dot, theme::dim())
        };
        let inner = self.width.saturating_sub(2).max(1);
        for (i, row) in wrap_words(text, inner).into_iter().enumerate() {
            let lead = if i == 0 { icons::g(icon) } else { " " };
            self.lines.push(Line::from(vec![
                Span::styled(lead, style),
                Span::raw(" "),
                Span::styled(row, style),
            ]));
        }
    }

    fn header(&mut self, role: Role, agent: &str, style: HeaderStyle) {
        let (label, color) = crate::ui::role_style(role, agent);
        let label = match style {
            HeaderStyle::None => return,
            HeaderStyle::Full => label,
            HeaderStyle::Compact => label
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string(),
        };
        self.lines.push(Line::from(vec![
            Span::styled(theme::selected_bar(), Style::new().fg(color)),
            Span::styled(
                format!(" {label}"),
                Style::new().fg(color).add_modifier(Modifier::BOLD),
            ),
        ]));
    }
}

/// Plain text of a message (its text blocks joined by newlines).
fn message_text(message: &ChatMessage) -> String {
    message
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Turns the chat into wrapped rows plus the hit-map of its clickable spans.
/// The one builder of the normal chat, the orchestrator panel and the agent
/// session view (feature 067).
pub fn layout(input: &LayoutInput) -> ChatLayout {
    let cfg = input.chat;
    let mut b = Builder {
        width: input.width.max(8),
        lines: Vec::new(),
        hits: Vec::new(),
        thumbs: Vec::new(),
        block_rows: Vec::new(),
    };
    let mut any = false;
    let mut prev_system = false;
    for (mi, message) in input.messages.iter().enumerate() {
        let system = message.role == Role::System;
        if system && cfg.system_lines == SystemLines::Hide {
            continue;
        }
        if any && cfg.density == Density::Comfortable && !(system && prev_system) {
            b.blank();
        }
        any = true;
        prev_system = system;
        if system {
            b.system_rows(&message_text(message));
            continue;
        }
        b.header(message.role, input.agent, cfg.headers);
        for (bi, block) in message.blocks.iter().enumerate() {
            match block {
                Block::Text(text) if message.role == Role::Agent => {
                    for (pi, piece) in split_fences(text).into_iter().enumerate() {
                        match piece {
                            Piece::Text(t) => b.text_with_refs(&t, true),
                            Piece::Code { lang, text, .. } => b.item(
                                block_key(input.session, mi, bi, pi),
                                &Block::Code { lang, text },
                                input.state,
                                input.cwd,
                            ),
                        }
                    }
                }
                Block::Text(text) => b.text_with_refs(text, false),
                other => b.item(
                    block_key(input.session, mi, bi, 0),
                    other,
                    input.state,
                    input.cwd,
                ),
            }
        }
    }
    ChatLayout {
        lines: b.lines,
        hits: b.hits,
        thumbs: b.thumbs,
        block_rows: b.block_rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn code(lang: &str, text: &str, closed: bool) -> Piece {
        Piece::Code {
            lang: lang.into(),
            text: text.into(),
            closed,
        }
    }

    fn tool(name: &str, args: Value, result: Option<(&str, bool)>) -> Block {
        Block::Tool {
            id: "t1".into(),
            name: name.into(),
            args,
            result: result.map(|(o, e)| (o.to_string(), e)),
        }
    }

    #[test]
    fn fences_plain_text_has_no_code() {
        assert_eq!(
            split_fences("hola\nmundo"),
            vec![Piece::Text("hola\nmundo".into())]
        );
        assert!(split_fences("").is_empty());
    }

    #[test]
    fn fences_single_closed_block_with_language() {
        let got = split_fences("antes\n```rust\nfn a() {}\n```\ndespues");
        assert_eq!(
            got,
            vec![
                Piece::Text("antes".into()),
                code("rust", "fn a() {}", true),
                Piece::Text("despues".into())
            ]
        );
    }

    #[test]
    fn fences_without_language() {
        assert_eq!(split_fences("```\nx\n```"), vec![code("", "x", true)]);
    }

    #[test]
    fn fences_unclosed_while_streaming() {
        assert_eq!(
            split_fences("intro\n```py\nprint(1)\nprin"),
            vec![
                Piece::Text("intro".into()),
                code("py", "print(1)\nprin", false)
            ]
        );
        assert_eq!(split_fences("```rus"), vec![code("rus", "", false)]);
    }

    #[test]
    fn fences_multiple_blocks() {
        let got = split_fences("```a\n1\n```\n```b\n2\n```");
        assert_eq!(got, vec![code("a", "1", true), code("b", "2", true)]);
    }

    #[test]
    fn fence_inside_code_does_not_open_a_new_block() {
        let got = split_fences("```md\n```rust\n```");
        assert_eq!(got, vec![code("md", "```rust", true)]);
    }

    #[test]
    fn summary_edit_write_show_path_and_counts() {
        let edit = tool(
            "Edit",
            json!({"file_path":"src/a.rs","old_string":"a\nb","new_string":"c"}),
            None,
        );
        let s = summary(&edit);
        assert_eq!((s.text.as_str(), s.added, s.removed), ("src/a.rs", 1, 2));
        let write = tool(
            "Write",
            json!({"file_path":"b.txt","content":"1\n2\n3"}),
            None,
        );
        let s = summary(&write);
        assert_eq!((s.text.as_str(), s.added, s.removed), ("b.txt", 3, 0));
    }

    #[test]
    fn summary_bash_read_grep_code() {
        let bash = tool("Bash", json!({"command":"cargo   test\nsecond"}), None);
        assert_eq!(summary(&bash).text, "cargo test");
        let long = tool("Bash", json!({"command":"x".repeat(200)}), None);
        assert!(text_width(&summary(&long).text) <= 80);
        let read = tool("Read", json!({"file_path":"Cargo.toml"}), None);
        assert_eq!(summary(&read).text, "Cargo.toml");
        let grep = tool("Grep", json!({"pattern":"fn main","path":"src"}), None);
        assert_eq!(summary(&grep).text, "fn main");
        let c = Block::Code {
            lang: "rust".into(),
            text: "a\nb\nc".into(),
        };
        let s = summary(&c);
        assert_eq!((s.name.as_str(), s.text.as_str()), ("rust", "3 lineas"));
    }

    #[test]
    fn status_follows_result() {
        assert_eq!(
            tool("Bash", json!({}), None).status(),
            Some(ToolStatus::Running)
        );
        assert_eq!(
            tool("Bash", json!({}), Some(("x", false))).status(),
            Some(ToolStatus::Ok)
        );
        assert_eq!(
            tool("Bash", json!({}), Some(("x", true))).status(),
            Some(ToolStatus::Error)
        );
        assert_eq!(Block::Text("a".into()).status(), None);
    }

    #[test]
    fn wrap_words_breaks_and_hard_breaks() {
        assert_eq!(wrap_words("alfa bravo", 5), vec!["alfa", "bravo"]);
        assert_eq!(wrap_words("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap_words("a\n\nb", 10), vec!["a", "", "b"]);
    }

    fn agent(blocks: Vec<Block>) -> ChatMessage {
        ChatMessage {
            role: Role::Agent,
            blocks,
        }
    }

    fn lay(messages: &[ChatMessage], state: &BlockState, width: usize) -> ChatLayout {
        layout(&LayoutInput {
            messages,
            session: "s",
            width,
            agent: "claude-code",
            state,
            cwd: Path::new("."),
            chat: ChatConfig::default(),
        })
    }

    fn row_text(layout: &ChatLayout, row: usize) -> String {
        layout.lines[row]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
    }

    const STITCH_ID: &str = "7b29f9118529466283748adc659fbfd4";

    #[test]
    fn stitch_ref_adds_link_line_and_reserved_rows() {
        let url = format!("https://stitch.withgoogle.com/screens/{STITCH_ID}");
        let msgs = vec![agent(vec![Block::Text(format!("mira {url} ya"))])];
        let l = lay(&msgs, &BlockState::default(), 80);
        // header, text, link line, reserved rows
        assert_eq!(l.lines.len(), 3 + THUMB_ROWS);
        assert!(row_text(&l, 2).contains(&url));
        assert_eq!(l.thumbs.len(), 1);
        assert_eq!(l.thumbs[0].row, 3);
        assert_eq!(l.thumbs[0].reference.id.as_deref(), Some(STITCH_ID));
    }

    #[test]
    fn stitch_link_without_id_has_no_reserved_rows() {
        let msgs = vec![agent(vec![Block::Text(
            "https://stitch.google.com/".into(),
        )])];
        let l = lay(&msgs, &BlockState::default(), 80);
        assert_eq!(l.lines.len(), 3);
        assert!(l.thumbs.is_empty());
    }

    #[test]
    fn message_without_stitch_ref_is_unchanged() {
        let msgs = vec![agent(vec![Block::Text("hola mundo".into())])];
        let l = lay(&msgs, &BlockState::default(), 80);
        assert_eq!(l.lines.len(), 2);
        assert!(l.thumbs.is_empty());
    }

    #[test]
    fn agent_markdown_is_rendered_and_user_text_is_not() {
        let msgs = [
            agent(vec![Block::Text(
                "hola **negrita** y `cod`\n- uno largo largo largo largo\n```rust\nfn a() {}\n```"
                    .into(),
            )]),
            ChatMessage {
                role: Role::User,
                blocks: vec![Block::Text("hola **negrita**".into())],
            },
        ];
        let l = lay(&msgs, &BlockState::default(), 20);
        let all: Vec<String> = (0..l.lines.len()).map(|r| row_text(&l, r)).collect();
        assert!(all.iter().any(|r| r == "hola negrita y cod"), "{all:?}");
        assert!(all.iter().any(|r| r.trim_end() == "hola **negrita**"));
        assert_eq!(all.iter().filter(|r| r.contains("**")).count(), 1);
        // Wrapped bullet rows align under the text and fit the width.
        let bullet = all.iter().position(|r| r.contains("uno")).expect("bullet");
        assert!(all[bullet + 1].starts_with("  "));
        assert!(l.lines.iter().all(|ln| {
            ln.spans
                .iter()
                .map(|s| text_width(&s.content))
                .sum::<usize>()
                <= 20
        }));
        // The fenced block is still a collapsed block row.
        assert!(!all.iter().any(|r| r.contains("fn a()")));
        assert!(l.block_rows.len() == 1);
    }

    #[test]
    fn collapsed_tool_is_one_row_and_toggle_hit() {
        let msgs = vec![agent(vec![
            Block::Text("hola".into()),
            tool("Bash", json!({"command":"ls"}), Some(("a\nb", false))),
        ])];
        let state = BlockState::default();
        let l = lay(&msgs, &state, 60);
        assert_eq!(l.lines.len(), 3); // header, text, summary
        let row = l.block_rows[0].1;
        assert!(row_text(&l, row).contains("Archivos listados"));
        assert_eq!(l.hit_at(5, row), Some(&HitTarget::Toggle("s/0/1/0".into())));
        assert_eq!(l.hit_at(5, 1), None);
    }

    #[test]
    fn collapsed_read_describes_action_and_result() {
        let cases = [
            (
                "Read",
                json!({"file_path": "Cargo.toml"}),
                None,
                "Leyendo archivo Cargo.toml",
            ),
            (
                "read-file",
                json!({"path": "Cargo.toml"}),
                Some(("", true)),
                "Error al leer archivo Cargo.toml",
            ),
            (
                "shell",
                json!({"command": "powershell.exe -Command \"Get-Content 'notas de hoy.md'\""}),
                Some(("", false)),
                "Archivo leído notas de hoy.md",
            ),
            (
                "shell",
                json!({"command": "rtk proxy cat .agents/skills/caveman/SKILL.md"}),
                Some(("", false)),
                "Skill cargada caveman",
            ),
            (
                "shell",
                json!({"command": "cat a; cargo test"}),
                Some(("", false)),
                "Comando completado cat a; cargo test",
            ),
        ];
        for (name, args, result, expected) in cases {
            let msgs = vec![agent(vec![tool(name, args, result)])];
            let layout = lay(&msgs, &BlockState::default(), 100);
            assert!(row_text(&layout, layout.block_rows[0].1).contains(expected));
        }
    }

    #[test]
    fn expanded_tool_shows_body_result_and_buttons_only_when_applicable() {
        let msgs = vec![agent(vec![tool(
            "Bash",
            json!({"command":"ls -la"}),
            Some(("out1\nout2", false)),
        )])];
        let mut state = BlockState::default();
        state.toggle("s/0/0/0");
        let l = lay(&msgs, &state, 60);
        let all: String = (0..l.lines.len())
            .map(|r| row_text(&l, r))
            .collect::<Vec<_>>()
            .join("|");
        assert!(all.contains("ls -la") && all.contains("out2") && all.contains("resultado"));
        // Bash has no file: only Copiar is offered.
        assert!(all.contains("Copiar"));
        assert!(!all.contains("Ver (v)") && !all.contains("Guardar") && !all.contains("Abrir"));
    }

    #[test]
    fn code_blocks_come_from_text_and_are_collapsed() {
        let msgs = vec![agent(vec![Block::Text(
            "antes\n```rust\nfn a() {}\n```".into(),
        )])];
        let state = BlockState::default();
        let l = lay(&msgs, &state, 60);
        assert_eq!(l.block_rows.len(), 1);
        let text = row_text(&l, l.block_rows[0].1);
        assert!(text.contains("rust") && text.contains("1 lineas"));
        assert!(!(0..l.lines.len()).any(|r| row_text(&l, r).contains("fn a()")));
        assert_eq!(items(&msgs, "s").len(), 1);
    }

    #[test]
    fn long_body_is_capped_with_ver_mas_and_full_lifts_it() {
        let body = (0..30)
            .map(|i| format!("l{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let msgs = vec![agent(vec![Block::Text(format!("```txt\n{body}\n```"))])];
        let mut state = BlockState::default();
        state.toggle("s/0/0/0");
        let l = lay(&msgs, &state, 60);
        let all: Vec<String> = (0..l.lines.len()).map(|r| row_text(&l, r)).collect();
        assert!(all.iter().any(|r| r.contains("l11")));
        assert!(!all.iter().any(|r| r.contains("l12")));
        let more = all.iter().position(|r| r.contains("ver mas")).unwrap();
        assert!(all[more].contains("18 lineas mas"));
        assert!(matches!(l.hit_at(6, more), Some(HitTarget::More(_))));

        state.toggle_full("s/0/0/0");
        let l = lay(&msgs, &state, 60);
        let all: Vec<String> = (0..l.lines.len()).map(|r| row_text(&l, r)).collect();
        assert!(all.iter().any(|r| r.contains("l29")));
        assert!(all.iter().any(|r| r.contains("ver menos")));
    }

    #[test]
    fn error_result_uses_error_color() {
        let msgs = vec![agent(vec![tool(
            "Bash",
            json!({"command":"x"}),
            Some(("boom", true)),
        )])];
        let mut state = BlockState::default();
        state.toggle("s/0/0/0");
        let l = lay(&msgs, &state, 60);
        let row = (0..l.lines.len())
            .find(|r| row_text(&l, *r).contains("boom"))
            .unwrap();
        assert_eq!(l.lines[row].spans[1].style.fg, Some(theme::STATUS_ERROR));
    }

    #[test]
    fn ascii_mode_uses_ascii_glyphs() {
        let msgs = vec![agent(vec![tool("Bash", json!({"command":"ls"}), None)])];
        let state = BlockState::default();
        icons::with_ascii(true, || {
            let l = lay(&msgs, &state, 60);
            let text = row_text(&l, l.block_rows[0].1);
            assert!(text.is_ascii(), "{text:?}");
        });
    }

    #[test]
    fn truncate_adds_ellipsis() {
        icons::with_ascii(true, || assert_eq!(truncate("abcdefghij", 6), "abc..."));
        assert_eq!(truncate("abc", 6), "abc");
    }

    fn user(text: &str) -> ChatMessage {
        ChatMessage::new(Role::User, text)
    }

    fn system(text: &str) -> ChatMessage {
        ChatMessage::new(Role::System, text)
    }

    fn lay_cfg(messages: &[ChatMessage], chat: ChatConfig) -> Vec<String> {
        let l = layout(&LayoutInput {
            messages,
            session: "s",
            width: 40,
            agent: "claude-code",
            state: &BlockState::default(),
            cwd: Path::new("."),
            chat,
        });
        (0..l.lines.len()).map(|r| row_text(&l, r)).collect()
    }

    #[test]
    fn header_styles() {
        let msgs = [user("hola"), agent(vec![Block::Text("ok".into())])];
        let full = lay_cfg(&msgs, ChatConfig::default());
        assert_eq!(full.len(), 5, "{full:?}");
        assert!(full[0].contains("usuario") && full[3].contains("claude-code"));
        let compact = lay_cfg(
            &msgs,
            ChatConfig {
                headers: HeaderStyle::Compact,
                ..ChatConfig::default()
            },
        );
        assert_eq!(compact.len(), 5);
        assert!(!compact[0].contains("usuario"), "{compact:?}");
        assert!(!compact[3].contains("claude-code"), "{compact:?}");
        let none = lay_cfg(
            &msgs,
            ChatConfig {
                headers: HeaderStyle::None,
                ..ChatConfig::default()
            },
        );
        assert_eq!(none, vec!["hola", "", "ok"]);
    }

    #[test]
    fn density_compact_drops_the_blank_row_between_messages() {
        let msgs = [user("a"), user("b")];
        let comfy = lay_cfg(&msgs, ChatConfig::default());
        assert!(comfy.iter().any(String::is_empty));
        let tight = lay_cfg(
            &msgs,
            ChatConfig {
                density: Density::Compact,
                ..ChatConfig::default()
            },
        );
        assert!(tight.iter().all(|r| !r.is_empty()), "{tight:?}");
        assert_eq!(tight.len(), comfy.len() - 1);
    }

    #[test]
    fn system_lines_are_dim_icon_rows_and_can_be_hidden() {
        let msgs = [system("OK hecho"), system("ERR roto")];
        let l = layout(&LayoutInput {
            messages: &msgs,
            session: "s",
            width: 40,
            agent: "a",
            state: &BlockState::default(),
            cwd: Path::new("."),
            chat: ChatConfig::default(),
        });
        assert_eq!(l.lines.len(), 2, "consecutive notes are tight, no header");
        assert!(row_text(&l, 0).ends_with("OK hecho"));
        assert!(!row_text(&l, 0).starts_with('#'));
        assert_eq!(l.lines[1].spans[2].style.fg, Some(theme::STATUS_ERROR));
        assert_eq!(l.lines[0].spans[2].style, theme::dim());
        let hidden = lay_cfg(
            &[user("a"), system("OK"), user("b")],
            ChatConfig {
                system_lines: SystemLines::Hide,
                ..ChatConfig::default()
            },
        );
        assert!(hidden.iter().all(|r| !r.contains("OK")));
        assert_eq!(hidden.iter().filter(|r| r.is_empty()).count(), 1);
    }

    #[test]
    fn hits_follow_the_block_row_under_every_header_style() {
        let msgs = [agent(vec![tool("Bash", json!({"command": "ls"}), None)])];
        for headers in [HeaderStyle::Full, HeaderStyle::Compact, HeaderStyle::None] {
            let l = layout(&LayoutInput {
                messages: &msgs,
                session: "s",
                width: 40,
                agent: "a",
                state: &BlockState::default(),
                cwd: Path::new("."),
                chat: ChatConfig {
                    headers,
                    ..ChatConfig::default()
                },
            });
            let row = l.block_rows[0].1;
            assert_eq!(row, usize::from(headers != HeaderStyle::None));
            assert_eq!(l.hit_at(2, row), Some(&HitTarget::Toggle("s/0/0/0".into())));
        }
    }
}
