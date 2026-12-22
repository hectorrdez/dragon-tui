//! Markdown for assistant prose (feature 065).
//!
//! A small hand-written, pure parser: text in, already wrapped `Line`s out, so
//! the chat layout can count rows from the lines it paints. Streaming-tolerant:
//! a marker that is not closed (yet) stays literal and is re-parsed on the next
//! render with more text.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::blocks::wrap_hard;
use crate::icons;
use crate::md_table;
use crate::theme;

pub(crate) type Cell = (char, Style);

pub(crate) fn cw(c: char) -> usize {
    c.width().unwrap_or(0)
}

pub(crate) fn text_style() -> Style {
    Style::new().fg(theme::TEXT)
}

fn inline_code_style() -> Style {
    Style::new().fg(theme::ACCENT).bg(theme::SURFACE_HIGH)
}

fn fence_style() -> Style {
    Style::new().fg(theme::TEXT).bg(theme::SURFACE_HIGH)
}

fn is_escapable(c: char) -> bool {
    matches!(c, '\\' | '`' | '*' | '_')
}

/// Index of the closing `**`/`__` run for a bold opener whose content starts at
/// `from`, taking the last two markers of a longer run.
fn find_double(chars: &[char], from: usize, m: char) -> Option<usize> {
    let mut j = from + 1;
    while j + 1 < chars.len() {
        if chars[j] == m && chars[j + 1] == m && !chars[j - 1].is_whitespace() {
            let mut k = j;
            while k + 2 < chars.len() && chars[k + 2] == m {
                k += 1;
            }
            if m == '_' && chars.get(k + 2).is_some_and(|c| c.is_alphanumeric()) {
                j += 1;
                continue;
            }
            return Some(k);
        }
        j += 1;
    }
    None
}

/// Index of the closing single marker for an italic opener whose content
/// starts at `from`; `**` pairs inside are skipped.
fn find_single(chars: &[char], from: usize, m: char) -> Option<usize> {
    let mut j = from + 1;
    while j < chars.len() {
        if chars[j] == m {
            if chars.get(j + 1) == Some(&m) {
                j += 2;
                continue;
            }
            let ok = !chars[j - 1].is_whitespace()
                && (m == '*' || !chars.get(j + 1).is_some_and(|c| c.is_alphanumeric()));
            if ok {
                return Some(j);
            }
        }
        j += 1;
    }
    None
}

fn link_style() -> Style {
    Style::new()
        .fg(theme::ACCENT)
        .add_modifier(Modifier::UNDERLINED)
}

/// `[text](url)` opening at `at`: index of the `]` and of the closing `)`.
fn find_link(chars: &[char], at: usize) -> Option<(usize, usize)> {
    let close = chars[at + 1..].iter().position(|&c| c == ']')? + at + 1;
    if close == at + 1 || chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = chars[close + 2..].iter().position(|&c| c == ')')? + close + 2;
    let url = &chars[close + 2..end];
    (!url.is_empty() && !url.iter().any(|c| c.is_whitespace())).then_some((close, end))
}

/// End (exclusive) of a bare `http(s)://` address starting at `at`; `at` when
/// there is none. Trailing punctuation is left out.
fn url_end(chars: &[char], at: usize) -> usize {
    let rest: String = chars[at..].iter().take(8).collect();
    if !(rest.starts_with("http://") || rest.starts_with("https://")) {
        return at;
    }
    let mut end = at;
    while end < chars.len() && !chars[end].is_whitespace() {
        end += 1;
    }
    while end > at && matches!(chars[end - 1], '.' | ',' | ';' | ':' | ')' | '!' | '?') {
        end -= 1;
    }
    let scheme = if rest.starts_with("https") { 8 } else { 7 };
    if end > at + scheme { end } else { at }
}

pub(crate) fn parse_inline(chars: &[char], base: Style, out: &mut Vec<Cell>) {
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        if c == '\\' && i + 1 < n && is_escapable(chars[i + 1]) {
            out.push((chars[i + 1], base));
            i += 2;
            continue;
        }
        if c == '[' {
            if let Some((text_end, url_end)) = find_link(chars, i) {
                parse_inline(&chars[i + 1..text_end], base.patch(link_style()), out);
                i = url_end + 1;
                continue;
            }
            out.push((c, base));
            i += 1;
            continue;
        }
        if c == 'h' && (i == 0 || chars[i - 1].is_whitespace() || chars[i - 1] == '(') {
            let end = url_end(chars, i);
            if end > i {
                out.extend(chars[i..end].iter().map(|&x| (x, base.patch(link_style()))));
                i = end;
                continue;
            }
        }
        if c == '`' {
            if let Some(off) = chars[i + 1..].iter().position(|&x| x == '`')
                && off > 0
            {
                let style = base.patch(inline_code_style());
                out.extend(chars[i + 1..i + 1 + off].iter().map(|&x| (x, style)));
                i += off + 2;
                continue;
            }
            out.push((c, base));
            i += 1;
            continue;
        }
        if c == '*' || c == '_' {
            let opener_ok = c == '*' || i == 0 || !chars[i - 1].is_alphanumeric();
            if opener_ok && i + 1 < n && chars[i + 1] == c {
                // Bold.
                let start = i + 2;
                if start < n
                    && !chars[start].is_whitespace()
                    && let Some(close) = find_double(chars, start, c)
                {
                    parse_inline(&chars[start..close], base.add_modifier(Modifier::BOLD), out);
                    i = close + 2;
                    continue;
                }
                out.push((c, base));
                out.push((c, base));
                i += 2;
                continue;
            }
            if opener_ok
                && i + 1 < n
                && !chars[i + 1].is_whitespace()
                && let Some(close) = find_single(chars, i + 1, c)
            {
                parse_inline(
                    &chars[i + 1..close],
                    base.add_modifier(Modifier::ITALIC),
                    out,
                );
                i = close + 1;
                continue;
            }
        }
        out.push((c, base));
        i += 1;
    }
}

/// Greedy word wrap of styled chars; words longer than a row are hard-broken.
pub(crate) fn wrap_cells(cells: &[Cell], width: usize) -> Vec<Vec<Cell>> {
    let width = width.max(1);
    let mut words: Vec<(Style, Vec<Cell>)> = Vec::new();
    let mut gap: Option<Style> = None;
    for &(c, s) in cells {
        if c.is_whitespace() {
            gap.get_or_insert(s);
        } else {
            match (words.last_mut(), gap.is_some()) {
                (Some((_, w)), false) => w.push((c, s)),
                _ => words.push((gap.unwrap_or(s), vec![(c, s)])),
            }
            gap = None;
        }
    }
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut row: Vec<Cell> = Vec::new();
    let mut used = 0;
    for (space, word) in words {
        let len: usize = word.iter().map(|&(c, _)| cw(c)).sum();
        if used > 0 && used + 1 + len <= width {
            row.push((' ', space));
            row.extend(word);
            used += 1 + len;
            continue;
        }
        if used > 0 {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        for cell in word {
            if used + cw(cell.0) > width && used > 0 {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            used += cw(cell.0);
            row.push(cell);
        }
    }
    rows.push(row);
    rows
}

pub(crate) fn spans_of(cells: &[Cell]) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur = String::new();
    let mut cur_style = Style::new();
    for &(c, s) in cells {
        if !cur.is_empty() && s != cur_style {
            spans.push(Span::styled(std::mem::take(&mut cur), cur_style));
        }
        cur_style = s;
        cur.push(c);
    }
    if !cur.is_empty() {
        spans.push(Span::styled(cur, cur_style));
    }
    spans
}

/// One block: wrapped inline text with a first-row prefix and a continuation
/// prefix of the same width, so wrapped rows align under the text.
fn emit(
    out: &mut Vec<Line<'static>>,
    text: &str,
    base: Style,
    first: Vec<Span<'static>>,
    cont: &[Span<'static>],
    prefix_w: usize,
    width: usize,
) {
    let chars: Vec<char> = text.chars().collect();
    let mut cells = Vec::new();
    parse_inline(&chars, base, &mut cells);
    let avail = width.saturating_sub(prefix_w).max(1);
    let mut first = Some(first);
    for row in wrap_cells(&cells, avail) {
        let mut spans = first.take().unwrap_or_else(|| cont.to_vec());
        spans.extend(spans_of(&row));
        out.push(Line::from(spans));
    }
}

fn spaces(n: usize) -> Span<'static> {
    Span::raw(" ".repeat(n))
}

/// Marker length of a numbered item (`12. `), when `body` starts with one.
fn numbered(body: &str) -> Option<(usize, &str)> {
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 9 {
        return None;
    }
    let mut rest = body[digits..].chars();
    let sep = rest.next()?;
    if (sep == '.' || sep == ')') && rest.next() == Some(' ') {
        Some((digits + 2, &body[digits + 2..]))
    } else {
        None
    }
}

fn split_lines(s: &str) -> Vec<String> {
    let mut lines: Vec<String> = s
        .split('\n')
        .map(|l| l.trim_end_matches('\r').replace('\t', "    "))
        .collect();
    if lines.len() > 1 && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// Leading `[ ]` / `[x]` of a task item: (checked, rest of the text).
fn task_marker(rest: &str) -> Option<(bool, &str)> {
    if let Some(t) = rest.strip_prefix("[ ] ") {
        return Some((false, t));
    }
    let tail = rest
        .strip_prefix("[x] ")
        .or_else(|| rest.strip_prefix("[X] "))?;
    Some((true, tail))
}

/// Bullet glyph by nesting depth (two spaces per level).
fn bullet_glyph(ascii: bool, depth: usize) -> &'static str {
    if ascii {
        return ["* ", "- ", "+ "][depth % 3];
    }
    ["• ", "◦ ", "▪ "][depth % 3]
}

/// Renders `text` as styled rows, each at most `width` columns wide.
pub fn render(text: &str, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let ascii = icons::ascii_mode();
    let lines = split_lines(text);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_fence = false;
    let mut at = 0;
    while at < lines.len() {
        let line = &lines[at];
        at += 1;
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            for row in wrap_hard(line, width) {
                let pad = width.saturating_sub(row.chars().map(cw).sum());
                out.push(Line::from(Span::styled(
                    format!("{row}{}", " ".repeat(pad)),
                    fence_style(),
                )));
            }
            continue;
        }
        if let Some((table, used)) = md_table::parse(&lines[at - 1..]) {
            out.extend(md_table::render(&table, width));
            at += used - 1;
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let body = &line[indent..];
        if body.trim().is_empty() {
            out.push(Line::default());
            continue;
        }
        let base = text_style();
        // Keep list nesting from eating the whole row.
        let max_indent = |marker: usize| indent.min(width.saturating_sub(marker + 4));

        let trimmed = body.trim_end();
        if trimmed.len() >= 3 && trimmed.chars().all(|c| c == '-') {
            let glyph = if ascii { "-" } else { "─" };
            out.push(Line::from(Span::styled(glyph.repeat(width), theme::dim())));
            continue;
        }
        let hashes = body.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && body[hashes..].starts_with(' ') {
            let style = Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD);
            emit(
                &mut out,
                &body[hashes + 1..],
                style,
                Vec::new(),
                &[],
                0,
                width,
            );
            continue;
        }
        if body.starts_with('>') {
            // One bar per nesting level (`> > text`).
            let mut rest = body;
            let mut depth = 0;
            while let Some(r) = rest.strip_prefix('>') {
                rest = r.strip_prefix(' ').unwrap_or(r);
                depth += 1;
            }
            let depth = depth.min(width.saturating_sub(4) / 2).max(1);
            let bar = if ascii { "| " } else { "│ " };
            let span = Span::styled(bar.repeat(depth), Style::new().fg(theme::ACCENT));
            emit(
                &mut out,
                rest,
                base.add_modifier(Modifier::ITALIC),
                vec![span.clone()],
                &[span],
                2 * depth,
                width,
            );
            continue;
        }
        let bullet = ["- ", "* ", "+ "].iter().find_map(|m| body.strip_prefix(m));
        if let Some(rest) = bullet {
            let n = max_indent(2);
            if let Some((checked, rest)) = task_marker(rest) {
                let (glyph, color) = match (checked, ascii) {
                    (true, false) => ("☑ ", theme::STATUS_RUNNING),
                    (false, false) => ("☐ ", theme::ACCENT),
                    (true, true) => ("[x] ", theme::STATUS_RUNNING),
                    (false, true) => ("[ ] ", theme::ACCENT),
                };
                let marker_w = glyph.chars().map(cw).sum::<usize>();
                let first = vec![spaces(n), Span::styled(glyph, Style::new().fg(color))];
                let style = if checked { theme::dim() } else { base };
                let cont = [spaces(n + marker_w)];
                emit(&mut out, rest, style, first, &cont, n + marker_w, width);
                continue;
            }
            let first = vec![
                spaces(n),
                Span::styled(bullet_glyph(ascii, n / 2), Style::new().fg(theme::ACCENT)),
            ];
            emit(&mut out, rest, base, first, &[spaces(n + 2)], n + 2, width);
            continue;
        }
        if let Some((marker_w, rest)) = numbered(body) {
            let n = max_indent(marker_w);
            let marker = &body[..marker_w];
            let first = vec![
                spaces(n),
                Span::styled(marker.to_string(), Style::new().fg(theme::ACCENT)),
            ];
            let cont = [spaces(n + marker_w)];
            emit(&mut out, rest, base, first, &cont, n + marker_w, width);
            continue;
        }
        emit(&mut out, line, base, Vec::new(), &[], 0, width);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn rows(text: &str, width: usize) -> Vec<String> {
        render(text, width).iter().map(plain).collect()
    }

    /// Style of the first span whose text contains `needle`.
    fn style_of(lines: &[Line], needle: &str) -> Style {
        lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains(needle))
            .unwrap_or_else(|| panic!("no span with {needle}"))
            .style
    }

    #[test]
    fn bold_italic_and_code_drop_their_markers() {
        let l = render("a **bold** b *it* c _it2_ d `code`", 80);
        assert_eq!(plain(&l[0]), "a bold b it c it2 d code");
        assert!(style_of(&l, "bold").add_modifier.contains(Modifier::BOLD));
        assert!(style_of(&l, "it").add_modifier.contains(Modifier::ITALIC));
        assert!(style_of(&l, "it2").add_modifier.contains(Modifier::ITALIC));
        assert_eq!(style_of(&l, "code").bg, Some(theme::SURFACE_HIGH));
    }

    #[test]
    fn nested_bold_italic() {
        let l = render("***both*** and **b *i* b**", 80);
        assert_eq!(plain(&l[0]), "both and b i b");
        let s = style_of(&l, "both");
        assert!(s.add_modifier.contains(Modifier::BOLD));
        assert!(s.add_modifier.contains(Modifier::ITALIC));
    }

    #[test]
    fn unclosed_markers_stay_literal() {
        assert_eq!(rows("**bold", 80), vec!["**bold"]);
        assert_eq!(rows("hola *cursiva", 80), vec!["hola *cursiva"]);
        assert_eq!(rows("un `codigo", 80), vec!["un `codigo"]);
        assert_eq!(rows("a ** b ** c", 80), vec!["a ** b ** c"]);
        assert_eq!(rows("snake_case_name", 80), vec!["snake_case_name"]);
        assert_eq!(rows("2 * 3 * 4", 80), vec!["2 * 3 * 4"]);
    }

    #[test]
    fn stream_prefix_then_closed_reparses() {
        assert_eq!(rows("**bo", 80), vec!["**bo"]);
        assert_eq!(rows("**bold**", 80), vec!["bold"]);
    }

    #[test]
    fn escaped_marker_is_literal() {
        assert_eq!(rows(r"\*no\*", 80), vec!["*no*"]);
    }

    #[test]
    fn headings_are_bold_accent() {
        let l = render("# Uno\n## Dos\n### Tres\n#nohead", 80);
        assert_eq!(plain(&l[0]), "Uno");
        assert_eq!(plain(&l[1]), "Dos");
        assert_eq!(plain(&l[2]), "Tres");
        assert_eq!(plain(&l[3]), "#nohead");
        let s = style_of(&l, "Uno");
        assert_eq!(s.fg, Some(theme::ACCENT));
        assert!(s.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn bullets_and_numbers() {
        let got = rows("- uno\n* dos\n1. tres\n2) cuatro", 80);
        assert_eq!(got.len(), 4);
        assert!(got[0].ends_with("uno") && got[0].starts_with(['•', '*']));
        assert!(got[1].ends_with("dos"));
        assert_eq!(got[2], "1. tres");
        assert_eq!(got[3], "2) cuatro");
    }

    #[test]
    fn nested_lists_indent_by_leading_spaces() {
        let got = rows("- a\n  - b\n    - c", 80);
        assert!(got[1].starts_with("  "));
        assert!(got[2].starts_with("    "));
        assert!(got[2].ends_with(" c"));
    }

    #[test]
    fn wrapped_bullet_aligns_under_the_text() {
        let got = rows("- alfa bravo charlie delta", 12);
        assert!(got.len() > 1);
        assert!(got[0].starts_with(['•', '*']));
        for r in &got[1..] {
            assert!(r.starts_with("  "), "{r:?}");
            assert!(!r.starts_with("   "), "{r:?}");
        }
        assert!(got.iter().all(|r| r.chars().map(cw).sum::<usize>() <= 12));
    }

    #[test]
    fn wrapped_numbered_and_nested_align() {
        let got = rows("10. alfa bravo charlie delta", 14);
        assert_eq!(got[0], "10. alfa bravo");
        assert_eq!(got[1], "    charlie");
        let got = rows("  - alfa bravo charlie delta", 12);
        assert!(got[0].starts_with("  "));
        for r in &got[1..] {
            assert!(r.starts_with("    "), "{r:?}");
        }
    }

    #[test]
    fn wide_chars_wrap_by_columns() {
        // Each emoji is 2 columns: 3 per 6-column row after the 2-col marker.
        let got = rows("- 😀😀😀😀😀😀", 8);
        assert!(got.iter().all(|r| r.chars().map(cw).sum::<usize>() <= 8));
        assert_eq!(got.len(), 2);
        let got = rows("你好 世界 你好", 5);
        assert!(got.iter().all(|r| r.chars().map(cw).sum::<usize>() <= 5));
    }

    #[test]
    fn quote_repeats_its_bar_on_wrapped_rows() {
        let got = rows("> alfa bravo charlie", 10);
        assert!(got.len() > 1);
        assert!(got.iter().all(|r| r.starts_with(['│', '|'])));
        assert!(got[0].contains("alfa"));
    }

    #[test]
    fn rule_spans_the_width() {
        let got = rows("---", 6);
        assert_eq!(got[0].chars().count(), 6);
        assert!(got[0].chars().all(|c| c == '─' || c == '-'));
    }

    #[test]
    fn fenced_block_keeps_lines_and_markdown_literal() {
        let l = render("```rust\nlet  a = **x**;\n    indented\n```\nfin", 40);
        let t: Vec<String> = l.iter().map(plain).collect();
        assert_eq!(t.len(), 3);
        assert!(t[0].starts_with("let  a = **x**;"));
        assert!(t[1].starts_with("    indented"));
        assert_eq!(t[2], "fin");
        assert_eq!(l[0].spans[0].style.bg, Some(theme::SURFACE_HIGH));
        assert_eq!(l[2].spans[0].style.bg, None);
    }

    #[test]
    fn unclosed_fence_renders_as_code() {
        let l = render("```\n- no list", 20);
        assert_eq!(l.len(), 1);
        assert!(plain(&l[0]).starts_with("- no list"));
    }

    #[test]
    fn blank_lines_and_trailing_newline() {
        assert_eq!(rows("a\n\nb\n", 10), vec!["a", "", "b"]);
        assert_eq!(rows("", 10), vec![""]);
    }

    #[test]
    fn long_word_is_hard_broken() {
        let got = rows("abcdefghij", 4);
        assert_eq!(got, vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn table_renders_aligned_columns_and_streams() {
        let got = rows("| a | b |\n|---|---|\n| 1 | 22 |\nfin", 30);
        assert_eq!(got.len(), 4, "{got:?}");
        assert!(got[1].contains('─') || got[1].contains('-'));
        assert_eq!(got[3], "fin");
        // Header alone is still plain text while streaming.
        assert_eq!(rows("| a | b |", 30), vec!["| a | b |"]);
        // A half-written row renders as a short row.
        let partial = rows("| a | b |\n|---|---|\n| 1", 30);
        assert_eq!(partial.len(), 3);
    }

    #[test]
    fn table_rows_never_exceed_the_width() {
        let text = "| clave | descripcion |\n|---|---|\n| a | texto largo de la celda |\n";
        for w in [8usize, 14, 22, 40] {
            let l = render(text, w);
            assert!(
                l.iter()
                    .all(|r| plain(r).chars().map(cw).sum::<usize>() <= w)
            );
        }
    }

    #[test]
    fn links_are_underlined_and_drop_their_target() {
        let l = render("ver [la doc](https://x.io/a) y https://y.io/b.", 80);
        assert_eq!(plain(&l[0]), "ver la doc y https://y.io/b.");
        assert!(
            style_of(&l, "la doc")
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
        assert!(
            style_of(&l, "https://y.io/b")
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
        let dot = l[0].spans.last().unwrap();
        assert!(!dot.style.add_modifier.contains(Modifier::UNDERLINED));
        // Unclosed forms stay literal.
        assert_eq!(rows("[txt](sin cierre", 80), vec!["[txt](sin cierre"]);
        assert_eq!(rows("[solo] texto", 80), vec!["[solo] texto"]);
    }

    #[test]
    fn task_items_show_check_boxes() {
        let got = rows("- [ ] pendiente\n- [x] hecha\n  - [X] anidada", 80);
        assert!(got[0].starts_with(['☐', '[']), "{got:?}");
        assert!(got[1].starts_with(['☑', '[']));
        assert!(got[1].ends_with("hecha") && !got[1].contains("[x]") || icons::ascii_mode());
        assert!(got[2].starts_with("  "));
        assert!(got[0].ends_with("pendiente"));
        let l = render("- [x] hecha", 80);
        assert_eq!(style_of(&l, "hecha").fg, theme::dim().fg);
    }

    #[test]
    fn nested_quotes_repeat_bars_and_nested_bullets_change_glyph() {
        let got = rows("> > hondo", 20);
        assert!(
            got[0].starts_with("│ │ ") || got[0].starts_with("| | "),
            "{got:?}"
        );
        let got = rows("- a\n  - b\n    - c", 20);
        let glyphs: Vec<char> = got
            .iter()
            .map(|r| r.trim_start().chars().next().unwrap())
            .collect();
        assert_eq!(glyphs.len(), 3);
        assert!(glyphs[0] != glyphs[1] && glyphs[1] != glyphs[2]);
    }
}
