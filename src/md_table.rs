//! Markdown tables for assistant prose (feature 069).
//!
//! `parse` recognises a header row followed by a separator row; `render` lays
//! the cells out in aligned columns, wrapped to the width so the rows painted
//! are exactly the rows counted. Streaming-tolerant: a header with no
//! separator yet is not a table and stays plain text.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::icons;
use crate::markdown::{Cell, cw, parse_inline, spans_of, text_style, wrap_cells};
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub aligns: Vec<Align>,
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Cells of one `| a | b |` row; `\|` stays inside its cell.
fn split_row(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'|') {
            cur.push('|');
            chars.next();
        } else if c == '|' {
            cells.push(std::mem::take(&mut cur).trim().to_string());
        } else {
            cur.push(c);
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        cells.push(tail.to_string());
    }
    cells
}

/// Alignments of a separator row (`|---|:-:|--:|`), `None` when it is not one.
fn parse_separator(line: &str) -> Option<Vec<Align>> {
    if !line.contains('-') {
        return None;
    }
    let cells = split_row(line);
    if cells.is_empty() {
        return None;
    }
    cells
        .iter()
        .map(|c| {
            let core = c.trim_matches(':');
            if core.is_empty() || !core.chars().all(|ch| ch == '-') {
                return None;
            }
            Some(match (c.starts_with(':'), c.ends_with(':')) {
                (true, true) => Align::Center,
                (false, true) => Align::Right,
                _ => Align::Left,
            })
        })
        .collect()
}

/// Table starting at `lines[0]`: its model and how many lines it used.
pub fn parse(lines: &[String]) -> Option<(Table, usize)> {
    let head = lines.first()?;
    if !head.contains('|') {
        return None;
    }
    let header = split_row(head);
    let aligns = parse_separator(lines.get(1)?)?;
    if header.is_empty() || header.len() != aligns.len() {
        return None;
    }
    let mut rows = Vec::new();
    let mut used = 2;
    for line in &lines[2..] {
        if line.trim().is_empty() || !line.contains('|') {
            break;
        }
        let mut cells = split_row(line);
        cells.resize(header.len(), String::new());
        rows.push(cells);
        used += 1;
    }
    Some((
        Table {
            aligns,
            header,
            rows,
        },
        used,
    ))
}

fn cells_of(text: &str, base: Style) -> Vec<Cell> {
    let chars: Vec<char> = text.chars().collect();
    let mut cells = Vec::new();
    parse_inline(&chars, base, &mut cells);
    cells
}

fn row_width(cells: &[Cell]) -> usize {
    cells.iter().map(|&(c, _)| cw(c)).sum()
}

/// Column widths: natural widths, shrunk (widest first) to fit `avail`.
fn fit(natural: &[usize], avail: usize) -> Vec<usize> {
    let mut widths: Vec<usize> = natural.iter().map(|&w| w.max(1)).collect();
    while widths.iter().sum::<usize>() > avail {
        let widest = widths
            .iter()
            .enumerate()
            .max_by_key(|&(_, w)| *w)
            .map_or(0, |(i, _)| i);
        if widths[widest] <= 1 {
            break;
        }
        widths[widest] -= 1;
    }
    widths
}

fn padded(row: &[Cell], width: usize, align: Align) -> Vec<Span<'static>> {
    let gap = width.saturating_sub(row_width(row));
    let (left, right) = match align {
        Align::Left => (0, gap),
        Align::Right => (gap, 0),
        Align::Center => (gap / 2, gap - gap / 2),
    };
    let mut spans = Vec::new();
    if left > 0 {
        spans.push(Span::raw(" ".repeat(left)));
    }
    spans.extend(spans_of(row));
    if right > 0 {
        spans.push(Span::raw(" ".repeat(right)));
    }
    spans
}

/// Rows of `table` at most `width` columns wide.
pub fn render(table: &Table, width: usize) -> Vec<Line<'static>> {
    let ncols = table.header.len();
    let ascii = icons::ascii_mode();
    let (bar, cross, rule) = if ascii {
        (" | ", "-+-", "-")
    } else {
        (" │ ", "─┼─", "─")
    };
    let gaps = 3 * (ncols - 1);
    let head_style = text_style().add_modifier(Modifier::BOLD);
    let header: Vec<Vec<Cell>> = table
        .header
        .iter()
        .map(|t| cells_of(t, head_style))
        .collect();
    let body: Vec<Vec<Vec<Cell>>> = table
        .rows
        .iter()
        .map(|r| r.iter().map(|t| cells_of(t, text_style())).collect())
        .collect();
    let mut natural = vec![1; ncols];
    for row in std::iter::once(&header).chain(body.iter()) {
        for (c, cell) in row.iter().enumerate() {
            natural[c] = natural[c].max(row_width(cell));
        }
    }
    if width < gaps + ncols {
        // Too narrow for columns: one plain wrapped row per table row.
        let mut out = Vec::new();
        for row in std::iter::once(&header).chain(body.iter()) {
            let mut joined: Vec<Cell> = Vec::new();
            for (c, cell) in row.iter().enumerate() {
                if c > 0 {
                    joined.push((' ', text_style()));
                }
                joined.extend(cell.iter().copied());
            }
            out.extend(
                wrap_cells(&joined, width)
                    .iter()
                    .map(|r| Line::from(spans_of(r))),
            );
        }
        return out;
    }
    let widths = fit(&natural, width - gaps);
    let dim = theme::dim();
    let mut out = Vec::new();
    let emit_row = |row: &[Vec<Cell>], out: &mut Vec<Line<'static>>| {
        let wrapped: Vec<Vec<Vec<Cell>>> = row
            .iter()
            .enumerate()
            .map(|(c, cell)| wrap_cells(cell, widths[c]))
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
        for r in 0..height {
            let mut spans: Vec<Span<'static>> = Vec::new();
            for (c, lines) in wrapped.iter().enumerate() {
                if c > 0 {
                    spans.push(Span::styled(bar, dim));
                }
                let empty: Vec<Cell> = Vec::new();
                spans.extend(padded(
                    lines.get(r).unwrap_or(&empty),
                    widths[c],
                    table.aligns[c],
                ));
            }
            out.push(Line::from(spans));
        }
    };
    emit_row(&header, &mut out);
    let mut sep = String::new();
    for (c, w) in widths.iter().enumerate() {
        if c > 0 {
            sep.push_str(cross);
        }
        sep.push_str(&rule.repeat(*w));
    }
    out.push(Line::from(Span::styled(sep, dim)));
    for row in &body {
        emit_row(row, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    fn plain(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn parses_header_separator_alignment_and_rows() {
        let l = lines("| a | b | c |\n|:--|:-:|--:|\n| 1 | 2 | 3 |\n| 4 |\nfin");
        let (t, used) = parse(&l).unwrap();
        assert_eq!(used, 4);
        assert_eq!(t.aligns, vec![Align::Left, Align::Center, Align::Right]);
        assert_eq!(t.rows[1], vec!["4", "", ""], "short rows are padded");
    }

    #[test]
    fn header_without_separator_is_not_a_table() {
        assert!(parse(&lines("| a | b |")).is_none());
        assert!(parse(&lines("| a | b |\n| 1 | 2 |")).is_none());
        assert!(
            parse(&lines("a | b\n--|--")).is_some(),
            "pipes without edges"
        );
        assert!(parse(&lines("| a | b |\n|---|")).is_none(), "column count");
    }

    #[test]
    fn columns_align_and_rule_follows_header() {
        let (t, _) = parse(&lines(
            "| nombre | n |\n|---|--:|\n| uno | 1 |\n| dos | 22 |",
        ))
        .unwrap();
        let rows: Vec<String> = render(&t, 40).iter().map(plain).collect();
        assert_eq!(rows.len(), 4);
        assert!(rows[1].chars().all(|c| matches!(c, '─' | '┼' | '-' | '+')));
        let w = rows[0].chars().count();
        assert!(rows.iter().all(|r| r.chars().count() == w), "{rows:?}");
        assert!(rows[3].ends_with("22"));
        assert!(rows[2].ends_with(" 1"), "right aligned: {:?}", rows[2]);
    }

    #[test]
    fn narrow_tables_wrap_cells_and_never_overflow() {
        let (t, _) = parse(&lines(
            "| clave | descripcion |\n|---|---|\n| a | una descripcion bastante larga |",
        ))
        .unwrap();
        for width in [12usize, 16, 20, 30] {
            let out = render(&t, width);
            assert!(out.len() > 3, "wrapped at {width}");
            for l in &out {
                assert!(plain(l).chars().map(cw).sum::<usize>() <= width, "{width}");
            }
        }
    }

    #[test]
    fn tiny_width_falls_back_to_plain_rows() {
        let (t, _) = parse(&lines("| aa | bb | cc |\n|-|-|-|\n| 1 | 2 | 3 |")).unwrap();
        let out = render(&t, 4);
        assert!(
            out.iter()
                .all(|l| plain(l).chars().map(cw).sum::<usize>() <= 4)
        );
    }

    #[test]
    fn inline_markdown_inside_cells() {
        let (t, _) = parse(&lines("| **x** |\n|---|\n| `y` |")).unwrap();
        let out = render(&t, 20);
        assert_eq!(plain(&out[0]).trim(), "x");
        assert!(out[0].spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(plain(&out[2]).trim(), "y");
    }

    #[test]
    fn escaped_pipe_stays_in_its_cell() {
        let (t, _) = parse(&lines("| a |\n|---|\n| x \\| y |")).unwrap();
        assert_eq!(t.rows[0], vec!["x | y"]);
    }
}
