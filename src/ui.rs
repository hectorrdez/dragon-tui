use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};

use crate::app::{App, Focus, Role};
use crate::enrage::{self, MODE_NAME};
use crate::interact;
use crate::panels::{agents, detail};
use crate::settings;
use crate::theme;

const TITLE_CONVERSATIONS: &str = " Conversaciones ";
const TITLE_CHAT: &str = " Chat ";

/// Key hints shown on the bottom bar.
const KEY_HINTS: &str = " Tab foco   Enter enviar   q salir";
/// Key hints shown while the agent detail view is open.
const DETAIL_KEY_HINTS: &str = " Esc volver  Enter expandir";

/// The input box grows with its content up to this many text lines.
const INPUT_MAX_LINES: usize = 5;

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    frame.render_widget(Block::new().style(Style::new().bg(theme::CANVAS_BG)), area);

    let ([left, center, right], status_bar) = layout(area);
    // Settings and the agent detail view take the whole main area (all three columns).
    let main = Rect::new(left.x, left.y, right.right() - left.x, left.height);

    let hints: String = if let Some(settings) = &app.settings {
        settings::render(frame, main, settings);
        settings::KEY_HINTS.to_string()
    } else if let Some(agent) = app.open_detail_view() {
        detail::render(frame, main, agent);
        DETAIL_KEY_HINTS.to_string()
    } else if let Some(enrage) = app.enrage.as_ref().filter(|_| app.enrage_active) {
        let selected = enrage.selected_instance_id();
        let (view, session) = interact::split_main(main, selected.is_some());
        enrage::render(frame, view, enrage);
        if let (Some(id), Some(area)) = (&selected, session) {
            interact::render_session(frame, area, &app.interact, id);
        }
        if let Some(prompt) = &app.interact.prompt {
            interact::render_prompt(frame, area, prompt);
        }
        if selected.is_some() || app.interact.captures_input() {
            interact::key_hints(&app.interact, selected.is_some())
        } else {
            enrage::key_hints()
        }
    } else {
        render_conversations(frame, left, app, app.focus == Focus::Conversations);
        render_chat(frame, center, app, app.focus == Focus::Chat);
        agents::render(frame, right, &app.agents, app.focus == Focus::Agents);
        if app.enrage.is_some() {
            format!("{KEY_HINTS}   E {MODE_NAME}")
        } else {
            KEY_HINTS.to_string()
        }
    };
    // A notice (e.g. "no harness en este directorio") is shown ahead of the hints until the next key.
    let status_text = match &app.notice {
        Some(notice) => format!("{notice}  |  {hints}"),
        None => hints,
    };
    render_status_bar(frame, status_bar, &status_text);

    if let Some(dialog) = &app.dialog {
        crate::dialog::render(frame, area, dialog);
    }
    if let Some(transition) = &app.transition {
        crate::transition::render_overlay(frame, area, transition);
    }
}

/// Splits the screen into the three panel columns and the bottom status bar.
pub fn layout(screen: Rect) -> ([Rect; 3], Rect) {
    let [main, status_bar] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(screen);

    // Column widths from DESIGN.md: conversations ~22%, chat ~53%, agents ~25%.
    let columns = Layout::horizontal([
        Constraint::Percentage(22),
        Constraint::Percentage(53),
        Constraint::Percentage(25),
    ])
    .areas(main);
    (columns, status_bar)
}

fn render_status_bar(frame: &mut Frame, area: Rect, hints: &str) {
    frame.render_widget(Paragraph::new(hints).style(theme::status_bar_style()), area);
}

fn render_conversations(frame: &mut Frame, area: Rect, app: &App, focused: bool) {
    let lines: Vec<Line> = app
        .conversations
        .iter()
        .enumerate()
        .map(|(index, meta)| {
            let active = app.active.as_deref() == Some(meta.id.as_str());
            let marker = if active {
                "* "
            } else if focused && index == app.conv_selected {
                "> "
            } else {
                "  "
            };
            Line::styled(
                format!("{marker}{}", meta.title),
                Style::new().fg(theme::TEXT),
            )
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines).block(theme::panel_block(TITLE_CONVERSATIONS, focused)),
        area,
    );
}

fn render_chat(frame: &mut Frame, area: Rect, app: &App, focused: bool) {
    let block = theme::panel_block(TITLE_CHAT, focused);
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
        Role::User => ("tu> ", theme::ACCENT),
        Role::Agent => ("agente> ", theme::STATUS_RUNNING),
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
                Span::styled(segment, Style::new().fg(theme::TEXT)),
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
    let block = Block::bordered()
        .border_style(Style::new().fg(theme::border_color(focused)))
        .style(Style::new().bg(theme::PANEL_BG).fg(theme::TEXT));

    let lines: Vec<Line> = app
        .input
        .split('\n')
        .map(|segment| Line::styled(segment, Style::new().fg(theme::TEXT)))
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
pub fn wrapped_rows(text: &str, width: usize) -> usize {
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
                (CENTER_START..RIGHT_START)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::from(code));
    }

    // Column starts from DESIGN.md: 22% and 75% (22 + 53) of the width.
    const CENTER_START: u16 = WIDTH * 22 / 100;
    const RIGHT_START: u16 = WIDTH * 75 / 100;

    // Top-left corner of each panel.
    const LEFT_CORNER: (u16, u16) = (0, 0);
    const CENTER_CORNER: (u16, u16) = (CENTER_START, 0);
    const RIGHT_CORNER: (u16, u16) = (RIGHT_START, 0);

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
        let text = buffer_text(&render(&App::seeded()));
        assert!(text.contains("revisa el adaptador de Codex"));
        assert!(text.contains("Listo: 2 tests nuevos en verde."));
    }

    #[test]
    fn focused_panel_has_accent_border_by_default() {
        let buffer = render(&App::new());
        assert_eq!(border_fg(&buffer, CENTER_CORNER), theme::ACCENT);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), theme::BORDER_UNFOCUSED);
        assert_eq!(border_fg(&buffer, RIGHT_CORNER), theme::BORDER_UNFOCUSED);
    }

    #[test]
    fn tab_moves_accent_border_to_next_panel() {
        let mut app = App::new();
        press(&mut app, KeyCode::Tab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, RIGHT_CORNER), theme::ACCENT);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), theme::BORDER_UNFOCUSED);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), theme::BORDER_UNFOCUSED);
    }

    #[test]
    fn backtab_moves_accent_border_to_previous_panel() {
        let mut app = App::new();
        press(&mut app, KeyCode::BackTab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), theme::ACCENT);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), theme::BORDER_UNFOCUSED);
    }

    #[test]
    fn status_bar_renders_key_hints_on_last_row() {
        let buffer = render(&App::new());
        let last_row: String = (0..WIDTH)
            .map(|x| buffer[(x, HEIGHT - 1)].symbol())
            .collect();
        assert!(last_row.contains("Tab foco"), "row was {last_row:?}");
        assert!(last_row.contains("Enter enviar"), "row was {last_row:?}");
        assert!(last_row.contains("q salir"), "row was {last_row:?}");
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
    fn enrage_replaces_columns_and_shows_mode_name() {
        let fx = crate::enrage::test_support::FakeHarness::new(
            "ui-render",
            crate::enrage::test_support::HISTORY,
        );
        let mut app = App::new();
        app.enrage = crate::enrage::EnrageState::load(fx.path());
        app.enrage_active = true;
        let text = buffer_text(&render(&app));
        assert!(text.contains(MODE_NAME));
        assert!(text.contains("Desplegar"));
        assert!(!text.contains("Conversaciones"), "main columns replaced");
    }

    #[test]
    fn status_bar_offers_enrage_only_with_harness() {
        let fx = crate::enrage::test_support::FakeHarness::new(
            "ui-hint",
            crate::enrage::test_support::HISTORY,
        );
        let last_row = |buffer: &Buffer| -> String {
            (0..WIDTH)
                .map(|x| buffer[(x, HEIGHT - 1)].symbol())
                .collect()
        };
        let plain = last_row(&render(&App::new()));
        assert!(!plain.contains(MODE_NAME), "row was {plain:?}");

        let mut app = App::new();
        app.enrage = crate::enrage::EnrageState::load(fx.path());
        let hinted = last_row(&render(&app));
        assert!(
            hinted.contains(&format!("E {MODE_NAME}")),
            "row was {hinted:?}"
        );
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
