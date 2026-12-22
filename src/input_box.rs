//! Message input shared by the normal chat, the Enrage orchestrator panel and
//! the agent session view (feature 068): one renderer and one geometry, so the
//! three look and behave the same and the mouse hit tests use the same rects.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::config::{ChatConfig, InputStyle};
use crate::icons::{self, Icon};
use crate::text_input::TextInput;
use crate::theme;

/// Columns the frame of the input takes: both borders of the box, or the "> "
/// prefix of the line style.
const CHROME_COLS: u16 = 2;

/// Keys of the message input, the same in the three chats (one help table).
pub const KEY_HINTS: &str = "Enter enviar   Alt+Enter linea";

/// Width available to the text of an input drawn in a column `width` wide.
pub fn text_width(width: u16) -> usize {
    usize::from(width.saturating_sub(CHROME_COLS))
}

/// Height of the input (border included) for `text_rows` rows of text.
pub fn height(cfg: &ChatConfig, text_rows: usize) -> u16 {
    match cfg.input_style {
        InputStyle::Line => 1,
        InputStyle::Box => (text_rows.clamp(1, cfg.max_lines())) as u16 + 2,
    }
}

/// Splits `inner` (the inside of a chat panel) into the messages above, the
/// queue panel (`queue_rows` tall, 0 = none; feature 072) and the input below,
/// which grows with its `text_rows` up to the configured maximum.
pub fn split(inner: Rect, cfg: &ChatConfig, text_rows: usize, queue_rows: u16) -> [Rect; 3] {
    Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(queue_rows),
        Constraint::Length(height(cfg, text_rows)),
    ])
    .areas(inner)
}

/// Rows the queue panel may take in `inner` once the input of `text_rows` rows
/// is placed (what `queue_panel::height` receives as `avail`).
pub fn queue_room(inner: Rect, cfg: &ChatConfig, text_rows: usize) -> u16 {
    inner.height.saturating_sub(height(cfg, text_rows))
}

/// Area of the text inside the input `area` (what the cursor and mouse use).
pub fn text_area(cfg: &ChatConfig, area: Rect) -> Rect {
    match cfg.input_style {
        InputStyle::Box => Block::bordered().inner(area),
        InputStyle::Line => {
            let [_, text] =
                Layout::horizontal([Constraint::Length(CHROME_COLS), Constraint::Min(0)])
                    .areas(area);
            text
        }
    }
}

/// Draws the input in `area`. `text` is `None` while the field is idle (the
/// placeholder shows, no text and no cursor); `focused` colors the border and
/// puts the cursor in the text.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    cfg: &ChatConfig,
    text: Option<&TextInput>,
    placeholder: &str,
    focused: bool,
) {
    let inner = match cfg.input_style {
        InputStyle::Box => {
            let block = Block::bordered()
                .title(Line::from(vec![
                    Span::styled(
                        format!(" {} ", icons::g(Icon::Prompt)),
                        Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("Mensaje ", theme::dim()),
                ]))
                .border_style(Style::new().fg(theme::border_color(focused)))
                .style(Style::new().bg(theme::PANEL_BG).fg(theme::TEXT));
            let inner = block.inner(area);
            frame.render_widget(block, area);
            inner
        }
        InputStyle::Line => {
            let [prefix, text_area] =
                Layout::horizontal([Constraint::Length(CHROME_COLS), Constraint::Min(0)])
                    .areas(area);
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "> ",
                    Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
                )),
                prefix,
            );
            text_area
        }
    };
    // Placeholder first; the field draws nothing when empty, so it stays visible.
    if text.is_none_or(TextInput::is_empty) {
        frame.render_widget(
            Paragraph::new(Line::styled(placeholder, theme::dim())),
            inner,
        );
    }
    if let Some(text) = text {
        // Scrolls to keep the cursor row visible when the text is taller than the box.
        text.render(frame, inner, Style::new().fg(theme::TEXT), focused);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_grows_with_the_text_up_to_the_configured_maximum() {
        let cfg = ChatConfig::default();
        assert_eq!(height(&cfg, 0), 3);
        assert_eq!(height(&cfg, 1), 3);
        assert_eq!(height(&cfg, 3), 5);
        assert_eq!(height(&cfg, 50), cfg.max_lines() as u16 + 2);
        let tall = ChatConfig {
            input_max_lines: 12,
            ..cfg
        };
        assert_eq!(height(&tall, 50), 14);
    }

    #[test]
    fn line_style_is_one_row_and_text_starts_after_the_prefix() {
        let cfg = ChatConfig {
            input_style: InputStyle::Line,
            ..ChatConfig::default()
        };
        assert_eq!(height(&cfg, 9), 1);
        let area = Rect::new(4, 7, 30, 1);
        assert_eq!(text_area(&cfg, area), Rect::new(6, 7, 28, 1));
        let boxed = text_area(&ChatConfig::default(), Rect::new(4, 7, 30, 3));
        assert_eq!(boxed, Rect::new(5, 8, 28, 1));
    }

    #[test]
    fn out_of_range_maximum_is_clamped() {
        let low = ChatConfig {
            input_max_lines: 0,
            ..ChatConfig::default()
        };
        assert_eq!(low.max_lines(), 3);
        let high = ChatConfig {
            input_max_lines: 99,
            ..ChatConfig::default()
        };
        assert_eq!(high.max_lines(), 12);
    }
}
