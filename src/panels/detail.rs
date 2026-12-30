//! Agent detail view: live reasoning, tool calls and the subagent tree of one agent.
//! Opened from the Agents panel; it replaces the main area while open.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::agent::event::AgentEvent;
use crate::app::PAGE_LINES;
use crate::icons::{self, Icon};
use crate::panels::agents::AgentInfo;
use crate::theme::{self, Status};
use crate::usage::{self, UsageSnapshot};
use crate::wrap;

pub const TITLE_HEADER: &str = "Agente";
pub const TITLE_REASONING: &str = "Razonamiento";
pub const TITLE_TOOLS: &str = "Herramientas";
pub const TITLE_SUBAGENTS: &str = "Subagentes";

/// Marker of a collapsed tool call.
#[cfg(test)]
pub const COLLAPSED: &str = "▸";
/// Marker of an expanded tool call.
#[cfg(test)]
pub const EXPANDED: &str = "▾";

/// One tool call, paired with its result once the matching `ToolResult` arrives.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolEntry {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
    pub result: Option<ToolOutput>,
    pub expanded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub output: String,
    pub is_error: bool,
}

/// A spawned subagent. `parent_id` may name another subagent (nesting) or
/// anything else (e.g. the tool call that spawned it), which makes it a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentNode {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub status: Status,
}

/// View state for one agent, built by applying its `AgentEvent` stream.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentDetail {
    pub name: String,
    pub model: String,
    pub status: Status,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// `None` until the CLI reports a cost; shown only when known.
    pub cost_usd: Option<f64>,
    pub reasoning: String,
    /// Lines scrolled up from the newest reasoning line. 0 = tail-follow.
    pub reasoning_scroll: usize,
    pub tools: Vec<ToolEntry>,
    /// Index of the highlighted tool call. Always 0 when there are none.
    pub selected_tool: usize,
    pub subagents: Vec<SubagentNode>,
    /// Runs without permission checks (shows the YOLO warning badge).
    pub yolo: bool,
    /// Agent kind, picks the usage bar of the header (feature 080).
    pub agent: String,
}

impl AgentDetail {
    /// Empty view for `info`, carrying over its header data.
    pub fn new(info: &AgentInfo) -> Self {
        Self {
            name: info.name.clone(),
            agent: info.agent.clone(),
            model: info.model.clone(),
            status: info.status,
            input_tokens: info.input_tokens,
            output_tokens: info.output_tokens,
            cache_read_tokens: info.cache_read_tokens,
            cache_creation_tokens: info.cache_creation_tokens,
            cost_usd: info.cost_usd,
            reasoning: String::new(),
            reasoning_scroll: 0,
            tools: Vec::new(),
            selected_tool: 0,
            subagents: Vec::new(),
            yolo: info.yolo,
        }
    }

    /// Folds one event into the view. `Text` is the final answer, not part of
    /// this view, so it is ignored. A `ToolResult` whose id matches no call is dropped.
    pub fn apply(&mut self, event: &AgentEvent) {
        match event {
            // Blank reasoning (e.g. redacted blocks) carries nothing to show.
            AgentEvent::Thinking(text) => {
                if !text.trim().is_empty() {
                    self.reasoning.push_str(text);
                }
            }
            // Questions are answered through the picker, not shown here.
            AgentEvent::Text(_)
            | AgentEvent::Question { .. }
            | AgentEvent::Context { .. }
            | AgentEvent::ContextCleared => {}
            AgentEvent::ToolCall { id, name, args } => self.tools.push(ToolEntry {
                id: id.clone(),
                name: name.clone(),
                args: args.clone(),
                result: None,
                expanded: false,
            }),
            AgentEvent::ToolResult {
                id,
                output,
                is_error,
            } => {
                if let Some(tool) = self
                    .tools
                    .iter_mut()
                    .find(|tool| tool.id == *id && tool.result.is_none())
                {
                    tool.result = Some(ToolOutput {
                        output: output.clone(),
                        is_error: *is_error,
                    });
                }
                // The result of the tool that spawned a subagent ends it.
                if let Some(node) = self
                    .subagents
                    .iter_mut()
                    .find(|n| n.id == *id && n.status == Status::Running)
                {
                    node.status = if *is_error {
                        Status::Error
                    } else {
                        Status::Idle
                    };
                }
            }
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                cost_usd,
                ..
            } => {
                self.input_tokens = self.input_tokens.saturating_add(*input_tokens);
                self.output_tokens = self.output_tokens.saturating_add(*output_tokens);
                self.cache_read_tokens = self.cache_read_tokens.saturating_add(*cache_read_tokens);
                self.cache_creation_tokens = self
                    .cache_creation_tokens
                    .saturating_add(*cache_creation_tokens);
                if let Some(cost) = cost_usd {
                    self.cost_usd = Some(self.cost_usd.unwrap_or(0.0) + cost);
                }
            }
            AgentEvent::SubagentEnd { id } => {
                if let Some(node) = self
                    .subagents
                    .iter_mut()
                    .find(|n| n.id == *id && n.status == Status::Running)
                {
                    node.status = Status::Idle;
                }
            }
            AgentEvent::SubagentSpawn {
                id,
                parent_id,
                name,
            } => {
                if !self.subagents.iter().any(|node| node.id == *id) {
                    self.subagents.push(SubagentNode {
                        id: id.clone(),
                        name: name.clone(),
                        parent_id: parent_id.clone(),
                        status: Status::Running,
                    });
                }
            }
        }
    }

    /// True when there is reasoning to show. The panel is hidden otherwise.
    pub fn has_reasoning(&self) -> bool {
        !self.reasoning.trim().is_empty()
    }

    /// Handles keys that belong to this view. Returns true when consumed.
    /// Esc is not handled here: the owner closes the view.
    pub fn handle_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Up => self.select_prev_tool(),
            KeyCode::Down => self.select_next_tool(),
            KeyCode::Enter => self.toggle_selected_tool(),
            KeyCode::PageUp => self.scroll_reasoning_up(usize::from(PAGE_LINES)),
            KeyCode::PageDown => self.scroll_reasoning_down(usize::from(PAGE_LINES)),
            _ => return false,
        }
        true
    }

    pub fn select_next_tool(&mut self) {
        if !self.tools.is_empty() {
            self.selected_tool = (self.selected_tool + 1).min(self.tools.len() - 1);
        }
    }

    pub fn select_prev_tool(&mut self) {
        self.selected_tool = self.selected_tool.saturating_sub(1);
    }

    /// Expands or collapses the highlighted tool call. No-op without tools.
    pub fn toggle_selected_tool(&mut self) {
        if let Some(tool) = self.tools.get_mut(self.selected_tool) {
            tool.expanded = !tool.expanded;
        }
    }

    pub fn scroll_reasoning_up(&mut self, lines: usize) {
        self.reasoning_scroll = self.reasoning_scroll.saturating_add(lines);
    }

    pub fn scroll_reasoning_down(&mut self, lines: usize) {
        self.reasoning_scroll = self.reasoning_scroll.saturating_sub(lines);
    }
}

/// Subagents in tree order, each with its box-drawing prefix (`├─ `, `└─ `, with
/// `│  ` guides for deeper levels). Returns `(prefix, index into nodes)` pairs.
pub fn subagent_tree(nodes: &[SubagentNode]) -> Vec<(String, usize)> {
    let parents: Vec<Option<usize>> = (0..nodes.len())
        .map(|index| parent_index(nodes, index))
        .collect();
    let mut rows = Vec::new();
    let mut seen = vec![false; nodes.len()];
    for root in (0..nodes.len()).filter(|&i| parents[i].is_none()) {
        push_subagent(nodes, &parents, root, "", "", &mut seen, &mut rows);
    }
    // Nodes in a parent cycle have no root; list them flat so none disappear.
    for index in 0..nodes.len() {
        push_subagent(nodes, &parents, index, "", "", &mut seen, &mut rows);
    }
    rows
}

/// Index of the subagent named by `nodes[index].parent_id`, if there is one.
fn parent_index(nodes: &[SubagentNode], index: usize) -> Option<usize> {
    let parent = nodes[index].parent_id.as_ref()?;
    nodes
        .iter()
        .enumerate()
        .find(|(other, node)| *other != index && node.id == *parent)
        .map(|(other, _)| other)
}

fn push_subagent(
    nodes: &[SubagentNode],
    parents: &[Option<usize>],
    index: usize,
    own_prefix: &str,
    indent: &str,
    seen: &mut [bool],
    rows: &mut Vec<(String, usize)>,
) {
    if seen[index] {
        return;
    }
    seen[index] = true;
    rows.push((own_prefix.to_string(), index));
    let children: Vec<usize> = (0..nodes.len())
        .filter(|&child| parents[child] == Some(index))
        .collect();
    for (position, &child) in children.iter().enumerate() {
        let last = position + 1 == children.len();
        let connector = if last { "└─ " } else { "├─ " };
        let guide = if last { "   " } else { "│  " };
        let child_prefix = format!("{indent}{connector}");
        let child_indent = format!("{indent}{guide}");
        push_subagent(
            nodes,
            parents,
            child,
            &child_prefix,
            &child_indent,
            seen,
            rows,
        );
    }
}

/// Fake event sequence seeding the detail view of each mock agent until the
/// session layer feeds real events.
#[cfg(test)]
pub fn fake_events() -> Vec<AgentEvent> {
    vec![
        AgentEvent::Thinking("Revisar el adaptador de Codex: el ToolCall llega sin id.\n".into()),
        AgentEvent::Thinking("Buscar donde se parsea el evento y añadir el id.".into()),
        AgentEvent::ToolCall {
            id: "t1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "src/agent/codex.rs"}),
        },
        AgentEvent::ToolResult {
            id: "t1".into(),
            output: "fn parse_tool_call(line: &str) -> Option<AgentEvent>\n".into(),
            is_error: false,
        },
        AgentEvent::ToolCall {
            id: "t2".into(),
            name: "bash".into(),
            args: serde_json::json!({"cmd": "cargo test codex"}),
        },
        AgentEvent::ToolResult {
            id: "t2".into(),
            output: "error[E0425]: cannot find value `id`".into(),
            is_error: true,
        },
        AgentEvent::SubagentSpawn {
            id: "s1".into(),
            parent_id: Some("t2".into()),
            name: "tester".into(),
        },
        AgentEvent::SubagentSpawn {
            id: "s2".into(),
            parent_id: Some("s1".into()),
            name: "fixer".into(),
        },
        AgentEvent::Usage {
            input_tokens: 1200,
            output_tokens: 340,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: None,
            off_context: false,
        },
    ]
}

/// `cache r N w M` when there is any cache traffic, `None` otherwise.
pub fn cache_text(cache_read: u64, cache_creation: u64) -> Option<String> {
    (cache_read > 0 || cache_creation > 0)
        .then(|| format!("cache r {cache_read} w {cache_creation}"))
}

/// Token counts as one line: `in N out M`, plus the cache part when present.
/// Cache tokens are never added to `in`.
pub fn tokens_text(input: u64, output: u64, cache_read: u64, cache_creation: u64) -> String {
    let mut text = format!("in {input} out {output}");
    if let Some(cache) = cache_text(cache_read, cache_creation) {
        text.push_str("  ");
        text.push_str(&cache);
    }
    text
}

/// Areas shorter than this many rows use the compact layout (feature 075).
const COMPACT_BELOW: u16 = 16;
const HEADER_ROWS: u16 = 5;
/// Compact header: one row with name, status and tokens, no border.
const COMPACT_HEADER_ROWS: u16 = 1;
/// A bordered panel with one visible row.
const MIN_PANEL_ROWS: u16 = 3;

/// Draws the detail view into `area`. Below `COMPACT_BELOW` rows the header
/// shrinks to one row, subagents show only when they fit, and the tool list
/// keeps the selected call in view (the newest ones when it is the last).
/// `usage` is the agent's usage bar for the header (feature 080), if it has one.
pub fn render(frame: &mut Frame, area: Rect, detail: &AgentDetail, usage: Option<&UsageSnapshot>) {
    let compact = area.height < COMPACT_BELOW;
    let subagent_rows = subagent_tree(&detail.subagents);
    let subagent_height = subagent_height(&subagent_rows, area.height, compact);
    let header_height = if compact {
        COMPACT_HEADER_ROWS
    } else {
        HEADER_ROWS
    };
    // No reasoning: the panel is hidden and the tools take its rows. Too short
    // for a header and two bordered panels: reasoning gives way and the tools
    // keep every row left.
    let show_reasoning = detail.has_reasoning()
        && (!compact || area.height >= COMPACT_HEADER_ROWS + 2 * MIN_PANEL_ROWS);
    let reasoning_height = if show_reasoning {
        Constraint::Fill(1)
    } else {
        Constraint::Length(0)
    };
    let [header, reasoning, tools, subagents] = Layout::vertical([
        Constraint::Length(header_height),
        reasoning_height,
        Constraint::Fill(2),
        Constraint::Length(subagent_height),
    ])
    .areas(area);

    if compact {
        render_header_compact(frame, header, detail, usage);
    } else {
        render_header(frame, header, detail, usage);
    }
    if show_reasoning {
        render_reasoning(frame, reasoning, detail);
    }
    render_tools(frame, tools, detail);
    if !compact || subagent_height > 0 {
        render_subagents(frame, subagents, &subagent_rows, detail);
    }
}

/// Rows of the subagent panel. Full layout: always shown (`sin subagentes`).
/// Compact: hidden without subagents, and only when the tools keep their rows.
fn subagent_height(rows: &[(String, usize)], area_height: u16, compact: bool) -> u16 {
    let wanted = u16::try_from(rows.len().max(1))
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    if !compact {
        return wanted;
    }
    if rows.is_empty() {
        return 0;
    }
    let room = area_height.saturating_sub(COMPACT_HEADER_ROWS + MIN_PANEL_ROWS);
    let height = wanted.min(room);
    if height < MIN_PANEL_ROWS { 0 } else { height }
}

/// One-row header of the compact layout: name, status, YOLO and tokens.
fn render_header_compact(
    frame: &mut Frame,
    area: Rect,
    detail: &AgentDetail,
    usage: Option<&UsageSnapshot>,
) {
    let mut spans = vec![
        Span::styled(
            detail.name.as_str(),
            Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        theme::status_badge(detail.status),
    ];
    if detail.yolo {
        spans.push(Span::raw(" "));
        spans.push(theme::yolo_badge());
    }
    spans.push(Span::styled(
        format!(
            "  {}",
            tokens_text(
                detail.input_tokens,
                detail.output_tokens,
                detail.cache_read_tokens,
                detail.cache_creation_tokens,
            )
        ),
        Style::new().fg(theme::TEXT_SECONDARY),
    ));
    let line = Line::from(spans);
    let used = line.width() as u16;
    frame.render_widget(Paragraph::new(line), area);
    if let Some(snap) = usage {
        usage::render_after(frame, area, used, snap, Style::new());
    }
}

fn render_header(
    frame: &mut Frame,
    area: Rect,
    detail: &AgentDetail,
    usage: Option<&UsageSnapshot>,
) {
    let block = theme::panel_block(
        theme::panel_title(icons::agent_icon(&detail.model), TITLE_HEADER, None, false),
        false,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let model = Line::styled(
        detail.model.as_str(),
        Style::new().fg(theme::TEXT_SECONDARY),
    );
    let model_width = model.width() as u16;
    let lines = vec![
        Line::from(
            vec![
                Span::styled(
                    detail.name.as_str(),
                    Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
                theme::status_badge(detail.status),
            ]
            .into_iter()
            .chain(detail.yolo.then(|| Span::raw(" ")))
            .chain(detail.yolo.then(theme::yolo_badge))
            .collect::<Vec<_>>(),
        ),
        model,
        Line::styled(
            match detail.cost_usd {
                Some(cost) => format!(
                    "{}  ${cost:.4}",
                    tokens_text(
                        detail.input_tokens,
                        detail.output_tokens,
                        detail.cache_read_tokens,
                        detail.cache_creation_tokens,
                    )
                ),
                None => tokens_text(
                    detail.input_tokens,
                    detail.output_tokens,
                    detail.cache_read_tokens,
                    detail.cache_creation_tokens,
                ),
            },
            Style::new().fg(theme::TEXT),
        ),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
    if let (Some(snap), true) = (usage, inner.height >= 2) {
        let model_row = Rect::new(inner.x, inner.y + 1, inner.width, 1);
        usage::render_after(frame, model_row, model_width, snap, Style::new());
    }
}

fn render_reasoning(frame: &mut Frame, area: Rect, detail: &AgentDetail) {
    let block = theme::panel_block(
        theme::panel_title(Icon::Chat, TITLE_REASONING, None, false),
        false,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Only drawn when `has_reasoning()` (see `render`).
    let lines: Vec<Line> = detail
        .reasoning
        .split('\n')
        .map(|segment| Line::styled(segment, Style::new().fg(theme::TEXT)))
        .collect();

    // Tail-follow: the same paragraph that is drawn gives the row count (feature 056).
    let paragraph = wrap::paragraph(lines);
    let rows = paragraph.line_count(inner.width);
    let max_scroll = rows.saturating_sub(inner.height as usize);
    let from_bottom = detail.reasoning_scroll.min(max_scroll);
    let top = u16::try_from(max_scroll - from_bottom).unwrap_or(u16::MAX);

    frame.render_widget(paragraph.scroll((top, 0)), inner);
}

fn render_tools(frame: &mut Frame, area: Rect, detail: &AgentDetail) {
    let block = theme::panel_block(
        theme::panel_title(Icon::ToolCall, TITLE_TOOLS, Some(detail.tools.len()), true),
        true,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if detail.tools.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "sin herramientas",
                Style::new().fg(theme::TEXT_SECONDARY),
            )),
            inner,
        );
        return;
    }

    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    for (index, tool) in detail.tools.iter().enumerate() {
        let selected = index == detail.selected_tool;
        if selected {
            selected_line = lines.len();
        }
        let (bar, name_style) = if selected {
            (
                Span::styled(theme::selected_bar(), theme::selected_bar_style()),
                Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
            )
        } else {
            (Span::raw(" "), Style::new().fg(theme::TEXT))
        };
        let marker = if tool.expanded {
            icons::g(Icon::Expanded)
        } else {
            icons::g(Icon::Collapsed)
        };
        let (state, state_color) = match &tool.result {
            None => ("pendiente", theme::TEXT_SECONDARY),
            Some(result) if result.is_error => ("error", theme::STATUS_ERROR),
            Some(_) => ("ok", theme::STATUS_RUNNING),
        };
        lines.push(Line::from(vec![
            bar,
            Span::raw(format!(" {marker} ")),
            Span::styled(
                format!("{} ", icons::g(icons::tool_icon(&tool.name))),
                Style::new().fg(theme::TEXT_SECONDARY),
            ),
            Span::styled(tool.name.clone(), name_style),
            Span::styled(format!("  {state}"), Style::new().fg(state_color)),
        ]));

        if tool.expanded {
            let args =
                serde_json::to_string_pretty(&tool.args).unwrap_or_else(|_| tool.args.to_string());
            lines.push(Line::styled(
                "    args",
                Style::new().fg(theme::TEXT_SECONDARY),
            ));
            for arg_line in args.lines() {
                lines.push(Line::styled(
                    format!("    {arg_line}"),
                    Style::new().fg(theme::TEXT),
                ));
            }
            lines.push(Line::styled(
                "    salida",
                Style::new().fg(theme::TEXT_SECONDARY),
            ));
            match &tool.result {
                None => lines.push(Line::styled(
                    "    (sin resultado todavia)",
                    Style::new().fg(theme::TEXT_SECONDARY),
                )),
                Some(result) => {
                    let color = if result.is_error {
                        theme::STATUS_ERROR
                    } else {
                        theme::TEXT
                    };
                    for output_line in result.output.lines() {
                        lines.push(Line::styled(
                            format!("    {output_line}"),
                            Style::new().fg(color),
                        ));
                    }
                }
            }
        }
    }

    // Keep the highlighted tool call on screen. Lines are not wrapped so that
    // line indexes match rows. A selection in the last `visible` rows shows the
    // tail (the newest calls); otherwise it sits on the bottom row.
    let visible = inner.height as usize;
    let tail = lines.len().saturating_sub(visible);
    let top = if selected_line >= tail {
        tail
    } else {
        (selected_line + 1).saturating_sub(visible)
    };
    frame.render_widget(
        Paragraph::new(lines).scroll((u16::try_from(top).unwrap_or(u16::MAX), 0)),
        inner,
    );
}

fn render_subagents(frame: &mut Frame, area: Rect, rows: &[(String, usize)], detail: &AgentDetail) {
    let block = theme::panel_block(
        theme::panel_title(
            Icon::Agents,
            TITLE_SUBAGENTS,
            Some(detail.subagents.len()),
            false,
        ),
        false,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines: Vec<Line> = if rows.is_empty() {
        vec![Line::styled(
            " sin subagentes",
            Style::new().fg(theme::TEXT_SECONDARY),
        )]
    } else {
        rows.iter()
            .map(|(prefix, index)| {
                let node = &detail.subagents[*index];
                Line::from(vec![
                    Span::styled(
                        format!(" {prefix}{}  ", node.name),
                        Style::new().fg(theme::TEXT),
                    ),
                    theme::status_badge(node.status),
                ])
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crossterm::event::KeyEvent;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    const WIDTH: u16 = 80;
    const HEIGHT: u16 = 30;

    fn info() -> AgentInfo {
        AgentInfo::new("claude-1", "claude-1", "claude-sonnet", Status::Running)
    }

    fn call(id: &str) -> AgentEvent {
        AgentEvent::ToolCall {
            id: id.into(),
            name: format!("tool-{id}"),
            args: serde_json::json!({"n": id}),
        }
    }

    fn result(id: &str, output: &str, is_error: bool) -> AgentEvent {
        AgentEvent::ToolResult {
            id: id.into(),
            output: output.into(),
            is_error,
        }
    }

    fn spawn(id: &str, parent: Option<&str>) -> AgentEvent {
        AgentEvent::SubagentSpawn {
            id: id.into(),
            parent_id: parent.map(Into::into),
            name: format!("sub-{id}"),
        }
    }

    fn render_detail(detail: &AgentDetail) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), detail, None))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    #[test]
    fn header_shows_the_usage_bar_on_the_model_row_when_given() {
        use crate::usage::{UsageSnapshot, UsageWindow};
        let snap = UsageSnapshot {
            windows: vec![UsageWindow {
                label: "7d".into(),
                percent: 86.0,
                resets_in: None,
                cap_percent: None,
            }],
            ..Default::default()
        };
        let detail = AgentDetail::new(&info());
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &detail, Some(&snap)))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        // Border row 0, name row 1, model row 2 ("claude-sonnet").
        let model_row: String = (0..WIDTH)
            .map(|x| buffer[(x, 2)].symbol().to_string())
            .collect();
        assert!(
            model_row.contains("claude-sonnet") && model_row.contains("86%"),
            "{model_row:?}"
        );
        let name_row: String = (0..WIDTH)
            .map(|x| buffer[(x, 1)].symbol().to_string())
            .collect();
        assert!(!name_row.contains('%'), "{name_row:?}");
        assert!(!buffer_text(&render_detail(&detail)).contains('%'));
    }

    #[test]
    fn apply_matches_results_to_calls_by_id() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&call("t1"));
        detail.apply(&call("t2"));
        detail.apply(&result("t2", "dos", true));
        detail.apply(&result("t1", "uno", false));
        detail.apply(&result("ghost", "nadie", false));

        assert_eq!(detail.tools.len(), 2);
        assert_eq!(detail.tools[0].id, "t1");
        assert_eq!(
            detail.tools[0].result,
            Some(ToolOutput {
                output: "uno".into(),
                is_error: false
            })
        );
        assert_eq!(
            detail.tools[1].result,
            Some(ToolOutput {
                output: "dos".into(),
                is_error: true
            })
        );
    }

    #[test]
    fn apply_accumulates_reasoning_and_usage() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&AgentEvent::Thinking("hola ".into()));
        detail.apply(&AgentEvent::Thinking("mundo".into()));
        detail.apply(&AgentEvent::Usage {
            input_tokens: 10,
            output_tokens: 4,
            cache_read_tokens: 6,
            cache_creation_tokens: 2,
            cost_usd: Some(0.5),
            off_context: false,
        });
        detail.apply(&AgentEvent::Text("ignorado".into()));
        assert_eq!(detail.reasoning, "hola mundo");
        assert_eq!((detail.input_tokens, detail.output_tokens), (10, 4));
        assert_eq!(
            (detail.cache_read_tokens, detail.cache_creation_tokens),
            (6, 2)
        );
        assert_eq!(detail.cost_usd, Some(0.5));
    }

    #[test]
    fn cost_is_unknown_until_reported() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&AgentEvent::Usage {
            input_tokens: 1,
            output_tokens: 1,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: None,
            off_context: false,
        });
        assert_eq!(detail.cost_usd, None);
    }

    #[test]
    fn tokens_text_shows_cache_only_when_present() {
        assert_eq!(tokens_text(5, 7, 0, 0), "in 5 out 7");
        assert_eq!(tokens_text(5, 7, 20, 10), "in 5 out 7  cache r 20 w 10");
    }

    #[test]
    fn enter_toggles_selected_tool() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&call("t1"));
        detail.apply(&call("t2"));
        assert!(detail.handle_key(KeyCode::Enter));
        assert!(detail.tools[0].expanded);
        assert!(detail.handle_key(KeyCode::Down));
        assert!(detail.handle_key(KeyCode::Down));
        assert_eq!(detail.selected_tool, 1, "clamped at last tool");
        assert!(detail.handle_key(KeyCode::Enter));
        assert!(detail.tools[1].expanded);
        assert!(detail.handle_key(KeyCode::Up));
        assert!(detail.handle_key(KeyCode::Enter));
        assert!(!detail.tools[0].expanded, "collapsed again");
    }

    #[test]
    fn reasoning_follows_tail_until_scrolled() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&AgentEvent::Thinking("a".into()));
        assert_eq!(detail.reasoning_scroll, 0);
        detail.handle_key(KeyCode::PageUp);
        assert_eq!(detail.reasoning_scroll, usize::from(PAGE_LINES));
        detail.handle_key(KeyCode::PageDown);
        detail.handle_key(KeyCode::PageDown);
        assert_eq!(detail.reasoning_scroll, 0, "never below the tail");
    }

    #[test]
    fn subagent_tree_nests_by_parent_id() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&spawn("s1", Some("t1")));
        detail.apply(&spawn("s2", Some("s1")));
        detail.apply(&spawn("s3", Some("s1")));
        detail.apply(&spawn("s4", Some("s2")));
        let rows: Vec<(String, String)> = subagent_tree(&detail.subagents)
            .into_iter()
            .map(|(prefix, index)| (prefix, detail.subagents[index].id.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("".to_string(), "s1".to_string()),
                ("├─ ".to_string(), "s2".to_string()),
                ("│  └─ ".to_string(), "s4".to_string()),
                ("└─ ".to_string(), "s3".to_string()),
            ]
        );
    }

    #[test]
    fn subagent_with_unknown_parent_is_a_root() {
        let nodes = vec![SubagentNode {
            id: "s9".into(),
            name: "orphan".into(),
            parent_id: Some("nope".into()),
            status: Status::Running,
        }];
        let rows = subagent_tree(&nodes);
        assert_eq!(rows, vec![("".to_string(), 0)]);
    }

    #[test]
    fn render_shows_three_sections_and_markers() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&AgentEvent::Thinking("pensando".into()));
        detail.apply(&call("t1"));
        detail.apply(&result("t1", "salida", false));
        let text = buffer_text(&render_detail(&detail));
        assert!(text.contains("Razonamiento"));
        assert!(text.contains("Herramientas"));
        assert!(text.contains("Subagentes"));
        assert!(text.contains(COLLAPSED));
        assert!(!text.contains(EXPANDED));

        detail.toggle_selected_tool();
        let text = buffer_text(&render_detail(&detail));
        assert!(text.contains(EXPANDED));
        assert!(text.contains("salida"));
    }

    #[test]
    fn expanded_error_output_uses_error_color() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&call("t1"));
        detail.apply(&result("t1", "boom here", true));
        detail.toggle_selected_tool();
        let buffer = render_detail(&detail);
        let row = (0..HEIGHT)
            .map(|y| (0..WIDTH).map(|x| (x, y)).collect::<Vec<_>>())
            .find(|cells| {
                cells
                    .iter()
                    .map(|&(x, y)| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .contains("boom")
            })
            .expect("error output is rendered");
        let start = row
            .iter()
            .position(|&(x, y)| buffer[(x, y)].symbol() == "b")
            .unwrap();
        let (x, y) = row[start];
        assert_eq!(buffer[(x, y)].fg, theme::STATUS_ERROR);
    }

    #[test]
    fn render_tail_shows_newest_reasoning() {
        let mut detail = AgentDetail::new(&info());
        let long: String = (0..40).map(|i| format!("linea {i:02}\n")).collect();
        detail.apply(&AgentEvent::Thinking(long));
        let text = buffer_text(&render_detail(&detail));
        assert!(text.contains("linea 39"));
        assert!(!text.contains("linea 00"));
    }

    fn render_detail_sized(detail: &AgentDetail, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
        terminal
            .draw(|frame| render(frame, Rect::new(0, 0, WIDTH, height), detail, None))
            .unwrap();
        buffer_text(terminal.backend().buffer())
    }

    #[test]
    fn compact_render_shows_header_title_count_and_newest_tools() {
        let mut detail = AgentDetail::new(&info());
        for n in 0..6 {
            detail.apply(&call(&format!("t{n}")));
        }
        detail.apply(&AgentEvent::Thinking("pensando".into()));
        detail.selected_tool = 5;
        let text = render_detail_sized(&detail, 12);
        assert!(text.contains("claude-1"), "compact header shows the name");
        assert!(text.contains("Herramientas"));
        assert!(text.contains("Razonamiento"));
        assert!(text.contains("tool-t5"), "newest call visible at the tail");
        assert!(!text.contains("tool-t0"), "oldest call scrolled out");
    }

    #[test]
    fn compact_render_keeps_selected_tool_visible() {
        let mut detail = AgentDetail::new(&info());
        for n in 0..6 {
            detail.apply(&call(&format!("t{n}")));
        }
        detail.selected_tool = 0;
        let text = render_detail_sized(&detail, 12);
        assert!(text.contains("tool-t0"), "selected call stays on screen");
        detail.select_next_tool();
        detail.select_next_tool();
        let text = render_detail_sized(&detail, 12);
        assert!(text.contains("tool-t2"), "selected call stays on screen");
    }

    #[test]
    fn very_short_compact_drops_reasoning_and_keeps_tools_visible() {
        let mut detail = AgentDetail::new(&info());
        for n in 0..6 {
            detail.apply(&call(&format!("t{n}")));
        }
        detail.apply(&AgentEvent::Thinking("pensando".into()));
        detail.selected_tool = 5;
        for height in 4..=6 {
            let text = render_detail_sized(&detail, height);
            assert!(
                !text.contains("Razonamiento"),
                "reasoning dropped at {height}"
            );
            assert!(text.contains("Herramientas"), "tools shown at {height}");
            assert!(
                text.contains("tool-t5"),
                "selected tool visible at {height}"
            );
        }
        let text = render_detail_sized(&detail, 7);
        assert!(text.contains("Razonamiento"), "reasoning back at 7 rows");
    }

    #[test]
    fn blank_thinking_is_ignored_and_panel_hidden() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&AgentEvent::Thinking(String::new()));
        detail.apply(&AgentEvent::Thinking("  \n ".into()));
        assert_eq!(detail.reasoning, "");
        assert!(!detail.has_reasoning());
        detail.apply(&AgentEvent::Thinking("algo".into()));
        assert!(detail.has_reasoning());
    }

    #[test]
    fn hidden_reasoning_gives_rows_to_tools_and_drops_empty_label() {
        let mut detail = AgentDetail::new(&info());
        for n in 0..8 {
            detail.apply(&call(&format!("t{n}")));
        }
        let hidden = render_detail_sized(&detail, 20);
        assert!(!hidden.contains("Razonamiento"));
        assert!(!hidden.contains("sin razonamiento"));
        assert!(hidden.contains("tool-t7"), "tools take the reasoning rows");

        detail.apply(&AgentEvent::Thinking("pensando".into()));
        let shown = render_detail_sized(&detail, 20);
        assert!(shown.contains("Razonamiento"));
        assert!(!shown.contains("tool-t7"), "reasoning takes rows back");
    }

    #[test]
    fn hidden_reasoning_scroll_and_resize_do_not_panic() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&call("t1"));
        detail.scroll_reasoning_up(usize::from(PAGE_LINES) * 3);
        detail.scroll_reasoning_down(1000);
        detail.scroll_reasoning_up(usize::MAX);
        for height in 1..=HEIGHT {
            let _ = render_detail_sized(&detail, height);
        }
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, 10)).unwrap();
        terminal
            .draw(|frame| render(frame, Rect::new(0, 0, WIDTH, 0), &detail, None))
            .unwrap();
    }

    #[test]
    fn zero_height_area_renders_without_panic() {
        let mut detail = AgentDetail::new(&info());
        detail.apply(&call("t1"));
        detail.apply(&AgentEvent::Thinking("pensando".into()));
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, 10)).unwrap();
        terminal
            .draw(|frame| render(frame, Rect::new(0, 0, WIDTH, 0), &detail, None))
            .unwrap();
    }

    #[test]
    fn app_enter_opens_detail_and_esc_closes_it() {
        let mut app = App::seeded();
        app.on_key(KeyEvent::from(KeyCode::Tab)); // Chat -> Agents
        app.on_key(KeyEvent::from(KeyCode::Down));
        app.on_key(KeyEvent::from(KeyCode::Enter));
        assert_eq!(app.open_detail.as_deref(), Some("codex-1"));

        let text = buffer_text(&{
            let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
            terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
            terminal.backend().buffer().clone()
        });
        assert!(text.contains("Razonamiento"));
        assert!(text.contains("Esc volver"));

        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(app.open_detail, None);
    }
}
