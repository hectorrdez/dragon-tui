//! "Agentes" panel: live state of the agents currently running.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::agent::event::AgentEvent;
use crate::icons::{self, Icon};
use crate::theme::{self, Status};

pub const TITLE: &str = " Agentes ";

/// Terminal rows used by one agent: four info lines plus a blank separator.
const ROWS_PER_AGENT: u16 = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub model: String,
    pub status: Status,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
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
            cost_usd: 0.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentsPanel {
    pub agents: Vec<AgentInfo>,
    /// Index of the highlighted agent. Always 0 when the list is empty.
    pub selected: usize,
}

impl AgentsPanel {
    pub fn new(agents: Vec<AgentInfo>) -> Self {
        Self {
            agents,
            selected: 0,
        }
    }

    /// Three fake agents until the session layer feeds real ones.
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

    /// Adds the token counts of a `Usage` event to the agent with `agent_id`.
    /// Other events, and unknown agents, are ignored.
    pub fn apply_event(&mut self, agent_id: &str, event: &AgentEvent) {
        let AgentEvent::Usage {
            input_tokens,
            output_tokens,
        } = event
        else {
            return;
        };
        if let Some(agent) = self.agents.iter_mut().find(|a| a.id == agent_id) {
            agent.input_tokens = agent.input_tokens.saturating_add(*input_tokens);
            agent.output_tokens = agent.output_tokens.saturating_add(*output_tokens);
        }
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
    pub fn handle_click(&mut self, area: Rect, column: u16, row: u16) -> bool {
        match agent_at(area, self.agents.len(), column, row) {
            Some(index) => {
                self.selected = index;
                true
            }
            None => false,
        }
    }
}

/// Index of the agent drawn at (`column`, `row`) when the panel occupies `area`.
pub fn agent_at(area: Rect, agent_count: usize, column: u16, row: u16) -> Option<usize> {
    let inner = theme::panel_block(TITLE, false).inner(area);
    let inside = column >= inner.x
        && column < inner.x + inner.width
        && row >= inner.y
        && row < inner.y + inner.height;
    if !inside {
        return None;
    }
    let index = usize::from((row - inner.y) / ROWS_PER_AGENT);
    (index < agent_count).then_some(index)
}

pub fn render(frame: &mut Frame, area: Rect, panel: &AgentsPanel, focused: bool) {
    let mut lines: Vec<Line> = Vec::new();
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
        lines.push(
            Line::from(vec![
                bar,
                Span::styled(
                    format!("{} ", icons::g(kind)),
                    Style::new().fg(theme::ACCENT),
                ),
                Span::styled(agent.name.as_str(), name_style.add_modifier(Modifier::BOLD)),
            ])
            .style(row_style),
        );
        lines.push(
            Line::from(vec![
                Span::raw(" "),
                theme::status_badge(agent.status),
                Span::styled(format!(" {} ", icons::g(Icon::Dot)), theme::dim()),
                Span::styled(agent.model.as_str(), theme::dim()),
            ])
            .style(row_style),
        );
        lines.push(
            Line::from(Span::styled(
                format!(" in {} out {}", agent.input_tokens, agent.output_tokens),
                theme::dim(),
            ))
            .style(row_style),
        );
        lines.push(
            Line::from(Span::styled(
                format!(" ${:.4}", agent.cost_usd),
                theme::dim(),
            ))
            .style(row_style),
        );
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
    frame.render_widget(
        Paragraph::new(lines).block(theme::panel_block(title, focused)),
        area,
    );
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
        assert_eq!(agent_at(area, 3, 2, 5), Some(0));
        assert_eq!(agent_at(area, 3, 2, 6), Some(1));
        assert_eq!(agent_at(area, 3, 2, 11), Some(2));
        assert_eq!(agent_at(area, 2, 2, 11), None, "row past last agent");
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
        let mut terminal = Terminal::new(TestBackend::new(25, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), panel, focused))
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
        panel.agents[0].cost_usd = 0.0123;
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
    fn render_marks_selected_row_with_bar() {
        let mut panel = AgentsPanel::seeded();
        panel.select_next();
        let mut terminal = Terminal::new(TestBackend::new(25, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &panel, true))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        // Row 6 is the second agent's first line (border row 0, agent 0 at 1..=5).
        assert_eq!(buffer[(2, 6)].symbol(), theme::SELECTED_BAR);
        assert_eq!(buffer[(2, 1)].symbol(), " ");
    }

    #[test]
    fn render_shows_icon_title_count_and_selected_background() {
        let panel = AgentsPanel::seeded();
        let mut terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &panel, true))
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
