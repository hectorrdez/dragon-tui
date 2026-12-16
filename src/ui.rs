use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, Focus};

// Dragon palette. Every color used by the UI lives here.
const CANVAS_BG: Color = Color::Rgb(0x0d, 0x0b, 0x0b);
const PANEL_BG: Color = Color::Rgb(0x14, 0x11, 0x11);
const BORDER_FOCUSED: Color = Color::Rgb(0xff, 0x5a, 0x1f);
const BORDER_UNFOCUSED: Color = Color::Rgb(0x2a, 0x24, 0x23);
const TEXT: Color = Color::Rgb(0xeb, 0xe6, 0xe4);
const TEXT_SECONDARY: Color = Color::Rgb(0x6e, 0x67, 0x65);
const STATUS_RUNNING: Color = Color::Rgb(0x10, 0xb9, 0x81);
const STATUS_IDLE: Color = Color::Rgb(0xf5, 0x9e, 0x0b);
const STATUS_ERROR: Color = Color::Rgb(0xef, 0x44, 0x44);

const TITLE_CONVERSATIONS: &str = " Conversaciones ";
const TITLE_CHAT: &str = " Chat ";
const TITLE_AGENTS: &str = " Agentes ";

// Fake data until the session and agent layers exist.
const FAKE_CONVERSATIONS: [&str; 3] = [
    "Refactor del parser",
    "Revisar tests de sesion",
    "Plan de adaptadores",
];

const FAKE_CHAT: [&str; 4] = [
    "> revisa el adaptador de Codex",
    "Leyendo src/agent/mod.rs...",
    "El evento ToolCall llega sin id, lo arreglo.",
    "Listo: 2 tests nuevos en verde.",
];

#[derive(Clone, Copy)]
enum Status {
    Running,
    Idle,
    Error,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Running => "RUNNING",
            Status::Idle => "IDLE",
            Status::Error => "ERROR",
        }
    }

    fn color(self) -> Color {
        match self {
            Status::Running => STATUS_RUNNING,
            Status::Idle => STATUS_IDLE,
            Status::Error => STATUS_ERROR,
        }
    }
}

const FAKE_AGENTS: [(&str, Status); 3] = [
    ("claude-1", Status::Running),
    ("codex-1", Status::Idle),
    ("strata-1", Status::Error),
];

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Block::new().style(Style::new().bg(CANVAS_BG)), area);

    let [left, center, right] = Layout::horizontal([
        Constraint::Percentage(25),
        Constraint::Percentage(50),
        Constraint::Percentage(25),
    ])
    .areas(area);

    render_conversations(frame, left, app.focus == Focus::Conversations);
    render_chat(frame, center, app.focus == Focus::Chat);
    render_agents(frame, right, app.focus == Focus::Agents);
}

fn panel_block(title: &'static str, focused: bool) -> Block<'static> {
    let border = if focused {
        BORDER_FOCUSED
    } else {
        BORDER_UNFOCUSED
    };
    Block::bordered()
        .title(title)
        .title_style(Style::new().fg(TEXT))
        .border_style(Style::new().fg(border))
        .style(Style::new().bg(PANEL_BG).fg(TEXT))
}

fn render_conversations(frame: &mut Frame, area: Rect, focused: bool) {
    let lines: Vec<Line> = FAKE_CONVERSATIONS
        .iter()
        .map(|title| Line::styled(*title, Style::new().fg(TEXT)))
        .collect();
    frame.render_widget(
        Paragraph::new(lines).block(panel_block(TITLE_CONVERSATIONS, focused)),
        area,
    );
}

fn render_chat(frame: &mut Frame, area: Rect, focused: bool) {
    let lines: Vec<Line> = FAKE_CHAT
        .iter()
        .map(|text| Line::styled(*text, Style::new().fg(TEXT)))
        .collect();
    frame.render_widget(
        Paragraph::new(lines).block(panel_block(TITLE_CHAT, focused)),
        area,
    );
}

fn render_agents(frame: &mut Frame, area: Rect, focused: bool) {
    let mut lines: Vec<Line> = FAKE_AGENTS
        .iter()
        .map(|(name, status)| {
            Line::from(vec![
                Span::styled(*name, Style::new().fg(TEXT)),
                Span::raw(" "),
                Span::styled(status.label(), Style::new().fg(status.color())),
            ])
        })
        .collect();
    lines.push(Line::default());
    lines.push(Line::styled(
        "Tab: cambiar foco",
        Style::new().fg(TEXT_SECONDARY),
    ));
    frame.render_widget(
        Paragraph::new(lines).block(panel_block(TITLE_AGENTS, focused)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 20;

    fn render(app: &App) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    // Top-left corner of each panel: 0, 25% and 75% of the width.
    const LEFT_CORNER: (u16, u16) = (0, 0);
    const CENTER_CORNER: (u16, u16) = (WIDTH / 4, 0);
    const RIGHT_CORNER: (u16, u16) = (WIDTH * 3 / 4, 0);

    fn border_fg(buffer: &Buffer, (x, y): (u16, u16)) -> Color {
        buffer[(x, y)].fg
    }

    #[test]
    fn renders_three_panel_titles() {
        let text = buffer_text(&render(&App::new()));
        assert!(text.contains("Conversaciones"));
        assert!(text.contains("Chat"));
        assert!(text.contains("Agentes"));
    }

    #[test]
    fn focused_panel_has_accent_border_by_default() {
        let buffer = render(&App::new());
        assert_eq!(border_fg(&buffer, CENTER_CORNER), BORDER_FOCUSED);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), BORDER_UNFOCUSED);
        assert_eq!(border_fg(&buffer, RIGHT_CORNER), BORDER_UNFOCUSED);
    }

    #[test]
    fn tab_moves_accent_border_to_next_panel() {
        let mut app = App::new();
        app.on_key(KeyCode::Tab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, RIGHT_CORNER), BORDER_FOCUSED);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), BORDER_UNFOCUSED);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), BORDER_UNFOCUSED);
    }

    #[test]
    fn backtab_moves_accent_border_to_previous_panel() {
        let mut app = App::new();
        app.on_key(KeyCode::BackTab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), BORDER_FOCUSED);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), BORDER_UNFOCUSED);
    }
}
