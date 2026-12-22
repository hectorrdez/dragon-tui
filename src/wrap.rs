//! Row counting for text drawn with `Paragraph` (feature 056).
//!
//! Every place that needs "how many rows does this text take" asks ratatui
//! itself, through the same `Paragraph` settings the render uses, so the count
//! can never drift from the real word wrap (wide chars, long words, `\n`).
//! Callers must build the paragraph with [`paragraph`] and render that same
//! value (or one built the same way) to keep the two in step.

use ratatui::text::Text;
use ratatui::widgets::{Paragraph, Wrap};

/// The one `Paragraph` configuration used for wrapped text in the panels.
/// Count rows with `paragraph(text).line_count(width)` (empty text is one row,
/// width 0 is zero rows) and draw that same paragraph.
pub fn paragraph<'a>(text: impl Into<Text<'a>>) -> Paragraph<'a> {
    Paragraph::new(text).wrap(Wrap { trim: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped_rows(text: &str, width: u16) -> usize {
        paragraph(text).line_count(width)
    }

    #[test]
    fn word_wrap_breaks_on_spaces() {
        assert_eq!(wrapped_rows("alfa bravo", 10), 1);
        assert_eq!(wrapped_rows("alfa bravo", 5), 2);
    }

    #[test]
    fn words_longer_than_the_width_are_hard_broken() {
        // 10 chars at width 4: "abcd" "efgh" "ij".
        assert_eq!(wrapped_rows("abcdefghij", 4), 3);
        // A long word after a short one starts on its own rows.
        assert_eq!(wrapped_rows("ab abcdefghij", 4), 4);
    }

    #[test]
    fn wide_emoji_count_two_columns() {
        // Three emoji are 6 columns, but only 3 chars: at width 4 they need 2 rows.
        // The old char-count estimate said 1.
        assert_eq!(wrapped_rows("😀😀😀", 4), 2);
        // Same text fits in one row at width 6.
        assert_eq!(wrapped_rows("😀😀😀", 6), 1);
    }

    #[test]
    fn multi_line_text_counts_every_line_and_blank_lines() {
        assert_eq!(wrapped_rows("a\nb", 10), 2);
        assert_eq!(wrapped_rows("a\n\nb", 10), 3);
        // Each logical line wraps on its own: "alfa" "bravo" | "charl" "ie".
        assert_eq!(wrapped_rows("alfa bravo\ncharlie", 5), 4);
    }

    #[test]
    fn empty_text_is_one_row() {
        assert_eq!(wrapped_rows("", 10), 1);
    }

    #[test]
    fn zero_width_yields_zero_rows() {
        assert_eq!(wrapped_rows("alfa", 0), 0);
    }
}
