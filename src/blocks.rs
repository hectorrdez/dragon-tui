//! Chat blocks (feature 036): text, tool calls and fenced code, with collapse
//! state, a pure fence parser and a layout that also records a hit-map.

use std::collections::HashSet;
use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;
use unicode_width::UnicodeWidthChar;

use crate::actions::{self, Action};
use crate::app::{ChatMessage, PeerKind, PeerMsg, Role};
use crate::chat_polish;
use crate::config::{ChatConfig, CodeFrames, Density, HeaderStyle, SystemLines, TurnSeparator};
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
    /// Tokens and cost of the turn (feature 069); never a collapsible block:
    /// the layout turns it into the turn footer.
    Usage {
        model: String,
        input_tokens: u64,
        output_tokens: u64,
        /// Cost in millionths of a dollar (keeps `Block` comparable).
        cost_micros: Option<u64>,
    },
}

/// Adds one usage report to `block` when it is a `Block::Usage`; false otherwise.
pub fn merge_usage(
    block: &mut Block,
    model: &str,
    input: u64,
    output: u64,
    cost: Option<f64>,
) -> bool {
    let Block::Usage {
        model: m,
        input_tokens,
        output_tokens,
        cost_micros,
    } = block
    else {
        return false;
    };
    if m.is_empty() {
        *m = model.to_string();
    }
    *input_tokens = input_tokens.saturating_add(input);
    *output_tokens = output_tokens.saturating_add(output);
    if let Some(c) = cost {
        *cost_micros = Some(cost_micros.unwrap_or(0).saturating_add(micros(c)));
    }
    true
}

/// A fresh usage block holding one report.
pub fn usage_block(model: &str, input: u64, output: u64, cost: Option<f64>) -> Block {
    Block::Usage {
        model: model.to_string(),
        input_tokens: input,
        output_tokens: output,
        cost_micros: cost.map(micros),
    }
}

/// Adds one usage report to the turn held by `blocks` (one `Block::Usage` per turn).
pub fn add_usage(blocks: &mut Vec<Block>, model: &str, input: u64, output: u64, cost: Option<f64>) {
    if !blocks
        .iter_mut()
        .any(|b| merge_usage(b, model, input, output, cost))
    {
        blocks.push(usage_block(model, input, output, cost));
    }
}

fn micros(usd: f64) -> u64 {
    (usd.max(0.0) * 1_000_000.0).round() as u64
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
        Block::Text(_) | Block::Usage { .. } => return None,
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
        Block::Usage { model, .. } => Summary {
            icon: Icon::Dot,
            name: "uso".into(),
            text: model.clone(),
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
                Block::Usage { .. } => {}
                other => out.push((block_key(session, mi, bi, 0), other.clone())),
            }
        }
    }
    out
}

/// Key of the summary row of a run of tool calls starting at block `first`.
pub fn group_key(session: &str, message: usize, first: usize) -> String {
    format!("{session}/{message}/{first}/g")
}

/// Blocks of a message that draw rows (the usage report becomes the footer),
/// with their index in the message.
fn visible_blocks(message: &ChatMessage) -> Vec<(usize, &Block)> {
    message
        .blocks
        .iter()
        .enumerate()
        .filter(|(_, b)| !matches!(b, Block::Usage { .. }))
        .collect()
}

/// Runs of the visible blocks of an agent message under `chat.group_tools`.
fn message_runs(visible: &[(usize, &Block)], chat: &ChatConfig) -> Vec<chat_polish::Run> {
    let kinds: Vec<bool> = visible
        .iter()
        .map(|(_, b)| matches!(b, Block::Tool { .. }))
        .collect();
    chat_polish::runs(&kinds, chat.group_tools)
}

/// Like `items`, but as the layout shows them (feature 069): a run of grouped
/// tool calls is one entry (a stand-in text block) and its calls count only
/// while the group is expanded, or when `all` is set.
pub fn items_for(
    messages: &[ChatMessage],
    session: &str,
    chat: &ChatConfig,
    state: &BlockState,
    all: bool,
) -> Vec<(String, Block)> {
    let mut out = Vec::new();
    for (mi, message) in messages.iter().enumerate() {
        if message.role != Role::Agent {
            continue;
        }
        let visible = visible_blocks(message);
        for run in message_runs(&visible, chat) {
            match run {
                chat_polish::Run::One(k) => {
                    let (bi, block) = visible[k];
                    match block {
                        Block::Text(text) => {
                            for (pi, piece) in split_fences(text).into_iter().enumerate() {
                                if let Piece::Code { lang, text, .. } = piece {
                                    out.push((
                                        block_key(session, mi, bi, pi),
                                        Block::Code { lang, text },
                                    ));
                                }
                            }
                        }
                        other => out.push((block_key(session, mi, bi, 0), other.clone())),
                    }
                }
                chat_polish::Run::Tools(ks) => {
                    let key = group_key(session, mi, visible[ks[0]].0);
                    let open = all || state.is_expanded(&key);
                    out.push((key, Block::Text(String::new())));
                    if open {
                        out.extend(ks.iter().map(|&k| {
                            (
                                block_key(session, mi, visible[k].0, 0),
                                visible[k].1.clone(),
                            )
                        }));
                    }
                }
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
    /// `Some(frame)` while an answer is awaited; the frame drives the spinner
    /// (callers pass 0 under reduced motion).
    pub thinking: Option<usize>,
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
        Block::Usage { .. } => Vec::new(),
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

/// Fold of one run of prose rows (feature 069).
struct Fold {
    key: String,
    limit: usize,
    full: bool,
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

    fn text_rows(&mut self, text: &str, md: bool, fold: Option<&Fold>) {
        if md {
            let rows = markdown::render(text, self.width);
            self.push_folded(rows, fold);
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
    fn text_with_refs(&mut self, text: &str, md: bool, fold: Option<&Fold>) {
        self.text_rows(text, md, fold);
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

    /// Pushes `rows`, cut after `fold.limit` rows behind a "ver mas (N lineas)"
    /// row unless the block is expanded (feature 069). The cut is counted on
    /// the wrapped rows, so what is painted is what is counted.
    fn push_folded(&mut self, rows: Vec<Line<'static>>, fold: Option<&Fold>) {
        let Some(fold) = fold.filter(|f| rows.len() > f.limit) else {
            self.lines.extend(rows);
            return;
        };
        let hidden = rows.len() - fold.limit;
        let (shown, label, glyph) = if fold.full {
            (rows.len(), "ver menos".to_string(), Icon::Expanded)
        } else {
            (
                fold.limit,
                format!("ver mas ({hidden} lineas)"),
                Icon::Collapsed,
            )
        };
        self.lines.extend(rows.into_iter().take(shown));
        self.hits.push(Hit {
            row: self.lines.len(),
            x0: 0,
            x1: self.width as u16,
            target: HitTarget::More(fold.key.clone()),
        });
        self.lines.push(Line::from(vec![
            Span::styled(icons::g(glyph), Style::new().fg(theme::ACCENT)),
            Span::raw(" "),
            Span::styled(label, Style::new().fg(theme::ACCENT)),
        ]));
    }

    fn section(&mut self, key: &str, rows: Vec<(String, Tone)>, full: bool, frame: Option<&str>) {
        let chrome = if frame.is_some() {
            chat_polish::FRAME_CHROME
        } else {
            0
        };
        let inner = self.width.saturating_sub(BODY_INDENT + chrome).max(1);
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
        let indented = |line: Line<'static>| {
            let mut spans = vec![Span::raw(" ".repeat(BODY_INDENT))];
            spans.extend(line.spans);
            Line::from(spans)
        };
        if let Some(title) = frame {
            self.lines
                .push(indented(chat_polish::frame_top(title, inner)));
        }
        for (row, tone) in wrapped.into_iter().take(shown) {
            if frame.is_some() {
                self.lines.push(indented(chat_polish::frame_row(
                    &row,
                    tone_style(tone),
                    inner,
                )));
            } else {
                self.lines.push(Line::from(vec![
                    Span::raw(" ".repeat(BODY_INDENT)),
                    Span::styled(row, tone_style(tone)),
                ]));
            }
        }
        if frame.is_some() {
            self.lines.push(indented(chat_polish::frame_bottom(inner)));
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

    fn item(
        &mut self,
        key: String,
        block: &Block,
        state: &BlockState,
        cwd: &Path,
        chat: &ChatConfig,
    ) {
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
        let frame = match block {
            Block::Code { lang, .. } if chat.code_frames == CodeFrames::Frame => {
                Some(if lang.is_empty() {
                    "codigo".to_string()
                } else {
                    lang.clone()
                })
            }
            _ => None,
        };
        if !body.is_empty() {
            self.section(&key, body, full, frame.as_deref());
        }
        if let Block::Tool { result, .. } = block {
            match result {
                None => self.section(
                    &key,
                    vec![("(ejecutando...)".into(), Tone::Dim)],
                    full,
                    None,
                ),
                Some((output, is_error)) => {
                    let tone = if *is_error { Tone::Error } else { Tone::Dim };
                    let mut rows = vec![(
                        if *is_error { "error:" } else { "resultado:" }.to_string(),
                        tone,
                    )];
                    let tone = if *is_error { Tone::Error } else { Tone::Normal };
                    rows.extend(split_lines(output).into_iter().map(|l| (l, tone)));
                    self.section(&key, rows, full, None);
                }
            }
        }
    }
}

impl Builder {
    /// Summary row of a run of grouped tool calls; click or Enter expands it.
    fn group_row(&mut self, key: String, tools: &[&Block], state: &BlockState) {
        let expanded = state.is_expanded(&key);
        let focused = state.focus.as_deref() == Some(key.as_str());
        let (running, ok, error) = chat_polish::tool_counts(tools.iter().copied());
        let (status_icon, color) = if running > 0 {
            (Icon::Running, theme::STATUS_IDLE)
        } else if error > 0 {
            (Icon::Error, theme::STATUS_ERROR)
        } else {
            (Icon::Ok, theme::STATUS_RUNNING)
        };
        let marker = icons::g(if expanded {
            Icon::Expanded
        } else {
            Icon::Collapsed
        });
        let name = format!("{} herramientas", tools.len());
        let right = format!("  {}", icons::g(status_icon));
        let counts = chat_polish::counts_text(running, ok, error);
        let prefix_w = 6 + text_width(&name) + 1;
        let budget = self
            .width
            .saturating_sub(prefix_w + text_width(&right))
            .max(4);
        let lead = if focused { theme::selected_bar() } else { " " };
        let mut line = Line::from(vec![
            Span::styled(lead, Style::new().fg(theme::ACCENT)),
            Span::raw(" "),
            Span::styled(marker, Style::new().fg(theme::ACCENT)),
            Span::raw(" "),
            Span::styled(icons::g(Icon::ToolCall), Style::new().fg(theme::ACCENT)),
            Span::raw(" "),
            Span::styled(
                name,
                Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(truncate(&counts, budget), theme::dim()),
            Span::styled(right, Style::new().fg(color)),
        ]);
        if focused {
            line = line.style(Style::new().bg(theme::SURFACE_HIGH));
        }
        let row = self.lines.len();
        self.block_rows.push((key.clone(), row));
        self.hits.push(Hit {
            row,
            x0: 0,
            x1: self.width as u16,
            target: HitTarget::Toggle(key),
        });
        self.lines.push(line);
    }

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

    /// Inter-agent message (088): no user header and no user bar. A dim rule
    /// on the left, a compact muted header (direction, names, badge) and the
    /// body dimmed and indented.
    fn peer_rows(&mut self, message: &ChatMessage) {
        let rule_glyph = if icons::ascii_mode() { "| " } else { "│ " };
        let rule = || Span::styled(rule_glyph, Style::new().fg(theme::PEER_RULE));
        if let Some(peer) = &message.peer {
            let (head, badge) = peer_header(peer);
            let mut spans = vec![
                rule(),
                Span::styled(head, Style::new().fg(theme::PEER_MUTED)),
            ];
            if let Some((label, color)) = badge {
                spans.push(Span::raw(" "));
                spans.push(Span::styled(
                    format!("[{label}]"),
                    Style::new().fg(color).add_modifier(Modifier::BOLD),
                ));
            }
            self.lines.push(Line::from(spans));
        }
        let inner = self.width.saturating_sub(4).max(1);
        for row in wrap_words(&message_text(message), inner) {
            self.lines.push(Line::from(vec![
                rule(),
                Span::styled(format!("  {row}"), theme::dim()),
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

/// Header of an inter-agent message (088): its direction text and the badge
/// (label and color) that marks the kind. A plain tell has no badge.
fn peer_header(peer: &PeerMsg) -> (String, Option<(&'static str, Color)>) {
    let route = |from: &str, to: &str| format!("{} {from} → {to}", icons::peer_glyph(false));
    match peer.kind {
        PeerKind::Tell => (route(&peer.from, &peer.to), None),
        PeerKind::Ask => (
            format!("{} de {}", icons::peer_glyph(true), peer.from),
            Some(("ASK", theme::STATUS_IDLE)),
        ),
        PeerKind::Round => (
            route(&peer.from, &peer.to),
            Some(("RONDA", theme::PEER_ROUND)),
        ),
        PeerKind::Escalation => (
            route(&peer.from, &peer.to),
            Some(("ESCALATION", theme::STATUS_ERROR)),
        ),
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

/// True while the chat waits for the agent to start answering: the last
/// message is the user's (an empty chat waits for nothing), or the agent's last block is a finished tool call.
fn awaiting(messages: &[ChatMessage]) -> bool {
    let Some(last) = messages.iter().rev().find(|m| m.role != Role::System) else {
        return false;
    };
    match last.role {
        // A peer message is the one the agent answers, like the user's (088).
        Role::User | Role::Peer => true,
        _ => matches!(
            visible_blocks(last).last(),
            None | Some((
                _,
                Block::Tool {
                    result: Some(_),
                    ..
                }
            ))
        ),
    }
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
    let comfortable = cfg.density == Density::Comfortable;
    let streaming_at = input
        .thinking
        .map(|_| input.messages.len().saturating_sub(1));
    let mut any = false;
    let mut prev_system = false;
    for (mi, message) in input.messages.iter().enumerate() {
        let system = message.role == Role::System;
        if system && cfg.system_lines == SystemLines::Hide {
            continue;
        }
        let turn_start = any && matches!(message.role, Role::User | Role::Peer);
        let own_blank = turn_start && cfg.turn_separator == TurnSeparator::Line;
        if any && comfortable && !(system && prev_system) && !own_blank {
            b.blank();
        }
        if turn_start {
            b.lines.extend(chat_polish::separator_rows(
                cfg.turn_separator,
                b.width,
                comfortable,
            ));
        }
        any = true;
        prev_system = system;
        if system {
            b.system_rows(&message_text(message));
            continue;
        }
        if message.role == Role::Peer {
            b.peer_rows(message);
            continue;
        }
        b.header(message.role, input.agent, cfg.headers);
        let visible = visible_blocks(message);
        let agent = message.role == Role::Agent;
        let kinds: Vec<bool> = visible
            .iter()
            .map(|(_, bl)| matches!(bl, Block::Tool { .. }))
            .collect();
        for run in chat_polish::runs(&kinds, agent && cfg.group_tools) {
            match run {
                chat_polish::Run::Tools(ks) => {
                    let tools: Vec<&Block> = ks.iter().map(|&k| visible[k].1).collect();
                    let key = group_key(input.session, mi, visible[ks[0]].0);
                    let open = input.state.is_expanded(&key);
                    b.group_row(key, &tools, input.state);
                    if open {
                        for &k in &ks {
                            let (bi, block) = visible[k];
                            b.item(
                                block_key(input.session, mi, bi, 0),
                                block,
                                input.state,
                                input.cwd,
                                &cfg,
                            );
                        }
                    }
                }
                chat_polish::Run::One(k) => {
                    let (bi, block) = visible[k];
                    match block {
                        Block::Text(text) if agent => {
                            // The answer still arriving is never folded.
                            let fold_limit = cfg
                                .fold_rows()
                                .filter(|_| streaming_at != Some(mi) || k + 1 < visible.len());
                            for (pi, piece) in split_fences(text).into_iter().enumerate() {
                                let key = block_key(input.session, mi, bi, pi);
                                match piece {
                                    Piece::Text(t) => {
                                        let fold = fold_limit.map(|limit| Fold {
                                            full: input.state.full.contains(&key),
                                            key,
                                            limit,
                                        });
                                        b.text_with_refs(&t, true, fold.as_ref());
                                    }
                                    Piece::Code { lang, text, .. } => b.item(
                                        key,
                                        &Block::Code { lang, text },
                                        input.state,
                                        input.cwd,
                                        &cfg,
                                    ),
                                }
                            }
                        }
                        Block::Text(text) => b.text_with_refs(text, false, None),
                        other => b.item(
                            block_key(input.session, mi, bi, 0),
                            other,
                            input.state,
                            input.cwd,
                            &cfg,
                        ),
                    }
                }
            }
        }
        if agent && cfg.turn_footer {
            let (mut model, mut inp, mut out, mut cost) = (String::new(), 0u64, 0u64, None);
            for block in &message.blocks {
                if let Block::Usage {
                    model: m,
                    input_tokens,
                    output_tokens,
                    cost_micros,
                } = block
                {
                    if model.is_empty() {
                        model.clone_from(m);
                    }
                    inp += input_tokens;
                    out += output_tokens;
                    if let Some(c) = cost_micros {
                        cost = Some(cost.unwrap_or(0.0) + *c as f64 / 1_000_000.0);
                    }
                }
            }
            if let Some(line) = chat_polish::footer_line(&model, inp, out, cost, b.width) {
                b.lines.push(line);
            }
        }
    }
    if let Some(frame) = input.thinking.filter(|_| awaiting(input.messages))
        && let Some(line) = chat_polish::thinking_line(cfg.thinking_indicator, frame)
    {
        if any && comfortable {
            b.blank();
        }
        b.lines.push(line);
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
    use crate::config::ThinkingIndicator;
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
            peer: None,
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
            thinking: None,
        })
    }

    fn row_text(layout: &ChatLayout, row: usize) -> String {
        layout.lines[row]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
    }

    fn peer_msg(kind: PeerKind, from: &str, to: &str, body: &str) -> ChatMessage {
        ChatMessage {
            role: Role::Peer,
            blocks: vec![Block::Text(body.into())],
            peer: Some(PeerMsg {
                kind,
                from: from.into(),
                to: to.into(),
            }),
        }
    }

    #[test]
    fn peer_rows_have_no_user_header_and_a_badge_per_kind() {
        let msgs = [
            peer_msg(PeerKind::Tell, "orquestador-1", "programador-2", "hola"),
            peer_msg(PeerKind::Ask, "programador-1", "orquestador-1", "Rc o Arc?"),
            peer_msg(PeerKind::Round, "ronda", "orquestador-1", "[RONDA] estado"),
            peer_msg(
                PeerKind::Escalation,
                "orquestador-1",
                "usuario",
                "necesita tu respuesta",
            ),
        ];
        let l = lay(&msgs, &BlockState::default(), 60);
        let all: Vec<String> = (0..l.lines.len()).map(|r| row_text(&l, r)).collect();
        assert!(
            all.iter()
                .all(|r| !r.contains("usuario") || r.contains("→ usuario")),
            "{all:?}"
        );
        assert!(
            all.iter().any(|r| r == "│ ⇄ orquestador-1 → programador-2"),
            "{all:?}"
        );
        assert!(
            all.iter().any(|r| r == "│ ⇠ de programador-1 [ASK]"),
            "{all:?}"
        );
        assert!(
            all.iter()
                .any(|r| r.contains("[RONDA]") && r.contains("⇄ ronda")),
            "{all:?}"
        );
        assert!(all.iter().any(|r| r.contains("[ESCALATION]")), "{all:?}");
        let tell_row = all.iter().find(|r| r.contains("programador-2")).unwrap();
        assert!(
            !tell_row.contains('['),
            "a plain tell has no badge: {tell_row}"
        );
        assert!(
            all.iter().any(|r| r == "│   hola"),
            "body indented: {all:?}"
        );
    }

    #[test]
    fn peer_rows_use_ascii_fallback_glyphs() {
        let msgs = [peer_msg(
            PeerKind::Ask,
            "programador-1",
            "orquestador-1",
            "x",
        )];
        icons::with_ascii(true, || {
            let l = lay(&msgs, &BlockState::default(), 60);
            let all: Vec<String> = (0..l.lines.len()).map(|r| row_text(&l, r)).collect();
            assert!(
                all.iter().any(|r| r == "| <- de programador-1 [ASK]"),
                "{all:?}"
            );
        });
    }

    #[test]
    fn peer_rows_stay_away_from_the_user_bar() {
        let msgs = [
            ChatMessage::new(Role::User, "humano"),
            peer_msg(PeerKind::Tell, "orquestador-1", "programador-2", "hola"),
        ];
        let l = lay(&msgs, &BlockState::default(), 60);
        let peer_header = l
            .lines
            .iter()
            .find(|line| {
                line.spans
                    .iter()
                    .any(|s| s.content.contains("programador-2"))
            })
            .unwrap();
        assert!(
            peer_header
                .spans
                .iter()
                .all(|s| s.style.fg != Some(theme::ACCENT))
        );
        assert_eq!(peer_header.spans[0].style.fg, Some(theme::PEER_RULE));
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
                peer: None,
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
            thinking: None,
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
            thinking: None,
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
                thinking: None,
            });
            let row = l.block_rows[0].1;
            assert_eq!(row, usize::from(headers != HeaderStyle::None));
            assert_eq!(l.hit_at(2, row), Some(&HitTarget::Toggle("s/0/0/0".into())));
        }
    }

    // ------------------------------------------------ feature 069

    fn lay_all(
        messages: &[ChatMessage],
        state: &BlockState,
        chat: ChatConfig,
        thinking: Option<usize>,
        width: usize,
    ) -> (ChatLayout, Vec<String>) {
        let l = layout(&LayoutInput {
            messages,
            session: "s",
            width,
            agent: "claude-code",
            state,
            cwd: Path::new("."),
            chat,
            thinking,
        });
        let rows = (0..l.lines.len()).map(|r| row_text(&l, r)).collect();
        (l, rows)
    }

    fn cfg(f: impl FnOnce(&mut ChatConfig)) -> ChatConfig {
        let mut c = ChatConfig::default();
        f(&mut c);
        c
    }

    fn bash(id: &str, ok: bool) -> Block {
        Block::Tool {
            id: id.into(),
            name: "Bash".into(),
            args: json!({"command": id}),
            result: Some(("out".into(), !ok)),
        }
    }

    #[test]
    fn turn_separator_modes_between_turns_only() {
        let msgs = [
            user("uno"),
            agent(vec![Block::Text("r1".into())]),
            user("dos"),
        ];
        let rows = |sep, density| {
            let (_, r) = lay_all(
                &msgs,
                &BlockState::default(),
                cfg(|c| {
                    c.turn_separator = sep;
                    c.density = density;
                    c.headers = HeaderStyle::None;
                }),
                None,
                20,
            );
            r
        };
        let none = rows(TurnSeparator::None, Density::Comfortable);
        let space = rows(TurnSeparator::Space, Density::Comfortable);
        let line = rows(TurnSeparator::Line, Density::Comfortable);
        assert_eq!(space.len(), none.len() + 1);
        assert_eq!(line.len(), none.len() + 1);
        assert!(
            line.iter()
                .any(|r| r.chars().count() == 20 && r.chars().all(|c| c == '─' || c == '-'))
        );
        assert_eq!(
            line.iter().filter(|r| r.starts_with(['─', '-'])).count(),
            1,
            "first turn has none"
        );
        let compact = rows(TurnSeparator::Line, Density::Compact);
        assert_eq!(compact.len(), 4, "u, a, rule, u");
    }

    #[test]
    fn framed_code_has_header_and_borders_simple_does_not() {
        let msgs = vec![agent(vec![Block::Text("```rust\nlet a = 1;\n```".into())])];
        let mut state = BlockState::default();
        state.toggle("s/0/0/0");
        let (_, framed) = lay_all(&msgs, &state, ChatConfig::default(), None, 30);
        let top = framed
            .iter()
            .position(|r| r.contains("rust") && r.contains(['┌', '+']))
            .unwrap();
        let body = &framed[top + 1];
        assert!(
            body.trim_start().starts_with(['│', '|']) && body.contains("let a = 1;"),
            "{body:?}"
        );
        assert!(framed[top + 2].trim_start().starts_with(['└', '+']));
        let width = |r: &String| r.trim_end().chars().count();
        assert_eq!(width(&framed[top]), width(&framed[top + 1]));
        assert_eq!(width(&framed[top]), width(&framed[top + 2]));
        let (_, simple) = lay_all(
            &msgs,
            &state,
            cfg(|c| c.code_frames = CodeFrames::Simple),
            None,
            30,
        );
        assert!(simple.iter().all(|r| !r.contains(['┌', '└'])));
        assert!(simple.iter().any(|r| r == "    let a = 1;"));
    }

    #[test]
    fn framed_code_wraps_inside_the_frame() {
        let msgs = vec![agent(vec![Block::Text(format!(
            "```\n{}\n```",
            "x".repeat(50)
        ))])];
        let mut state = BlockState::default();
        state.toggle("s/0/0/0");
        let (l, rows) = lay_all(&msgs, &state, ChatConfig::default(), None, 24);
        assert!(rows.iter().any(|r| r.contains("codigo")));
        // The action buttons row is not wrapped (pre-existing); the frame is.
        for line in l.lines.iter().filter(|line| line.width() > 0).skip(2) {
            assert!(
                line.width() <= 24 || line.spans.len() > 6,
                "{:?}",
                line.spans
            );
        }
        assert!(rows.iter().any(|r| r.trim_start().starts_with(['│', '|'])));
    }

    #[test]
    fn consecutive_tools_group_into_one_row_with_counts() {
        let msgs = vec![agent(vec![
            Block::Text("antes".into()),
            bash("a", true),
            bash("b", true),
            bash("c", false),
            Block::Text("despues".into()),
        ])];
        let (l, rows) = lay_all(
            &msgs,
            &BlockState::default(),
            ChatConfig::default(),
            None,
            60,
        );
        let g = rows
            .iter()
            .position(|r| r.contains("3 herramientas"))
            .unwrap();
        assert!(
            rows[g].contains("2 ok") && rows[g].contains("1 error"),
            "{:?}",
            rows[g]
        );
        assert_eq!(rows.len(), 4, "header, text, group, text: {rows:?}");
        assert_eq!(l.hit_at(3, g), Some(&HitTarget::Toggle("s/0/1/g".into())));
        // Expanding shows each call.
        let mut state = BlockState::default();
        state.toggle("s/0/1/g");
        let (l, rows) = lay_all(&msgs, &state, ChatConfig::default(), None, 60);
        assert_eq!(
            rows.len(),
            7,
            "the three calls show under the group: {rows:?}"
        );
        assert!(l.block_rows.iter().any(|(k, _)| k == "s/0/1/g"));
        assert!(l.block_rows.iter().any(|(k, _)| k == "s/0/2/0"));
    }

    #[test]
    fn single_tool_and_group_off_stay_individual() {
        let one = vec![agent(vec![bash("a", true)])];
        let (_, rows) = lay_all(
            &one,
            &BlockState::default(),
            ChatConfig::default(),
            None,
            60,
        );
        assert!(!rows.iter().any(|r| r.contains("herramientas")));
        let two = vec![agent(vec![bash("a", true), bash("b", true)])];
        let (l, rows) = lay_all(
            &two,
            &BlockState::default(),
            cfg(|c| c.group_tools = false),
            None,
            60,
        );
        assert!(!rows.iter().any(|r| r.contains("herramientas")));
        assert_eq!(l.block_rows.len(), 2);
    }

    #[test]
    fn running_tool_marks_the_group_as_running() {
        let running = Block::Tool {
            id: "r".into(),
            name: "Bash".into(),
            args: json!({"command": "r"}),
            result: None,
        };
        let msgs = vec![agent(vec![bash("a", true), running])];
        let (_, rows) = lay_all(
            &msgs,
            &BlockState::default(),
            ChatConfig::default(),
            None,
            60,
        );
        assert!(rows.iter().any(|r| r.contains("1 en curso")), "{rows:?}");
    }

    #[test]
    fn items_for_hides_grouped_calls_until_expanded() {
        let msgs = vec![agent(vec![
            Block::Text("t".into()),
            bash("a", true),
            bash("b", true),
        ])];
        let chat = ChatConfig::default();
        let closed = items_for(&msgs, "s", &chat, &BlockState::default(), false);
        let keys: Vec<&str> = closed.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["s/0/1/g"]);
        let mut state = BlockState::default();
        state.toggle("s/0/1/g");
        let open = items_for(&msgs, "s", &chat, &state, false);
        let keys: Vec<&str> = open.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["s/0/1/g", "s/0/1/0", "s/0/2/0"]);
        let all = items_for(&msgs, "s", &chat, &BlockState::default(), true);
        assert_eq!(all.len(), 3);
        let off = items_for(
            &msgs,
            "s",
            &cfg(|c| c.group_tools = false),
            &BlockState::default(),
            false,
        );
        assert_eq!(off.len(), 2);
    }

    fn long_text(n: usize) -> String {
        (0..n)
            .map(|i| format!("fila {i}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    #[test]
    fn long_answers_fold_behind_ver_mas_and_expand() {
        // 30 paragraphs = 59 rows (blank rows between).
        let msgs = vec![agent(vec![Block::Text(long_text(30))])];
        let chat = cfg(|c| c.fold_long = 20);
        let (l, rows) = lay_all(&msgs, &BlockState::default(), chat, None, 40);
        let more = rows
            .iter()
            .position(|r| r.contains("ver mas (39 lineas)"))
            .unwrap_or_else(|| panic!("{rows:?}"));
        assert!(!rows.iter().any(|r| r.contains("fila 29")));
        assert!(matches!(l.hit_at(3, more), Some(HitTarget::More(k)) if k == "s/0/0/0"));
        let mut state = BlockState::default();
        state.toggle_full("s/0/0/0");
        let (_, rows) = lay_all(&msgs, &state, chat, None, 40);
        assert!(rows.iter().any(|r| r.contains("fila 29")));
        assert!(rows.iter().any(|r| r.contains("ver menos")));
    }

    #[test]
    fn fold_never_and_short_answers_are_untouched() {
        let msgs = vec![agent(vec![Block::Text(long_text(30))])];
        let (_, rows) = lay_all(
            &msgs,
            &BlockState::default(),
            cfg(|c| c.fold_long = 0),
            None,
            40,
        );
        assert!(rows.iter().any(|r| r.contains("fila 29")));
        assert!(!rows.iter().any(|r| r.contains("ver mas")));
        let short = vec![agent(vec![Block::Text(long_text(5))])];
        let (_, rows) = lay_all(
            &short,
            &BlockState::default(),
            cfg(|c| c.fold_long = 20),
            None,
            40,
        );
        assert!(!rows.iter().any(|r| r.contains("ver mas")));
    }

    #[test]
    fn fold_threshold_counts_wrapped_rows() {
        // One paragraph wrapping to many rows is folded too.
        let text = "palabra ".repeat(60);
        let msgs = vec![agent(vec![Block::Text(text)])];
        let (_, rows) = lay_all(
            &msgs,
            &BlockState::default(),
            cfg(|c| c.fold_long = 20),
            None,
            12,
        );
        let more = rows
            .iter()
            .find(|r| r.contains("ver mas"))
            .unwrap_or_else(|| panic!("{rows:?}"));
        let shown = rows.iter().filter(|r| r.contains("palabra")).count();
        assert_eq!(shown, 20);
        assert!(more.contains("lineas"));
    }

    #[test]
    fn answer_still_streaming_is_not_folded() {
        let msgs = vec![user("q"), agent(vec![Block::Text(long_text(30))])];
        let chat = cfg(|c| c.fold_long = 20);
        let (_, rows) = lay_all(&msgs, &BlockState::default(), chat, Some(0), 40);
        assert!(rows.iter().any(|r| r.contains("fila 29")));
        assert!(!rows.iter().any(|r| r.contains("ver mas")));
    }

    fn usage(model: &str, i: u64, o: u64, cost: Option<f64>) -> Block {
        let mut v = Vec::new();
        add_usage(&mut v, model, i, o, cost);
        v.pop().unwrap()
    }

    #[test]
    fn add_usage_sums_into_one_block_and_keeps_unknown_cost_unknown() {
        let mut v = vec![Block::Text("x".into())];
        add_usage(&mut v, "m", 10, 5, None);
        add_usage(&mut v, "", 1, 1, None);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1], usage("m", 11, 6, None));
        add_usage(&mut v, "m", 0, 0, Some(0.25));
        add_usage(&mut v, "m", 0, 0, Some(0.5));
        assert_eq!(v[1], usage("m", 11, 6, Some(0.75)));
    }

    #[test]
    fn turn_footer_shows_model_tokens_and_cost_when_known() {
        let msgs = vec![agent(vec![
            Block::Text("hola".into()),
            usage("sonnet", 1200, 340, Some(0.0123)),
        ])];
        let (l, rows) = lay_all(
            &msgs,
            &BlockState::default(),
            ChatConfig::default(),
            None,
            80,
        );
        let foot = rows.last().unwrap();
        assert!(
            foot.contains("sonnet")
                && foot.contains("1.2k ent / 340 sal")
                && foot.contains("$0.0123"),
            "{foot:?}"
        );
        assert!(
            l.block_rows.is_empty(),
            "the usage block is not collapsible"
        );
        assert!(items(&msgs, "s").is_empty());
        let (_, off) = lay_all(
            &msgs,
            &BlockState::default(),
            cfg(|c| c.turn_footer = false),
            None,
            80,
        );
        assert!(!off.iter().any(|r| r.contains("sonnet")));
        let none = vec![agent(vec![
            Block::Text("hola".into()),
            usage("sonnet", 0, 0, None),
        ])];
        let (_, rows) = lay_all(
            &none,
            &BlockState::default(),
            ChatConfig::default(),
            None,
            80,
        );
        assert!(
            !rows.iter().any(|r| r.contains("sonnet")),
            "no data, no footer"
        );
    }

    #[test]
    fn footer_goes_after_the_last_block_even_when_usage_came_first() {
        let msgs = vec![agent(vec![
            usage("m", 5, 5, None),
            Block::Text("cuerpo".into()),
        ])];
        let (_, rows) = lay_all(
            &msgs,
            &BlockState::default(),
            ChatConfig::default(),
            None,
            40,
        );
        let body = rows.iter().position(|r| r.contains("cuerpo")).unwrap();
        assert!(rows[body + 1].contains("5 ent"));
    }

    #[test]
    fn thinking_row_follows_the_user_turn_and_options() {
        let msgs = [user("hola")];
        let at = |c: ChatConfig, t| lay_all(&msgs, &BlockState::default(), c, t, 30).1;
        assert!(
            !at(ChatConfig::default(), None)
                .iter()
                .any(|r| r.contains("pensando"))
        );
        assert!(
            at(ChatConfig::default(), Some(0))
                .last()
                .unwrap()
                .contains("pensando")
        );
        let hidden = at(
            cfg(|c| c.thinking_indicator = ThinkingIndicator::Hidden),
            Some(0),
        );
        assert!(!hidden.iter().any(|r| r.contains("pensando")));
        let a0 = at(ChatConfig::default(), Some(0)).last().unwrap().clone();
        let a1 = at(ChatConfig::default(), Some(1)).last().unwrap().clone();
        assert_ne!(a0, a1);
        let stat = cfg(|c| c.thinking_indicator = ThinkingIndicator::Static);
        assert_eq!(at(stat, Some(0)).last(), at(stat, Some(5)).last());
    }

    #[test]
    fn thinking_row_hides_while_text_streams_or_a_tool_runs() {
        let streaming = [user("q"), agent(vec![Block::Text("respuesta".into())])];
        let (_, rows) = lay_all(
            &streaming,
            &BlockState::default(),
            ChatConfig::default(),
            Some(0),
            30,
        );
        assert!(!rows.iter().any(|r| r.contains("pensando")));
        let running = Block::Tool {
            id: "r".into(),
            name: "Bash".into(),
            args: json!({}),
            result: None,
        };
        let msgs = [user("q"), agent(vec![running])];
        let (_, rows) = lay_all(
            &msgs,
            &BlockState::default(),
            ChatConfig::default(),
            Some(0),
            30,
        );
        assert!(!rows.iter().any(|r| r.contains("pensando")));
        let done = [user("q"), agent(vec![bash("a", true)])];
        let (_, rows) = lay_all(
            &done,
            &BlockState::default(),
            ChatConfig::default(),
            Some(0),
            30,
        );
        assert!(
            rows.last().unwrap().contains("pensando"),
            "between tool and next step"
        );
    }

    #[test]
    fn markdown_rows_count_what_is_painted_for_tables() {
        let text = "| a | b |\n|---|---|\n| uno | dos tres cuatro cinco |";
        let msgs = vec![agent(vec![Block::Text(text.into())])];
        for width in [10usize, 16, 40] {
            let (l, rows) = lay_all(
                &msgs,
                &BlockState::default(),
                ChatConfig::default(),
                None,
                width,
            );
            for line in l.lines.iter().skip(1) {
                assert!(line.width() <= width, "{width}: {:?}", line.spans);
            }
            assert_eq!(rows.len(), l.lines.len());
        }
    }
}
