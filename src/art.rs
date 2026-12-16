//! Block-art dragon for the welcome card. The 32x32 pixel grid in
//! `assets/dragon.pix` (the single source of every dragon image) is packed two
//! pixel rows per text row with half blocks: 32 columns by 16 rows.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::theme;

/// The hand-drawn grid: `#` filled pixel, `o` eye (drawn filled), `.` empty.
const GRID: &str = include_str!("../assets/dragon.pix");
/// Width of the art in terminal columns (one pixel per column).
pub const ART_COLS: usize = 32;
/// Height of the art in terminal rows (two pixel rows per row).
pub const ART_ROWS: usize = 16;

fn pixels() -> Vec<&'static [u8]> {
    GRID.lines()
        .filter(|l| !l.is_empty())
        .map(str::as_bytes)
        .collect()
}

fn filled(rows: &[&[u8]], row: usize, col: usize) -> bool {
    matches!(rows.get(row).and_then(|r| r.get(col)), Some(b'#' | b'o'))
}

fn glyph(top: bool, bottom: bool) -> char {
    match (top, bottom) {
        (true, true) => '█',
        (true, false) => '▀',
        (false, true) => '▄',
        (false, false) => ' ',
    }
}

/// Plain text rows of the art (half blocks), one string per row.
pub fn art_rows() -> Vec<String> {
    let rows = pixels();
    (0..ART_ROWS)
        .map(|r| {
            (0..ART_COLS)
                .map(|c| glyph(filled(&rows, r * 2, c), filled(&rows, r * 2 + 1, c)))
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
    fn grid_is_square_and_uses_valid_characters() {
        let rows = pixels();
        assert_eq!(rows.len(), ART_ROWS * 2);
        for row in &rows {
            assert_eq!(row.len(), ART_COLS);
            assert!(row.iter().all(|b| matches!(b, b'#' | b'o' | b'.')));
        }
        let small: Vec<&str> = include_str!("../assets/dragon16.pix")
            .lines()
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(small.len(), 16);
        assert!(
            small
                .iter()
                .all(|r| r.len() == 16 && r.bytes().all(|b| matches!(b, b'#' | b'o' | b'.')))
        );
    }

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
    fn art_matches_the_grid_pixel_for_pixel() {
        let grid = pixels();
        for (r, text) in art_rows().iter().enumerate() {
            for (c, ch) in text.chars().enumerate() {
                let expected = glyph(filled(&grid, r * 2, c), filled(&grid, r * 2 + 1, c));
                assert_eq!(ch, expected, "row {r} col {c}");
            }
        }
        let on: usize = grid
            .iter()
            .map(|r| r.iter().filter(|b| **b != b'.').count())
            .sum();
        assert!(on > 200, "silhouette should not be empty");
    }

    #[test]
    fn generated_assets_are_valid() {
        let svg = include_str!("../assets/dragon.svg");
        assert!(svg.contains("crispEdges") && svg.contains("<rect"));

        let png = include_bytes!("../assets/dragon.png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 256);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 256);

        let ico = include_bytes!("../assets/dragon.ico");
        assert_eq!(u16::from_le_bytes([ico[2], ico[3]]), 1, "icon type");
        let count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
        assert_eq!(count, 4);
        let sizes: Vec<u32> = (0..count)
            .map(|i| match ico[6 + i * 16] {
                0 => 256,
                n => u32::from(n),
            })
            .collect();
        assert_eq!(sizes, [16, 32, 48, 256]);
        for i in 0..count {
            let e = &ico[6 + i * 16..22 + i * 16];
            let len = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
            let off = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
            assert_eq!(&ico[off..off + 8], b"\x89PNG\r\n\x1a\n");
            assert!(off + len <= ico.len());
        }
    }

    #[test]
    fn full_art_needs_height_and_unicode_mode() {
        crate::icons::with_ascii(false, || {
            assert!(full_art_fits(40, 10));
            assert!(!full_art_fits(15, 10));
        });
        crate::icons::with_ascii(true, || assert!(!full_art_fits(40, 10)));
    }
}
