//! "Agentes" panel: live state of the agents currently running.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::agent::event::AgentEvent;
use crate::context_meter::ContextMeter;
use crate::icons::{self, Icon};
use crate::panels::detail::{SubagentNode, cache_text, subagent_tree};
use crate::theme::{self, Status};
use crate::usage::{self, UsageLookup, UsageSnapshot};

/// Ticks (50 ms each) a finished subagent stays in the panel before it vanishes.
pub const SUBAGENT_LINGER_TICKS: u32 = 60;
/// Width of the click zone of the close button, at the end of an agent's first line.
const CLOSE_ZONE: u16 = 3;

pub const TITLE: &str = " Agentes ";

/// Terminal rows used by one agent: four info lines plus a blank separator.
const ROWS_PER_AGENT: u16 = 6;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub model: String,
    pub status: Status,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// Summed turn cost; `None` until the CLI reports one (never shown as `$0`).
    pub cost_usd: Option<f64>,
    /// Runs without permission checks (shows the YOLO warning badge).
    pub yolo: bool,
    /// Agent kind (`claude-code`, `codex`, ...) that picks the usage bar (feature 080).
    pub agent: String,
    /// Context size of the conversation (feature 092).
    pub context: ContextMeter,
}

impl AgentInfo {
    pub fn new(id: &str, name: &str, model: &str, status: Status) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            model: model.into(),
            status,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: None,
            yolo: false,
            agent: String::new(),
            context: ContextMeter::default(),
        }
    }

    /// Sets the agent kind (see `agent`).
    pub fn with_agent(mut self, agent: &str) -> Self {
        self.agent = agent.into();
        self
    }
}

/// A running (or just finished) subagent drawn under its parent agent.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildRow {
    pub agent_id: String,
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    /// `Running`, `Idle` (done) or `Error`.
    pub status: Status,
    /// Ticks left before removal; `Some` once the subagent finished.
    pub linger: Option<u32>,
}

/// What a click on the panel hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentHit {
    pub index: usize,
    /// The click landed on the close button of the selected row.
    pub on_close: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentsPanel {
    pub agents: Vec<AgentInfo>,
    /// Index of the highlighted agent. Always 0 when the list is empty.
    pub selected: usize,
    /// Live subagent rows, in spawn order.
    pub children: Vec<ChildRow>,
}

impl AgentsPanel {
    pub fn new(agents: Vec<AgentInfo>) -> Self {
        Self {
            agents,
            selected: 0,
            children: Vec::new(),
        }
    }

    /// Three fake agents until the session layer feeds real ones.
    #[cfg(test)]
    pub fn seeded() -> Self {
        Self::new(vec![
            AgentInfo::new("claude-1", "claude-1", "claude-sonnet", Status::Running),
            AgentInfo::new("codex-1", "codex-1", "codex", Status::Idle),
            AgentInfo::new("strata-1", "strata-1", "strata-local", Status::Error),
        ])
    }

    pub fn select_next(&mut self) {
        if !self.agents.is_empty() {
            self.selected = (self.selected + 1).min(self.agents.len() - 1);
        }
    }

    pub fn select_prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn selected_agent(&self) -> Option<&AgentInfo> {
        self.agents.get(self.selected)
    }

    /// Folds one event of `agent_id` into the panel: token counts, and the
    /// subagent rows (`SubagentSpawn` adds one, a matching `ToolResult` or
    /// `SubagentEnd` finishes it). Unknown agents and other events are ignored.
    pub fn apply_event(&mut self, agent_id: &str, event: &AgentEvent) {
        let Some(agent) = self.agents.iter_mut().find(|a| a.id == agent_id) else {
            return;
        };
        agent.context.observe(event, &agent.model);
        match event {
            AgentEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                cost_usd,
                ..
            } => {
                if let Some(agent) = self.agents.iter_mut().find(|a| a.id == agent_id) {
                    agent.input_tokens = agent.input_tokens.saturating_add(*input_tokens);
                    agent.output_tokens = agent.output_tokens.saturating_add(*output_tokens);
                    agent.cache_read_tokens =
                        agent.cache_read_tokens.saturating_add(*cache_read_tokens);
                    agent.cache_creation_tokens = agent
                        .cache_creation_tokens
                        .saturating_add(*cache_creation_tokens);
                    if let Some(cost) = cost_usd {
                        agent.cost_usd = Some(agent.cost_usd.unwrap_or(0.0) + cost);
                    }
                }
            }
            AgentEvent::SubagentSpawn {
                id,
                parent_id,
                name,
            } => {
                if !self
                    .children
                    .iter()
                    .any(|c| c.agent_id == agent_id && c.id == *id)
                {
                    self.children.push(ChildRow {
                        agent_id: agent_id.to_string(),
                        id: id.clone(),
                        name: name.clone(),
                        parent_id: parent_id.clone(),
                        status: Status::Running,
                        linger: None,
                    });
                }
            }
            AgentEvent::ToolResult { id, is_error, .. } => {
                self.finish_child(agent_id, id, *is_error)
            }
            AgentEvent::SubagentEnd { id } => self.finish_child(agent_id, id, false),
            _ => {}
        }
    }

    /// Marks a running subagent done (or failed) and starts its linger countdown.
    fn finish_child(&mut self, agent_id: &str, id: &str, is_error: bool) {
        if let Some(child) = self
            .children
            .iter_mut()
            .find(|c| c.agent_id == agent_id && c.id == id && c.linger.is_none())
        {
            child.status = if is_error {
                Status::Error
            } else {
                Status::Idle
            };
            child.linger = Some(SUBAGENT_LINGER_TICKS);
        }
    }

    /// Advances the linger of finished subagents by one tick and drops the expired.
    /// Returns true when something was removed.
    pub fn tick(&mut self) -> bool {
        for child in &mut self.children {
            if let Some(left) = child.linger.as_mut() {
                *left = left.saturating_sub(1);
            }
        }
        let before = self.children.len();
        self.children.retain(|c| c.linger != Some(0));
        before != self.children.len()
    }

    /// Drops every subagent row of `agent_id` (used after replaying stored events).
    pub fn clear_children(&mut self, agent_id: &str) {
        self.children.retain(|c| c.agent_id != agent_id);
    }

    /// Removes an agent and its subagent rows. Returns false for an unknown id.
    pub fn remove_agent(&mut self, id: &str) -> bool {
        let Some(index) = self.agents.iter().position(|a| a.id == id) else {
            return false;
        };
        self.agents.remove(index);
        self.clear_children(id);
        self.selected = self.selected.min(self.agents.len().saturating_sub(1));
        true
    }

    /// Terminal rows used by the agent at `index`: its block plus one row per subagent.
    fn block_rows(&self, index: usize) -> u16 {
        let count = self.agents.get(index).map_or(0, |a| {
            self.children.iter().filter(|c| c.agent_id == a.id).count()
        });
        ROWS_PER_AGENT.saturating_add(u16::try_from(count).unwrap_or(u16::MAX))
    }

    /// Handles Up/Down and j/k. Returns true when the key was consumed.
    pub fn handle_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.select_prev(),
            KeyCode::Down | KeyCode::Char('j') => self.select_next(),
            _ => return false,
        }
        true
    }

    /// Selects the row under a left click at (`column`, `row`) inside `area`,
    /// the panel's full rect. Returns true when a row was hit.
    #[cfg(test)]
    pub fn handle_click(&mut self, area: Rect, column: u16, row: u16) -> bool {
        match self.hit_test(area, column, row) {
            Some(hit) => {
                self.selected = hit.index;
                true
            }
            None => false,
        }
    }

    /// Row (and close button) drawn at (`column`, `row`) when the panel fills `area`.
    pub fn hit_test(&self, area: Rect, column: u16, row: u16) -> Option<AgentHit> {
        let inner = theme::panel_block(TITLE, false).inner(area);
        if !inside(inner, column, row) {
            return None;
        }
        let mut top = 0u16;
        for index in 0..self.agents.len() {
            let height = self.block_rows(index);
            let offset = row - inner.y;
            if offset < top + height {
                let on_close = index == self.selected
                    && offset == top
                    && column >= inner.right().saturating_sub(CLOSE_ZONE);
                // The blank separator row belongs to no agent.
                return (offset < top + height - 1).then_some(AgentHit { index, on_close });
            }
            top += height;
        }
        None
    }
}

fn inside(inner: Rect, column: u16, row: u16) -> bool {
    column >= inner.x
        && column < inner.x + inner.width
        && row >= inner.y
        && row < inner.y + inner.height
}

/// Index of the agent drawn at (`column`, `row`) when the panel occupies `area`
/// and no agent has subagent rows.
#[cfg(test)]
pub fn agent_at(area: Rect, agent_count: usize, column: u16, row: u16) -> Option<usize> {
    let inner = theme::panel_block(TITLE, false).inner(area);
    if !inside(inner, column, row) {
        return None;
    }
    let index = usize::from((row - inner.y) / ROWS_PER_AGENT);
    (index < agent_count).then_some(index)
}

/// Tree prefix (`├─ `, `└─ `, `│  `) with an ASCII fallback.
fn tree_prefix(prefix: &str) -> String {
    if icons::ascii_mode() {
        prefix
            .replace("├─", "+-")
            .replace("└─", "`-")
            .replace('│', "|")
    } else {
        prefix.to_string()
    }
}

/// Usage bars of the rows: (row in the panel, cells used by the row, row style, usage).
type RowBar = (usize, u16, Style, UsageSnapshot);

/// Draws the agents panel. Each agent's status row ends with its usage bar when
/// `usage` gives one for its agent kind (feature 080).
pub fn render(
    frame: &mut Frame,
    area: Rect,
    panel: &AgentsPanel,
    focused: bool,
    usage: UsageLookup,
) {
    let mut lines: Vec<Line> = Vec::new();
    let mut bars: Vec<RowBar> = Vec::new();
    for (index, agent) in panel.agents.iter().enumerate() {
        let selected = index == panel.selected;
        let (bar, name_style, row_style) = if selected {
            (
                Span::styled(theme::selected_bar(), theme::selected_bar_style()),
                theme::selected_row_style(),
                Style::new().bg(theme::SURFACE_HIGH),
            )
        } else {
            (Span::raw(" "), Style::new().fg(theme::TEXT), Style::new())
        };
        let kind = icons::agent_icon(&agent.model);
        let name_style = if agent.status == Status::Stopped {
            theme::dim().add_modifier(Modifier::BOLD)
        } else {
            name_style
        };
        let mut head = vec![
            bar,
            Span::styled(
                format!("{} ", icons::g(kind)),
                Style::new().fg(theme::ACCENT),
            ),
            Span::styled(agent.name.as_str(), name_style.add_modifier(Modifier::BOLD)),
        ];
        let inner_width = usize::from(area.width.saturating_sub(4));
        let used = Line::from(head.clone()).width();
        if selected && inner_width > used + 1 {
            head.push(Span::raw(" ".repeat(inner_width - used - 1)));
            head.push(Span::styled(
                icons::g(Icon::Close),
                Style::new().fg(theme::STATUS_ERROR),
            ));
        }
        lines.push(Line::from(head).style(row_style));
        let mut status_line = vec![Span::raw(" "), theme::status_badge(agent.status)];
        if agent.yolo {
            // Right after the status so narrow panels never truncate it.
            status_line.push(Span::raw(" "));
            status_line.push(theme::yolo_badge());
        }
        status_line.push(Span::styled(
            format!(" {} ", icons::g(Icon::Dot)),
            theme::dim(),
        ));
        status_line.push(Span::styled(agent.model.as_str(), theme::dim()));
        let status = Line::from(status_line).style(row_style);
        if let Some(snap) = usage(&agent.agent) {
            bars.push((lines.len(), status.width() as u16, row_style, snap));
        }
        lines.push(status);
        lines.push(
            Line::from(Span::styled(
                format!(" in {} out {}", agent.input_tokens, agent.output_tokens),
                theme::dim(),
            ))
            .style(row_style),
        );
        // Cost and cache share the fourth row (kept for a stable height). Each part
        // appears only when known or present: no `$0` for an unknown cost.
        let parts: Vec<String> = agent
            .cost_usd
            .map(|cost| format!("${cost:.4}"))
            .into_iter()
            .chain(cache_text(
                agent.cache_read_tokens,
                agent.cache_creation_tokens,
            ))
            .collect();
        let detail = if parts.is_empty() {
            String::new()
        } else {
            format!(" {}", parts.join("  "))
        };
        lines.push(Line::from(Span::styled(detail, theme::dim())).style(row_style));
        let mut context = format!(" {}", agent.context.text(&agent.model));
        // Narrow panel: a short label keeps the percentage on screen.
        if context.chars().count() > usize::from(area.width.saturating_sub(2)) {
            context = context.replacen("contexto", "ctx", 1);
        }
        lines.push(Line::from(Span::styled(context, theme::dim())).style(row_style));
        let nodes: Vec<SubagentNode> = panel
            .children
            .iter()
            .filter(|c| c.agent_id == agent.id)
            .map(|c| SubagentNode {
                id: c.id.clone(),
                name: c.name.clone(),
                parent_id: c.parent_id.clone(),
                status: c.status,
            })
            .collect();
        for (prefix, node_index) in subagent_tree(&nodes) {
            let node = &nodes[node_index];
            let (glyph, color) = match node.status {
                Status::Running => (Icon::Running, theme::STATUS_RUNNING),
                Status::Error => (Icon::Error, theme::STATUS_ERROR),
                _ => (Icon::Ok, theme::TEXT_SECONDARY),
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {}", tree_prefix(&prefix)), theme::dim()),
                Span::styled(format!("{} ", icons::g(glyph)), Style::new().fg(color)),
                Span::styled(node.name.clone(), Style::new().fg(theme::TEXT)),
            ]));
        }
        lines.push(Line::default());
    }
    if panel.agents.is_empty() {
        lines.push(Line::styled("Sin agentes corriendo", theme::dim()));
    }
    let title = theme::panel_title_fit(
        Icon::Agents,
        &["Agentes corriendo", "Agentes"],
        Some(panel.agents.len()),
        focused,
        area.width,
    );
    let block = theme::panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new(lines).block(block), area);
    for (row, used, style, snap) in &bars {
        if let Ok(row) = u16::try_from(*row)
            && row < inner.height
        {
            let line = Rect::new(inner.x, inner.y + row, inner.width, 1);
            usage::render_after(frame, line, *used, snap, *style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn panel_of(count: usize) -> AgentsPanel {
        AgentsPanel::new(
            (0..count)
                .map(|i| AgentInfo::new(&format!("a{i}"), &format!("agent-{i}"), "m", Status::Idle))
                .collect(),
        )
    }

    fn usage(input: u64, output: u64) -> AgentEvent {
        AgentEvent::Usage {
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: None,
            off_context: false,
        }
    }

    #[test]
    fn selection_moves_and_clamps() {
        let mut panel = panel_of(3);
        assert_eq!(panel.selected, 0);
        panel.select_prev();
        assert_eq!(panel.selected, 0, "clamped at top");
        panel.select_next();
        panel.select_next();
        assert_eq!(panel.selected, 2);
        panel.select_next();
        assert_eq!(panel.selected, 2, "clamped at bottom");
        assert_eq!(panel.selected_agent().unwrap().name, "agent-2");
    }

    #[test]
    fn selection_on_empty_list_stays_at_zero() {
        let mut panel = AgentsPanel::default();
        panel.select_next();
        panel.select_prev();
        assert_eq!(panel.selected, 0);
        assert!(panel.selected_agent().is_none());
    }

    #[test]
    fn arrows_and_jk_move_selection() {
        let mut panel = panel_of(3);
        assert!(panel.handle_key(KeyCode::Down));
        assert!(panel.handle_key(KeyCode::Char('j')));
        assert_eq!(panel.selected, 2);
        assert!(panel.handle_key(KeyCode::Up));
        assert!(panel.handle_key(KeyCode::Char('k')));
        assert_eq!(panel.selected, 0);
        assert!(
            !panel.handle_key(KeyCode::Char('x')),
            "other keys not consumed"
        );
    }

    #[test]
    fn apply_event_accumulates_usage() {
        let mut panel = panel_of(2);
        panel.apply_event("a1", &usage(10, 5));
        panel.apply_event("a1", &usage(3, 2));
        panel.apply_event("a0", &usage(100, 100));
        assert_eq!(panel.agents[1].input_tokens, 13);
        assert_eq!(panel.agents[1].output_tokens, 7);
        assert_eq!(panel.agents[0].input_tokens, 100);
    }

    #[test]
    fn cost_stays_unknown_until_reported_then_sums() {
        let mut panel = panel_of(1);
        panel.apply_event("a0", &usage(10, 5));
        assert_eq!(panel.agents[0].cost_usd, None, "no cost event, no cost");
        let priced = |cost: f64| AgentEvent::Usage {
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cost_usd: Some(cost),
            off_context: false,
        };
        panel.apply_event("a0", &priced(0.25));
        panel.apply_event("a0", &priced(0.5));
        assert_eq!(panel.agents[0].cost_usd, Some(0.75));
    }

    #[test]
    fn cache_tokens_accumulate_apart_from_input() {
        let mut panel = panel_of(1);
        panel.apply_event(
            "a0",
            &AgentEvent::Usage {
                input_tokens: 2,
                output_tokens: 13,
                cache_read_tokens: 1907,
                cache_creation_tokens: 3426,
                cost_usd: None,
                off_context: false,
            },
        );
        assert_eq!(panel.agents[0].input_tokens, 2);
        assert_eq!(panel.agents[0].cache_read_tokens, 1907);
        assert_eq!(panel.agents[0].cache_creation_tokens, 3426);
        let text = render_text(&panel, false);
        assert!(text.contains("in 2 out 13"), "{text}");
        assert!(text.contains("cache r 1907 w 3426"), "{text}");
        assert!(!text.contains('$'), "unknown cost is not shown: {text}");
    }

    #[test]
    fn apply_event_ignores_non_usage_and_unknown_agents() {
        let mut panel = panel_of(1);
        panel.apply_event("a0", &AgentEvent::Text("hola".into()));
        panel.apply_event("ghost", &usage(9, 9));
        assert_eq!(panel.agents[0].input_tokens, 0);
        assert_eq!(panel.agents[0].output_tokens, 0);
    }

    #[test]
    fn agent_at_maps_rows_to_agents() {
        let area = Rect::new(0, 0, 25, 20);
        // Inner area starts at (1, 1); each agent spans ROWS_PER_AGENT rows.
        assert_eq!(agent_at(area, 3, 2, 1), Some(0));
        assert_eq!(agent_at(area, 3, 2, 6), Some(0));
        assert_eq!(agent_at(area, 3, 2, 7), Some(1));
        assert_eq!(agent_at(area, 3, 2, 13), Some(2));
        assert_eq!(agent_at(area, 2, 2, 13), None, "row past last agent");
        assert_eq!(agent_at(area, 3, 0, 1), None, "border column");
        assert_eq!(agent_at(area, 3, 2, 0), None, "top border");
        assert_eq!(agent_at(area, 3, 30, 1), None, "outside panel");
    }

    #[test]
    fn click_selects_row_under_cursor() {
        let area = Rect::new(75, 0, 25, 20);
        let mut panel = panel_of(3);
        assert!(panel.handle_click(area, 80, 7));
        assert_eq!(panel.selected, 1);
        assert!(!panel.handle_click(area, 10, 7), "click outside panel");
        assert_eq!(panel.selected, 1);
    }

    fn render_text(panel: &AgentsPanel, focused: bool) -> String {
        render_with_usage(panel, focused, &usage::no_usage)
    }

    fn render_with_usage(panel: &AgentsPanel, focused: bool, lookup: UsageLookup) -> String {
        let mut terminal = Terminal::new(TestBackend::new(25, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), panel, focused, lookup))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn render_shows_names_status_and_tokens() {
        let mut panel = AgentsPanel::seeded();
        panel.agents[0].input_tokens = 1200;
        panel.agents[0].output_tokens = 340;
        panel.agents[0].cost_usd = Some(0.0123);
        let text = render_text(&panel, false);
        assert!(text.contains("claude-1"));
        assert!(text.contains("RUNNING"));
        assert!(text.contains("codex-1"));
        assert!(text.contains("IDLE"));
        assert!(text.contains("strata-1"));
        assert!(text.contains("ERROR"));
        assert!(text.contains("in 1200 out 340"));
        assert!(text.contains("$0.0123"));
    }

    #[test]
    fn render_draws_usage_bar_only_for_agents_with_a_source() {
        let claude = AgentInfo::new("a", "uno", "m", Status::Idle).with_agent("claude-code");
        let strata = AgentInfo::new("b", "dos", "m", Status::Idle).with_agent("strata");
        let panel = AgentsPanel::new(vec![claude, strata]);
        let snap = usage::UsageSnapshot {
            windows: vec![usage::UsageWindow {
                label: "5h".into(),
                percent: 40.0,
                resets_in: None,
                cap_percent: None,
            }],
            ..Default::default()
        };
        // Like `App::usage_for`: only the Claude agent has a source here.
        let lookup = |kind: &str| (kind == "claude-code").then(|| snap.clone());
        let text = render_with_usage(&panel, false, &lookup);
        assert_eq!(text.matches("40%").count(), 1, "{text}");
        assert_eq!(render_text(&panel, false).matches("40%").count(), 0);
    }

    #[test]
    fn render_shows_no_fake_cost_when_unknown() {
        let panel = AgentsPanel::new(vec![AgentInfo::new("a", "uno", "m", Status::Idle)]);
        let text = render_text(&panel, false);
        assert!(!text.contains('$'), "{text}");
        assert!(!text.contains("$0"), "{text}");
    }

    #[test]
    fn render_shows_yolo_badge_only_for_yolo_agents() {
        let mut yolo = AgentInfo::new("a", "uno", "claude", Status::Idle);
        yolo.yolo = true;
        let safe = AgentInfo::new("b", "dos", "codex", Status::Idle);
        let text = render_text(&AgentsPanel::new(vec![yolo, safe]), true);
        assert_eq!(text.matches("YOLO").count(), 1);
        assert!(text.contains("⚠ YOLO"));
    }

    #[test]
    fn each_agent_block_shows_its_context() {
        let mut panel = panel_of(2);
        panel.apply_event("a0", &usage(42_000, 5));
        panel.apply_event(
            "a0",
            &AgentEvent::Context {
                tokens: None,
                window: Some(200_000),
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(34, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &panel, false, &usage::no_usage))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("contexto 42k / 200k (21%)"), "{text}");
        assert!(text.contains("contexto desconocido"), "{text}");
        let mut narrow = Terminal::new(TestBackend::new(25, 20)).unwrap();
        narrow
            .draw(|frame| render(frame, frame.area(), &panel, false, &usage::no_usage))
            .unwrap();
        let buffer = narrow.backend().buffer().clone();
        let text: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("ctx 42k / 200k (21%)"), "{text}");
    }

    #[test]
    fn render_marks_selected_row_with_bar() {
        let mut panel = AgentsPanel::seeded();
        panel.select_next();
        let mut terminal = Terminal::new(TestBackend::new(25, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &panel, true, &usage::no_usage))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        // Row 7 is the second agent's first line (border row 0, agent 0 at 1..=6).
        assert_eq!(buffer[(2, 7)].symbol(), theme::SELECTED_BAR);
        assert_eq!(buffer[(2, 1)].symbol(), " ");
    }

    #[test]
    fn render_shows_icon_title_count_and_selected_background() {
        let panel = AgentsPanel::seeded();
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &panel, true, &usage::no_usage))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text: String = buffer.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("⚑ Agentes corriendo (3)"));
        assert!(text.contains("● RUNNING"));
        assert!(text.contains("◐ IDLE"));
        assert!(text.contains("✖ ERROR"));
        assert!(text.contains("✦ claude-1"), "agent icon from the model");
        // Selected row (first) has the raised background; the second does not.
        assert_eq!(buffer[(10, 1)].bg, theme::SURFACE_HIGH);
        assert_ne!(buffer[(10, 6)].bg, theme::SURFACE_HIGH);
    }

    #[test]
    fn empty_panel_shows_dim_message() {
        let text = render_text(&AgentsPanel::default(), false);
        assert!(text.contains("Sin agentes corriendo"));
    }
}
