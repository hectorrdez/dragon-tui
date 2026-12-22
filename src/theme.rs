//! Dragon palette: the single source of colors for the UI.
//! Values come from `docs/design/DESIGN.md`. No other module may build a
//! `Color::Rgb` literal.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding};

use crate::icons::{self, Icon};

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
/// Inter-agent messages (088): dim rule on the left, muted header and body.
pub const PEER_RULE: Color = Color::Rgb(0x2a, 0x24, 0x23);
pub const PEER_MUTED: Color = Color::Rgb(0x6e, 0x67, 0x65);
/// Badge of a patrol round (086): muted gray, no status meaning.
pub const PEER_ROUND: Color = Color::Rgb(0x6e, 0x67, 0x65);
/// Raised surface (Stitch `surface-container-high`): selected rows.
pub const SURFACE_HIGH: Color = Color::Rgb(0x2e, 0x29, 0x27);
/// Usage-cap marker drawn on the usage bar (feature 081).
pub const CAP_MARKER: Color = Color::White;

/// Orange (t = 0) to red (t = 1) blend between the two accent colors.
pub fn accent_gradient(t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let (Color::Rgb(r0, g0, b0), Color::Rgb(r1, g1, b1)) = (ACCENT, ACCENT_SECONDARY) else {
        return ACCENT;
    };
    let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
    Color::Rgb(mix(r0, r1), mix(g0, g1), mix(b0, b1))
}

/// Left accent bar drawn on the selected row.
/// Same glyph as `Icon::Bar`; the UI draws it through `icons::g(Icon::Bar)`.
#[cfg(test)]
pub const SELECTED_BAR: &str = "▌";

/// Selected-row bar for the active icon mode.
pub fn selected_bar() -> &'static str {
    icons::g(Icon::Bar)
}

/// Agent state shown as a colored badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Running,
    Idle,
    Error,
    /// The agent asked a question and waits for the user's pick.
    Waiting,
    /// The agent was closed: adapter stopped, row kept (dimmed).
    Stopped,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Running => "RUNNING",
            Status::Idle => "IDLE",
            Status::Error => "ERROR",
            Status::Waiting => "ESPERANDO",
            Status::Stopped => "STOPPED",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Status::Running => Icon::Running,
            Status::Idle => Icon::Idle,
            Status::Error => Icon::Error,
            Status::Waiting => Icon::Question,
            Status::Stopped => Icon::Power,
        }
    }

    pub fn color(self) -> Color {
        match self {
            Status::Running => STATUS_RUNNING,
            Status::Idle => STATUS_IDLE,
            Status::Error => STATUS_ERROR,
            Status::Waiting => ACCENT,
            Status::Stopped => TEXT_SECONDARY,
        }
    }
}

/// Style for text colored by an agent state.
pub fn status_style(status: Status) -> Style {
    Style::new().fg(status.color())
}

/// Bold, colored state badge with its icon (e.g. `● RUNNING`).
pub fn status_badge(status: Status) -> Span<'static> {
    Span::styled(
        format!("{} {}", icons::g(status.icon()), status.label()),
        status_style(status).add_modifier(Modifier::BOLD),
    )
}

/// Bold, colored badge with an icon and an arbitrary label (e.g. `✔ CONECTADO`).
pub fn labeled_badge(icon: Icon, label: &'static str, color: Color) -> Span<'static> {
    Span::styled(
        format!("{} {label}", icons::g(icon)),
        Style::new().fg(color).add_modifier(Modifier::BOLD),
    )
}

/// Warning badge of an agent running without permission checks (`⚠ YOLO`).
pub fn yolo_badge() -> Span<'static> {
    labeled_badge(Icon::Warning, "YOLO", STATUS_ERROR)
}

/// Secondary, dimmed text.
pub fn dim() -> Style {
    Style::new().fg(TEXT_SECONDARY)
}

/// Panel title ` ⌂ Conversaciones (3) `: accent icon, bold name, dim count.
pub fn panel_title(icon: Icon, text: &str, count: Option<usize>, focused: bool) -> Line<'static> {
    let name_color = if focused { ACCENT } else { TEXT };
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(icons::g(icon), Style::new().fg(ACCENT)),
        Span::raw(" "),
        Span::styled(
            text.to_string(),
            Style::new().fg(name_color).add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(count) = count {
        spans.push(Span::styled(format!(" ({count})"), dim()));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// Like `panel_title`, but picks the longest candidate that fits `width` columns
/// (the block's outer width minus its 2 border cells): each name is tried with its
/// count first, then without, then the next (shorter) name.
pub fn panel_title_fit(
    icon: Icon,
    names: &[&str],
    count: Option<usize>,
    focused: bool,
    width: u16,
) -> Line<'static> {
    let room = usize::from(width.saturating_sub(2));
    let mut last = None;
    for name in names {
        for with_count in [count, None] {
            let line = panel_title(icon, name, with_count, focused);
            if line.width() <= room {
                return line;
            }
            last = Some(line);
        }
    }
    last.unwrap_or_else(|| panel_title(icon, "", None, focused))
}

/// Key-hint chips from text like `Tab foco   Enter enviar`: groups are split on
/// runs of 2+ spaces, the first word of each is the key (accent, bold).
pub fn hint_chips(hints: &str) -> Vec<Span<'static>> {
    let mut spans = vec![Span::raw(" ")];
    let groups = hints
        .split("  ")
        .map(str::trim)
        .filter(|group| !group.is_empty());
    for (index, group) in groups.enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                format!(" {} ", icons::g(Icon::Dot)),
                Style::new().fg(BORDER_UNFOCUSED),
            ));
        }
        let (key, label) = group.split_once(' ').unwrap_or((group, ""));
        spans.push(Span::styled(
            key.to_string(),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
        if !label.is_empty() {
            spans.push(Span::styled(format!(" {label}"), dim()));
        }
    }
    spans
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
        .padding(Padding::horizontal(1))
        .style(Style::new().bg(PANEL_BG).fg(TEXT))
}

/// Highlight for the selected row: accent bold text on a raised surface.
pub fn selected_row_style() -> Style {
    Style::new()
        .fg(ACCENT)
        .bg(SURFACE_HIGH)
        .add_modifier(Modifier::BOLD)
}

/// Style of the left accent bar on the selected row.
pub fn selected_bar_style() -> Style {
    Style::new().fg(ACCENT)
}

/// Style of the bottom key-hint bar.
pub fn status_bar_style() -> Style {
    Style::new().fg(TEXT_SECONDARY).bg(PANEL_BG)
}

/// Style of the "ir abajo" button shown over a chat scrolled up (feature 082).
pub fn jump_button_style() -> Style {
    Style::new()
        .fg(CANVAS_BG)
        .bg(ACCENT)
        .add_modifier(Modifier::BOLD)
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
        assert_eq!(badge.content, "✖ ERROR");
        assert_eq!(badge.style.fg, Some(STATUS_ERROR));
    }

    #[test]
    fn badges_carry_icons_and_ascii_fallback() {
        assert_eq!(status_badge(Status::Running).content, "● RUNNING");
        assert_eq!(status_badge(Status::Idle).content, "◐ IDLE");
        crate::icons::with_ascii(true, || {
            assert_eq!(status_badge(Status::Running).content, "* RUNNING");
        });
    }

    #[test]
    fn panel_title_has_icon_name_and_count() {
        let line = panel_title(Icon::Conversations, "Conversaciones", Some(3), false);
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, " ⌂ Conversaciones (3) ");
        let bare = panel_title(Icon::Chat, "Chat", None, true);
        let text: String = bare.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, " ❯ Chat ");
    }

    #[test]
    fn panel_title_fit_drops_count_then_shortens_name() {
        let text = |line: Line<'static>| -> String {
            line.spans.iter().map(|s| s.content.as_ref()).collect()
        };
        let names = ["Agentes corriendo", "Agentes"];
        let wide = panel_title_fit(Icon::Agents, &names, Some(2), false, 40);
        assert_eq!(text(wide), " ⚑ Agentes corriendo (2) ");
        let mid = panel_title_fit(Icon::Agents, &names, Some(2), false, 18);
        assert_eq!(text(mid), " ⚑ Agentes (2) ");
        let tight = panel_title_fit(Icon::Agents, &names, Some(2), false, 12);
        assert_eq!(text(tight), " ⚑ Agentes ");
    }

    #[test]
    fn hint_chips_split_key_and_label() {
        let spans = hint_chips("Tab foco   q salir");
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("Tab"));
        assert!(text.contains("foco"));
        assert!(text.contains("q"));
        assert!(text.contains("salir"));
        let key = spans.iter().find(|s| s.content.trim() == "Tab").unwrap();
        assert_eq!(key.style.fg, Some(ACCENT));
    }

    #[test]
    fn focused_border_uses_accent() {
        assert_eq!(border_color(true), ACCENT);
        assert_eq!(border_color(false), BORDER_UNFOCUSED);
    }

    fn collect_rs_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn ui_source_has_no_color_literals() {
        // The palette above is the only place colors are defined: every other
        // source file under src/ must use theme consts, not `Color::`/`Rgb(`.
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs_files(&src, &mut files);
        assert!(files.len() > 10, "expected src/**/*.rs, found {files:?}");

        let mut offenders = Vec::new();
        for file in &files {
            if file.file_name().is_some_and(|name| name == "theme.rs") {
                continue;
            }
            let text = std::fs::read_to_string(file).expect("read source");
            for (number, line) in text.lines().enumerate() {
                if line.contains("Rgb(") || line.contains("Color::") {
                    offenders.push(format!("{}:{}", file.display(), number + 1));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "use theme consts instead of color literals: {offenders:#?}"
        );
    }
}
