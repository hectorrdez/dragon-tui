use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};

use crate::app::{App, Focus, Role};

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

/// The input box grows with its content up to this many text lines.
const INPUT_MAX_LINES: usize = 5;

// Fake data until the session and agent layers exist.
const FAKE_CONVERSATIONS: [&str; 3] = [
    "Refactor del parser",
    "Revisar tests de sesion",
    "Plan de adaptadores",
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
    render_chat(frame, center, app, app.focus == Focus::Chat);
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

fn render_chat(frame: &mut Frame, area: Rect, app: &App, focused: bool) {
    let block = panel_block(TITLE_CHAT, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // The input box has borders, so its text is 2 columns narrower.
    let input_rows = wrapped_rows(&app.input, inner.width.saturating_sub(2) as usize);
    let input_lines = input_rows.clamp(1, INPUT_MAX_LINES) as u16;
    let [messages_area, input_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(input_lines + 2)]).areas(inner);

    render_messages(frame, messages_area, app);
    render_input(frame, input_area, app, focused, input_rows);
}

/// Label and color that distinguish who wrote a message.
fn role_style(role: Role) -> (&'static str, Color) {
    match role {
        Role::User => ("tu> ", BORDER_FOCUSED),
        Role::Agent => ("agente> ", STATUS_RUNNING),
    }
}

fn render_messages(frame: &mut Frame, area: Rect, app: &App) {
    let width = area.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    let mut rows = 0usize;

    for (index, message) in app.messages.iter().enumerate() {
        if index > 0 {
            lines.push(Line::default());
            rows += 1;
        }
        let (label, color) = role_style(message.role);
        let indent = " ".repeat(label.chars().count());
        for (segment_index, segment) in message.text.split('\n').enumerate() {
            let lead: String = if segment_index == 0 {
                label.to_string()
            } else {
                indent.clone()
            };
            rows += wrapped_rows(&format!("{lead}{segment}"), width);
            lines.push(Line::from(vec![
                Span::styled(lead, Style::new().fg(color)),
                Span::styled(segment, Style::new().fg(TEXT)),
            ]));
        }
    }

    // Offset from the bottom, clamped so the oldest message can still be reached
    // but scrolling past it does nothing.
    let visible = area.height as usize;
    let max_scroll = rows.saturating_sub(visible);
    let from_bottom = (app.scroll as usize).min(max_scroll);
    let top = u16::try_from(max_scroll - from_bottom).unwrap_or(u16::MAX);

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((top, 0)),
        area,
    );
}

fn render_input(frame: &mut Frame, area: Rect, app: &App, focused: bool, rows: usize) {
    let border = if focused {
        BORDER_FOCUSED
    } else {
        BORDER_UNFOCUSED
    };
    let block = Block::bordered()
        .border_style(Style::new().fg(border))
        .style(Style::new().bg(PANEL_BG).fg(TEXT));

    let lines: Vec<Line> = app
        .input
        .split('\n')
        .map(|segment| Line::styled(segment, Style::new().fg(TEXT)))
        .collect();

    // When the text is taller than the box, keep the last rows (where typing happens) visible.
    let visible = area.height.saturating_sub(2) as usize;
    let top = u16::try_from(rows.saturating_sub(visible)).unwrap_or(u16::MAX);

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((top, 0))
            .block(block),
        area,
    );
}

/// Estimated number of rows `text` occupies when word-wrapped to `width` columns.
/// Mirrors ratatui's greedy word wrap, counting chars rather than display width.
fn wrapped_rows(text: &str, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    let mut rows = 0;
    for segment in text.split('\n') {
        let mut segment_rows = 1;
        let mut col = 0usize;
        for word in segment.split_whitespace() {
            let len = word.chars().count();
            let needed = if col == 0 { len } else { col + 1 + len };
            if needed <= width {
                col = needed;
                continue;
            }
            if col != 0 {
                segment_rows += 1;
            }
            if len <= width {
                col = len;
            } else {
                // Word longer than a row: it is hard-broken across several rows.
                let extra = (len - 1) / width;
                segment_rows += extra;
                col = len - extra * width;
            }
        }
        rows += segment_rows;
    }
    rows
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
    use crate::app::ChatMessage;
    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 20;

    const LONG_TEXT: &str = "alfa bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango";

    fn render(app: &App) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    /// Text of the center (Chat) panel, one string per screen row.
    fn chat_rows(buffer: &Buffer) -> Vec<String> {
        (0..HEIGHT)
            .map(|y| {
                (WIDTH / 4..WIDTH * 3 / 4)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::from(code));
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
    fn renders_seeded_messages() {
        let text = buffer_text(&render(&App::new()));
        assert!(text.contains("revisa el adaptador de Codex"));
        assert!(text.contains("Listo: 2 tests nuevos en verde."));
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
        press(&mut app, KeyCode::Tab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, RIGHT_CORNER), BORDER_FOCUSED);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), BORDER_UNFOCUSED);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), BORDER_UNFOCUSED);
    }

    #[test]
    fn backtab_moves_accent_border_to_previous_panel() {
        let mut app = App::new();
        press(&mut app, KeyCode::BackTab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), BORDER_FOCUSED);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), BORDER_UNFOCUSED);
    }

    #[test]
    fn typed_input_renders_in_input_box() {
        let mut app = App::new();
        app.input = "uno\ndos".into();
        let text = buffer_text(&render(&app));
        assert!(text.contains("uno"));
        assert!(text.contains("dos"));
    }

    #[test]
    fn long_message_wraps_onto_multiple_rows() {
        let mut app = App::new();
        app.messages = vec![ChatMessage {
            role: Role::Agent,
            text: LONG_TEXT.into(),
        }];
        let rows = chat_rows(&render(&app));
        let first = rows.iter().position(|row| row.contains("alfa")).unwrap();
        let last = rows.iter().position(|row| row.contains("tango")).unwrap();
        assert!(
            last > first,
            "expected wrapping across rows, got {first} and {last}"
        );
    }

    #[test]
    fn wrapped_rows_counts_word_wrap() {
        assert_eq!(wrapped_rows("alfa bravo", 10), 1);
        assert_eq!(wrapped_rows("alfa bravo", 5), 2);
        assert_eq!(wrapped_rows("abcdefghij", 4), 3);
        assert_eq!(wrapped_rows("", 10), 1);
        assert_eq!(wrapped_rows("a\nb", 10), 2);
    }

    #[test]
    fn scroll_changes_visible_messages() {
        let mut app = App::new();
        app.messages = (0..30)
            .map(|i| ChatMessage {
                role: Role::User,
                text: format!("msg {i:02}"),
            })
            .collect();

        let at_bottom = buffer_text(&render(&app));
        assert!(at_bottom.contains("msg 29"));

        press(&mut app, KeyCode::PageUp);
        let scrolled = buffer_text(&render(&app));
        assert!(!scrolled.contains("msg 29"));
        assert!(scrolled.contains("msg 26"));

        press(&mut app, KeyCode::PageDown);
        let back = buffer_text(&render(&app));
        assert!(back.contains("msg 29"));
    }
}
