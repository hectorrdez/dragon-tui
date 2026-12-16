//! Block-art dragon for the welcome card. Two sizes come from the pixel grids
//! in `assets/`: the full 32x32 `dragon.pix` (32 columns by 16 rows) and the
//! compact 16x16 `dragon16.pix` (16 columns by 8 rows). Each grid is packed two
//! pixel rows per text row with half blocks.

use ratatui::layout::Alignment;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::theme;

/// The hand-drawn grid: `#` filled pixel, `o` eye (drawn filled), `.` empty.
const GRID: &str = include_str!("../assets/dragon.pix");
/// The compact grid, same notation as `GRID`.
const SMALL_GRID: &str = include_str!("../assets/dragon16.pix");
/// Width of the art in terminal columns (one pixel per column).
pub const ART_COLS: usize = 32;
/// Height of the art in terminal rows (two pixel rows per row).
pub const ART_ROWS: usize = 16;
/// Width of the compact art in terminal columns.
pub const SMALL_COLS: usize = 16;
/// Height of the compact art in terminal rows.
pub const SMALL_ROWS: usize = 8;

/// Rows the full art takes including the blank line below it.
const FULL_FOOTPRINT: usize = ART_ROWS + 1;
/// Rows the compact art takes including the blank line below it.
const SMALL_FOOTPRINT: usize = SMALL_ROWS + 1;

/// Which dragon, if any, the welcome card can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtSize {
    Full,
    Small,
    None,
}

fn parse(grid: &'static str) -> Vec<&'static [u8]> {
    grid.lines()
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

/// Packs a pixel grid into `text_rows` rows of `cols` half-block glyphs.
fn pack(grid: &'static str, cols: usize, text_rows: usize) -> Vec<String> {
    let rows = parse(grid);
    (0..text_rows)
        .map(|r| {
            (0..cols)
                .map(|c| glyph(filled(&rows, r * 2, c), filled(&rows, r * 2 + 1, c)))
                .collect()
        })
        .collect()
}

/// Plain text rows of the full art (half blocks), one string per row.
pub fn art_rows() -> Vec<String> {
    pack(GRID, ART_COLS, ART_ROWS)
}

/// Plain text rows of the compact art, one string per row.
pub fn small_art_rows() -> Vec<String> {
    pack(SMALL_GRID, SMALL_COLS, SMALL_ROWS)
}

/// Styles rows top to bottom, orange at the top fading to red at the bottom,
/// and centers them.
fn gradient_lines(rows: Vec<String>) -> Vec<Line<'static>> {
    let last = rows.len().saturating_sub(1).max(1) as f32;
    rows.into_iter()
        .enumerate()
        .map(|(r, text)| {
            let t = r as f32 / last;
            Line::from(Span::styled(
                text,
                Style::new().fg(theme::accent_gradient(t)),
            ))
            .alignment(Alignment::Center)
        })
        .collect()
}

/// The full art as styled, centered lines.
pub fn art_lines() -> Vec<Line<'static>> {
    gradient_lines(art_rows())
}

/// The compact art as styled, centered lines.
pub fn small_art_lines() -> Vec<Line<'static>> {
    gradient_lines(small_art_rows())
}

/// Which art fits above `base_lines` lines of card in `height` rows. The art
/// needs its rows plus one blank line, and must leave the card strictly
/// shorter than the area. ASCII mode never shows block art.
pub fn pick(height: u16, base_lines: usize) -> ArtSize {
    if crate::icons::ascii_mode() {
        return ArtSize::None;
    }
    let height = usize::from(height);
    if height > base_lines + FULL_FOOTPRINT {
        ArtSize::Full
    } else if height > base_lines + SMALL_FOOTPRINT {
        ArtSize::Small
    } else {
        ArtSize::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn grid_is_square_and_uses_valid_characters() {
        let rows = parse(GRID);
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
        let grid = parse(GRID);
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
    fn pick_boundaries() {
        crate::icons::with_ascii(false, || {
            // Card of 10 lines: full needs more than 10 + 17 rows, small more
            // than 10 + 9 rows.
            assert_eq!(pick(40, 10), ArtSize::Full);
            assert_eq!(pick(28, 10), ArtSize::Full);
            assert_eq!(pick(27, 10), ArtSize::Small);
            assert_eq!(pick(20, 10), ArtSize::Small);
            assert_eq!(pick(19, 10), ArtSize::None);
            assert_eq!(pick(12, 10), ArtSize::None);
            assert_eq!(pick(0, 10), ArtSize::None);
        });
    }

    #[test]
    fn pick_is_none_in_ascii_mode() {
        crate::icons::with_ascii(true, || {
            assert_eq!(pick(60, 4), ArtSize::None);
            assert_eq!(pick(20, 4), ArtSize::None);
        });
    }

    #[test]
    fn small_art_matches_dragon16_grid() {
        let rows = small_art_rows();
        assert_eq!(rows.len(), SMALL_ROWS);
        let grid = parse(SMALL_GRID);
        assert_eq!(grid.len(), SMALL_ROWS * 2);
        for row in &grid {
            assert_eq!(row.len(), SMALL_COLS);
        }
        for (r, text) in rows.iter().enumerate() {
            assert_eq!(text.width(), SMALL_COLS, "row {r}");
            for (c, ch) in text.chars().enumerate() {
                let expected = glyph(filled(&grid, r * 2, c), filled(&grid, r * 2 + 1, c));
                assert_eq!(ch, expected, "row {r} col {c}");
            }
        }
        assert!(rows.iter().any(|r| r.contains('█') || r.contains('▀')));
        assert_eq!(small_art_lines().len(), SMALL_ROWS);
    }
}
