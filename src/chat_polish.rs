//! Pure pieces of the chat polish of feature 069: turn separator, turn footer,
//! thinking row, code frames and tool grouping. `blocks::layout` places them;
//! each one is cheap to test on its own.

use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::blocks::Block;
use crate::config::{ThinkingIndicator, TurnSeparator};
use crate::icons::{self, Icon};
use crate::theme;

// ---------------------------------------------------------------- separator

/// Rows drawn before a user turn (not the first one). `comfortable` is the
/// density: with it, the usual blank row precedes the rule.
pub fn separator_rows(sep: TurnSeparator, width: usize, comfortable: bool) -> Vec<Line<'static>> {
    match sep {
        TurnSeparator::None => Vec::new(),
        TurnSeparator::Space => vec![Line::default()],
        TurnSeparator::Line => {
            let glyph = if icons::ascii_mode() { "-" } else { "─" };
            let mut rows = Vec::new();
            if comfortable {
                rows.push(Line::default());
            }
            rows.push(Line::from(Span::styled(
                glyph.repeat(width),
                Style::new().fg(theme::BORDER_UNFOCUSED),
            )));
            rows
        }
    }
}

// ---------------------------------------------------------------- footer

/// Tokens as `842`, `1.2k` or `3.4M`.
pub fn fmt_tokens(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// Footer row of a turn: model, tokens and cost, each only when known.
pub fn footer_line(
    model: &str,
    input: u64,
    output: u64,
    cost: Option<f64>,
    width: usize,
) -> Option<Line<'static>> {
    let mut parts: Vec<String> = Vec::new();
    if !model.is_empty() {
        parts.push(model.to_string());
    }
    if input + output > 0 {
        parts.push(format!(
            "{} ent / {} sal",
            fmt_tokens(input),
            fmt_tokens(output)
        ));
    }
    if let Some(cost) = cost {
        parts.push(format!("${cost:.4}"));
    }
    if input + output == 0 && cost.is_none() {
        return None;
    }
    let sep = if icons::ascii_mode() { " | " } else { " · " };
    let text = crate::blocks::truncate(&parts.join(sep), width.saturating_sub(2).max(1));
    Some(Line::from(vec![
        Span::styled(icons::g(Icon::Dot), theme::dim()),
        Span::raw(" "),
        Span::styled(text, theme::dim()),
    ]))
}

// ---------------------------------------------------------------- thinking

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_ASCII: [&str; 4] = ["|", "/", "-", "\\"];

/// Animation frame for the wall clock; 0 when motion is reduced.
pub fn spinner_frame(reduced_motion: bool) -> usize {
    if reduced_motion {
        return 0;
    }
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    (ms / 90) as usize
}

/// "pensando..." row. `frame` is `None` when motion is reduced, which freezes
/// the animated indicator like the static one.
pub fn thinking_line(indicator: ThinkingIndicator, frame: usize) -> Option<Line<'static>> {
    let glyph = match indicator {
        ThinkingIndicator::Hidden => return None,
        ThinkingIndicator::Static => icons::g(Icon::Running),
        ThinkingIndicator::Animated if icons::ascii_mode() => {
            SPINNER_ASCII[frame % SPINNER_ASCII.len()]
        }
        ThinkingIndicator::Animated => SPINNER[frame % SPINNER.len()],
    };
    Some(Line::from(vec![
        Span::styled(glyph, Style::new().fg(theme::ACCENT)),
        Span::raw(" "),
        Span::styled("pensando...", theme::dim().add_modifier(Modifier::ITALIC)),
    ]))
}

// ---------------------------------------------------------------- frames

/// Corner and edge glyphs of a code frame.
struct Frame {
    tl: &'static str,
    tr: &'static str,
    bl: &'static str,
    br: &'static str,
    h: &'static str,
    v: &'static str,
}

fn frame_glyphs() -> Frame {
    if icons::ascii_mode() {
        Frame {
            tl: "+",
            tr: "+",
            bl: "+",
            br: "+",
            h: "-",
            v: "|",
        }
    } else {
        Frame {
            tl: "┌",
            tr: "┐",
            bl: "└",
            br: "┘",
            h: "─",
            v: "│",
        }
    }
}

/// Columns a framed body spends on its borders and padding.
pub const FRAME_CHROME: usize = 4;

fn border() -> Style {
    Style::new().fg(theme::BORDER_UNFOCUSED)
}

/// Top edge `┌─ lang ───┐` of a frame whose inner text is `inner` columns.
pub fn frame_top(title: &str, inner: usize) -> Line<'static> {
    let g = frame_glyphs();
    let total = inner + FRAME_CHROME - 2;
    let label = crate::blocks::truncate(title, total.saturating_sub(3).max(1));
    let used = 2 + UnicodeWidthStr::width(label.as_str()) + 1;
    let rest = total.saturating_sub(used);
    Line::from(vec![
        Span::styled(format!("{}{} ", g.tl, g.h), border()),
        Span::styled(label, Style::new().fg(theme::ACCENT)),
        Span::styled(format!(" {}{}", g.h.repeat(rest), g.tr), border()),
    ])
}

pub fn frame_bottom(inner: usize) -> Line<'static> {
    let g = frame_glyphs();
    Line::from(Span::styled(
        format!("{}{}{}", g.bl, g.h.repeat(inner + FRAME_CHROME - 2), g.br),
        border(),
    ))
}

/// One content row of a frame: `│ text   │`, padded to `inner` columns.
pub fn frame_row(text: &str, style: Style, inner: usize) -> Line<'static> {
    let g = frame_glyphs();
    let pad = inner.saturating_sub(UnicodeWidthStr::width(text));
    Line::from(vec![
        Span::styled(format!("{} ", g.v), border()),
        Span::styled(text.to_string(), style),
        Span::raw(" ".repeat(pad)),
        Span::styled(format!(" {}", g.v), border()),
    ])
}

// ---------------------------------------------------------------- groups

/// A run of message blocks: one block, or consecutive tool calls grouped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    One(usize),
    Tools(Vec<usize>),
}

/// Splits `kinds` (true = tool call) into runs. With `group`, two or more
/// consecutive tool calls form one `Run::Tools`; indexes are positions in
/// `kinds`.
pub fn runs(kinds: &[bool], group: bool) -> Vec<Run> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < kinds.len() {
        if group && kinds[i] {
            let mut end = i;
            while end + 1 < kinds.len() && kinds[end + 1] {
                end += 1;
            }
            if end > i {
                out.push(Run::Tools((i..=end).collect()));
                i = end + 1;
                continue;
            }
        }
        out.push(Run::One(i));
        i += 1;
    }
    out
}

/// Counts shown on a group row: (running, ok, error).
pub fn tool_counts<'a>(tools: impl IntoIterator<Item = &'a Block>) -> (usize, usize, usize) {
    use crate::blocks::ToolStatus;
    let mut counts = (0, 0, 0);
    for t in tools {
        match t.status() {
            Some(ToolStatus::Running) => counts.0 += 1,
            Some(ToolStatus::Ok) => counts.1 += 1,
            Some(ToolStatus::Error) => counts.2 += 1,
            None => {}
        }
    }
    counts
}

/// Dim text of a group row: `3 ok · 1 error · 1 en curso`.
pub fn counts_text(running: usize, ok: usize, error: usize) -> String {
    let sep = if icons::ascii_mode() { " | " } else { " · " };
    let mut parts = Vec::new();
    if ok > 0 {
        parts.push(format!("{ok} ok"));
    }
    if error > 0 {
        parts.push(format!("{error} error"));
    }
    if running > 0 {
        parts.push(format!("{running} en curso"));
    }
    parts.join(sep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn separator_modes() {
        assert!(separator_rows(TurnSeparator::None, 10, true).is_empty());
        let space = separator_rows(TurnSeparator::Space, 10, false);
        assert_eq!(space.len(), 1);
        assert_eq!(plain(&space[0]), "");
        let line = separator_rows(TurnSeparator::Line, 10, false);
        assert_eq!(line.len(), 1);
        assert_eq!(plain(&line[0]).chars().count(), 10);
        assert_eq!(separator_rows(TurnSeparator::Line, 10, true).len(), 2);
    }

    #[test]
    fn tokens_are_compact() {
        assert_eq!(fmt_tokens(0), "0");
        assert_eq!(fmt_tokens(999), "999");
        assert_eq!(fmt_tokens(1_234), "1.2k");
        assert_eq!(fmt_tokens(3_400_000), "3.4M");
    }

    #[test]
    fn footer_shows_only_known_data() {
        assert!(
            footer_line("m", 0, 0, None, 40).is_none(),
            "no data, no row"
        );
        let l = footer_line("claude-sonnet", 1200, 340, Some(0.0123), 80).unwrap();
        let t = plain(&l);
        assert!(
            t.contains("claude-sonnet") && t.contains("1.2k ent / 340 sal"),
            "{t}"
        );
        assert!(t.contains("$0.0123"));
        let tokens_only = plain(&footer_line("", 5, 1, None, 80).unwrap());
        assert!(!tokens_only.contains('$'), "unknown cost is not shown");
        let cost_only = plain(&footer_line("m", 0, 0, Some(0.5), 80).unwrap());
        assert!(!cost_only.contains("ent /"));
        let cut = plain(&footer_line("m", 5, 1, Some(1.0), 12).unwrap());
        assert!(cut.chars().count() <= 12, "{cut}");
    }

    #[test]
    fn thinking_modes() {
        assert!(thinking_line(ThinkingIndicator::Hidden, 0).is_none());
        let a = plain(&thinking_line(ThinkingIndicator::Animated, 0).unwrap());
        let b = plain(&thinking_line(ThinkingIndicator::Animated, 1).unwrap());
        assert_ne!(a, b, "frames differ");
        assert!(a.ends_with("pensando..."));
        let s0 = plain(&thinking_line(ThinkingIndicator::Static, 0).unwrap());
        let s1 = plain(&thinking_line(ThinkingIndicator::Static, 7).unwrap());
        assert_eq!(s0, s1, "static does not move");
        assert_eq!(spinner_frame(true), 0, "reduced motion is frozen");
    }

    #[test]
    fn frame_rows_share_one_width() {
        let inner = 12;
        let top = plain(&frame_top("rust", inner));
        let row = plain(&frame_row("let a;", Style::new(), inner));
        let bottom = plain(&frame_bottom(inner));
        let w = inner + FRAME_CHROME;
        for r in [&top, &row, &bottom] {
            assert_eq!(UnicodeWidthStr::width(r.as_str()), w, "{r:?}");
        }
        assert!(top.contains("rust"));
        let long = plain(&frame_top(&"x".repeat(40), inner));
        assert_eq!(
            UnicodeWidthStr::width(long.as_str()),
            w,
            "long title is cut"
        );
    }

    #[test]
    fn runs_group_two_or_more_tools() {
        let kinds = [false, true, true, true, false, true, false];
        assert_eq!(
            runs(&kinds, true),
            vec![
                Run::One(0),
                Run::Tools(vec![1, 2, 3]),
                Run::One(4),
                Run::One(5),
                Run::One(6)
            ]
        );
        assert!(runs(&kinds, false).iter().all(|r| matches!(r, Run::One(_))));
        assert_eq!(runs(&[], true), vec![]);
    }

    #[test]
    fn counts_text_lists_only_present_states() {
        assert_eq!(counts_text(0, 3, 0), "3 ok");
        assert!(counts_text(1, 2, 1).contains("1 error"));
        assert!(counts_text(1, 2, 1).contains("1 en curso"));
    }
}
