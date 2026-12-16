//! Block-art dragon for the welcome card. Drawn as a 34x20 bitmap and packed
//! two pixel rows per text row with half blocks, so it is 34 columns by 10 rows.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::theme;

/// Width of the art in terminal columns.
pub const ART_COLS: usize = 34;
/// Height of the art in terminal rows.
pub const ART_ROWS: usize = 10;

/// `#` = filled pixel. Rows may be shorter than `ART_COLS`; the rest is empty.
const BITMAP: [&str; ART_ROWS * 2] = [
    "##........####",
    "###......#####",
    ".####...######",
    "..#####.#######",
    "...###################",
    "....#########.###############",
    ".....###########.##############",
    "....##############################",
    "...##############..###############",
    "...###############################",
    "..##########################.##.#",
    "..#########..................#.#",
    "..##########.###############",
    ".############.#################",
    ".#############.#.#.#.#.##########",
    "..##############################",
    "...##############################",
    "....############..#######",
    ".....##########",
    "......#########",
];

fn pixel(row: usize, col: usize) -> bool {
    BITMAP[row].as_bytes().get(col) == Some(&b'#')
}

/// Plain text rows of the art (half blocks), one string per row.
pub fn art_rows() -> Vec<String> {
    (0..ART_ROWS)
        .map(|r| {
            (0..ART_COLS)
                .map(|c| match (pixel(r * 2, c), pixel(r * 2 + 1, c)) {
                    (true, true) => '█',
                    (true, false) => '▀',
                    (false, true) => '▄',
                    (false, false) => ' ',
                })
                .collect()
        })
        .collect()
}

/// The art as styled lines, orange at the top fading to red at the bottom.
pub fn art_lines() -> Vec<Line<'static>> {
    art_rows()
        .into_iter()
        .enumerate()
        .map(|(r, text)| {
            let t = r as f32 / (ART_ROWS - 1) as f32;
            Line::from(Span::styled(
                text,
                Style::new().fg(theme::accent_gradient(t)),
            ))
        })
        .collect()
}

/// Whether the full art fits above `base_lines` lines of card in `height` rows.
/// ASCII mode never shows block art.
pub fn full_art_fits(height: u16, base_lines: usize) -> bool {
    !crate::icons::ascii_mode() && usize::from(height) > base_lines + ART_ROWS
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn art_has_expected_rows_and_fits_36_columns() {
        let rows = art_rows();
        assert_eq!(rows.len(), ART_ROWS);
        for row in &rows {
            assert_eq!(row.width(), ART_COLS);
            assert!(row.width() <= 36);
        }
        assert!(rows.iter().any(|r| r.contains('█')));
        assert_eq!(art_lines().len(), ART_ROWS);
    }

    #[test]
    fn bitmap_rows_never_exceed_art_width() {
        for row in BITMAP {
            assert!(row.len() <= ART_COLS, "{row}");
        }
    }

    #[test]
    fn full_art_needs_height_and_unicode_mode() {
        crate::icons::with_ascii(false, || {
            assert!(full_art_fits(30, 10));
            assert!(!full_art_fits(15, 10));
        });
        crate::icons::with_ascii(true, || assert!(!full_art_fits(30, 10)));
    }
}
