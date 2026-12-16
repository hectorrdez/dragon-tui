//! Dragon palette: the single source of colors for the UI.
//! Values come from `docs/design/DESIGN.md`. No other module may build a
//! `Color::Rgb` literal.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType};

pub const CANVAS_BG: Color = Color::Rgb(0x0d, 0x0b, 0x0b);
pub const PANEL_BG: Color = Color::Rgb(0x14, 0x11, 0x11);
pub const BORDER_UNFOCUSED: Color = Color::Rgb(0x2a, 0x24, 0x23);
/// Dragon orange: focused border and primary accent.
pub const ACCENT: Color = Color::Rgb(0xff, 0x5a, 0x1f);
/// Dragon red: secondary accent.
pub const ACCENT_SECONDARY: Color = Color::Rgb(0xe0, 0x3a, 0x1e);
pub const TEXT: Color = Color::Rgb(0xeb, 0xe6, 0xe4);
pub const TEXT_SECONDARY: Color = Color::Rgb(0x6e, 0x67, 0x65);
pub const STATUS_RUNNING: Color = Color::Rgb(0x10, 0xb9, 0x81);
pub const STATUS_IDLE: Color = Color::Rgb(0xf5, 0x9e, 0x0b);
pub const STATUS_ERROR: Color = Color::Rgb(0xef, 0x44, 0x44);

/// Left accent bar drawn on the selected row.
pub const SELECTED_BAR: &str = "▌";

/// Agent state shown as a colored badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Idle,
    Error,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Running => "RUNNING",
            Status::Idle => "IDLE",
            Status::Error => "ERROR",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Status::Running => STATUS_RUNNING,
            Status::Idle => STATUS_IDLE,
            Status::Error => STATUS_ERROR,
        }
    }
}

/// Style for text colored by an agent state.
pub fn status_style(status: Status) -> Style {
    Style::new().fg(status.color())
}

/// Bold, colored state label (e.g. `RUNNING`).
pub fn status_badge(status: Status) -> Span<'static> {
    Span::styled(
        status.label(),
        status_style(status).add_modifier(Modifier::BOLD),
    )
}

/// Bold, colored badge with an arbitrary label (e.g. `CONECTADO`).
pub fn labeled_badge(label: &'static str, color: Color) -> Span<'static> {
    Span::styled(label, Style::new().fg(color).add_modifier(Modifier::BOLD))
}

/// Border color: accent when focused, muted otherwise.
pub fn border_color(focused: bool) -> Color {
    if focused { ACCENT } else { BORDER_UNFOCUSED }
}

/// Square-cornered, titled panel. Focused panels get the accent border.
pub fn panel_block(title: impl Into<Line<'static>>, focused: bool) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Plain)
        .title(title)
        .title_style(Style::new().fg(TEXT))
        .border_style(Style::new().fg(border_color(focused)))
        .style(Style::new().bg(PANEL_BG).fg(TEXT))
}

/// Highlight for the selected row: orange background, dark text.
pub fn selected_row_style() -> Style {
    Style::new().fg(CANVAS_BG).bg(ACCENT)
}

/// Style of the left accent bar on the selected row.
pub fn selected_bar_style() -> Style {
    Style::new().fg(ACCENT)
}

/// Style of the bottom key-hint bar.
pub fn status_bar_style() -> Style {
    Style::new().fg(TEXT_SECONDARY).bg(PANEL_BG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_matches_design_md() {
        assert_eq!(CANVAS_BG, Color::Rgb(0x0d, 0x0b, 0x0b));
        assert_eq!(PANEL_BG, Color::Rgb(0x14, 0x11, 0x11));
        assert_eq!(BORDER_UNFOCUSED, Color::Rgb(0x2a, 0x24, 0x23));
        assert_eq!(ACCENT, Color::Rgb(0xff, 0x5a, 0x1f));
        assert_eq!(ACCENT_SECONDARY, Color::Rgb(0xe0, 0x3a, 0x1e));
        assert_eq!(TEXT, Color::Rgb(0xeb, 0xe6, 0xe4));
        assert_eq!(TEXT_SECONDARY, Color::Rgb(0x6e, 0x67, 0x65));
        assert_eq!(STATUS_RUNNING, Color::Rgb(0x10, 0xb9, 0x81));
        assert_eq!(STATUS_IDLE, Color::Rgb(0xf5, 0x9e, 0x0b));
        assert_eq!(STATUS_ERROR, Color::Rgb(0xef, 0x44, 0x44));
    }

    #[test]
    fn status_style_uses_state_colors() {
        assert_eq!(status_style(Status::Running).fg, Some(STATUS_RUNNING));
        assert_eq!(status_style(Status::Idle).fg, Some(STATUS_IDLE));
        assert_eq!(status_style(Status::Error).fg, Some(STATUS_ERROR));
    }

    #[test]
    fn status_badge_shows_label_in_state_color() {
        let badge = status_badge(Status::Error);
        assert_eq!(badge.content, "ERROR");
        assert_eq!(badge.style.fg, Some(STATUS_ERROR));
    }

    #[test]
    fn focused_border_uses_accent() {
        assert_eq!(border_color(true), ACCENT);
        assert_eq!(border_color(false), BORDER_UNFOCUSED);
    }

    #[test]
    fn ui_source_has_no_color_literals() {
        // The palette above is the only place colors are defined.
        let ui = include_str!("ui.rs");
        assert!(!ui.contains("Rgb("), "ui.rs must use theme consts");
        assert!(!ui.contains("Color::"), "ui.rs must use theme consts");
    }
}
