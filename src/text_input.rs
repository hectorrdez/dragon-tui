//! Editable text with a cursor (feature 049): the chat input, the Enrage
//! prompts and the orchestrator line.
//!
//! The cursor is a byte index that always sits on a char boundary. Rows are
//! word-wrapped here, so the rows drawn, the rows Up/Down move through and the
//! cell the terminal cursor is put on all come from the same layout.

use std::cell::Cell;
use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The character a key types into a text field, if it types one.
///
/// Plain or Shift+letter types its char. Ctrl and Alt both set is AltGr on
/// European keyboards (`@ # [ ] { } \ | ~ €`), so it types too. Ctrl alone or
/// Alt alone is a shortcut, not text.
pub fn is_text_key(key: &KeyEvent) -> Option<char> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    (ctrl == alt).then_some(c)
}

/// Largest paste taken at once, in chars. Longer text is cut and the user is told (feature 070).
pub const PASTE_MAX_CHARS: usize = 100_000;

/// Pasted text ready for a field: CRLF and CR become LF, and a single-line field
/// turns every line break into a space. Cut to `PASTE_MAX_CHARS`; the flag is
/// true when something was cut.
pub fn clean_paste(text: &str, single_line: bool) -> (String, bool) {
    let mut out = text.replace("\r\n", "\n").replace('\r', "\n");
    if single_line {
        out = out.replace('\n', " ");
    }
    let truncated = out.chars().count() > PASTE_MAX_CHARS;
    if truncated {
        out = out.chars().take(PASTE_MAX_CHARS).collect();
    }
    (out, truncated)
}

/// Appends pasted text to a single-line `String` field. True when it was truncated.
pub fn paste_line(buf: &mut String, text: &str) -> bool {
    let (clean, truncated) = clean_paste(text, true);
    buf.push_str(&clean);
    truncated
}

#[derive(Debug, Clone, Default)]
pub struct TextInput {
    text: String,
    cursor: usize,
    /// Width of the last render. Up and Down move by visual rows of this width.
    width: Cell<usize>,
    /// First visual row shown by the last render; a mouse click maps to what is drawn.
    top: Cell<usize>,
}

impl TextInput {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Byte index of the cursor.
    #[allow(dead_code)] // read by tests and kept for callers that need the raw index
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replaces the text; the cursor goes to its end.
    #[allow(dead_code)] // tests set whole texts; the menus replace words instead
    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
    }

    /// Text before the cursor.
    pub fn before_cursor(&self) -> &str {
        &self.text[..self.cursor]
    }

    /// Replaces the text from byte `start` up to the cursor with `insert`; the
    /// cursor goes to the end of `insert` and the text after it stays.
    pub fn replace_before_cursor(&mut self, start: usize, insert: &str) {
        self.text.replace_range(start..self.cursor, insert);
        self.cursor = start + insert.len();
    }

    #[allow(dead_code)] // part of the API; the chat and prompts clear through `take`
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    /// Returns the text and leaves the field empty.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    /// Inserts pasted text at the cursor (multi-line allowed). True when it was truncated.
    pub fn paste(&mut self, text: &str) -> bool {
        let (clean, truncated) = clean_paste(text, false);
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        truncated
    }

    pub fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    pub fn backspace(&mut self) {
        if let Some(prev) = self.prev_boundary() {
            self.text.replace_range(prev..self.cursor, "");
            self.cursor = prev;
        }
    }

    pub fn delete(&mut self) {
        if let Some(c) = self.text[self.cursor..].chars().next() {
            self.text
                .replace_range(self.cursor..self.cursor + c.len_utf8(), "");
        }
    }

    /// Ctrl+Backspace: removes back to the start of the previous word.
    pub fn delete_word_back(&mut self) {
        let start = self.word_left_index();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn left(&mut self) {
        if let Some(prev) = self.prev_boundary() {
            self.cursor = prev;
        }
    }

    pub fn right(&mut self) {
        if let Some(c) = self.text[self.cursor..].chars().next() {
            self.cursor += c.len_utf8();
        }
    }

    /// Start of the current logical line (text between '\n' marks).
    pub fn home(&mut self) {
        self.cursor = self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1);
    }

    /// End of the current logical line.
    pub fn end(&mut self) {
        self.cursor = self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i);
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_left_index();
    }

    /// Moves to the start of the next word.
    pub fn word_right(&mut self) {
        let rest = &self.text[self.cursor..];
        let past_word = rest.trim_start_matches(|c: char| !c.is_whitespace());
        let next = past_word.trim_start_matches(char::is_whitespace);
        self.cursor = self.text.len() - next.len();
    }

    /// Moves to the visual row above, keeping the column when the row is long enough.
    pub fn up(&mut self) {
        self.move_row(-1);
    }

    /// Moves to the visual row below, keeping the column when the row is long enough.
    pub fn down(&mut self) {
        self.move_row(1);
    }

    /// Places the cursor at a cell (`col`, `row`) of the text laid out at `width`,
    /// as a mouse click on the input would.
    pub fn set_cursor_from_cell(&mut self, col: usize, row: usize, width: usize) {
        let rows = self.rows(width);
        let row = row.min(rows.len() - 1);
        let wrapped = is_wrapped(&rows, row);
        self.cursor = index_at(&self.text, &rows[row], col, wrapped);
    }

    /// Mouse click at screen cell (`x`, `y`) on the box `area` the text was last
    /// drawn in. Uses the scroll of that render, so the cell is the one the user
    /// sees. Cells outside the box are clamped to its edges.
    pub fn place_cursor_at(&mut self, area: Rect, x: u16, y: u16) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let width = area.width as usize;
        let col = usize::from(x.saturating_sub(area.x));
        let row = self.top.get() + usize::from(y.saturating_sub(area.y));
        self.set_cursor_from_cell(col, row, width);
    }

    /// Visual rows of the text at `width` columns, as byte ranges into the text.
    /// A '\n' ends a row and is not part of any range; a wrapped row ends where the next starts.
    pub fn rows(&self, width: usize) -> Vec<Range<usize>> {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut offset = 0;
        for segment in self.text.split('\n') {
            wrap_segment(segment, offset, width, &mut rows);
            offset += segment.len() + 1;
        }
        rows
    }

    /// Draws the text (wrapped, scrolled so the cursor row is visible) into `area`
    /// and, when `focused`, puts the terminal cursor on the cursor cell.
    /// An empty field draws nothing, so the caller can paint a placeholder first.
    pub fn render(&self, frame: &mut Frame, area: Rect, style: Style, focused: bool) {
        self.width.set(area.width as usize);
        if area.width == 0 || area.height == 0 {
            return;
        }
        let rows = self.rows(area.width as usize);
        let (row, col) = self.locate(&rows);
        let top = (row + 1).saturating_sub(area.height as usize);
        self.top.set(top);
        if !self.text.is_empty() {
            let lines: Vec<Line> = rows
                .iter()
                .map(|r| Line::styled(self.text[r.clone()].to_string(), style))
                .collect();
            let top = u16::try_from(top).unwrap_or(u16::MAX);
            frame.render_widget(Paragraph::new(lines).scroll((top, 0)), area);
        }
        if focused {
            let col = col.min(usize::from(area.width) - 1);
            let x = area.x + u16::try_from(col).unwrap_or(0);
            let y = area.y + u16::try_from(row - top).unwrap_or(0);
            frame.set_cursor_position(Position::new(x, y));
        }
    }

    /// Row index and display column of the cursor within `rows`.
    fn locate(&self, rows: &[Range<usize>]) -> (usize, usize) {
        let row = rows
            .iter()
            .rposition(|r| r.start <= self.cursor)
            .unwrap_or(0);
        let col = self.text[rows[row].start..self.cursor].width();
        (row, col)
    }

    fn move_row(&mut self, delta: isize) {
        // Never rendered (no width yet): one row per logical line.
        let width = match self.width.get() {
            0 => usize::from(u16::MAX),
            w => w,
        };
        let rows = self.rows(width);
        let (row, col) = self.locate(&rows);
        let Some(target) = row.checked_add_signed(delta).filter(|t| *t < rows.len()) else {
            return;
        };
        let wrapped = is_wrapped(&rows, target);
        self.cursor = index_at(&self.text, &rows[target], col, wrapped);
    }

    fn prev_boundary(&self) -> Option<usize> {
        self.text[..self.cursor]
            .chars()
            .next_back()
            .map(|c| self.cursor - c.len_utf8())
    }

    fn word_left_index(&self) -> usize {
        let before = self.text[..self.cursor].trim_end_matches(char::is_whitespace);
        let word = before.trim_end_matches(|c: char| !c.is_whitespace());
        word.len()
    }
}

/// True when `rows[row]` is continued by the next row (a soft wrap, not a '\n').
fn is_wrapped(rows: &[Range<usize>], row: usize) -> bool {
    rows.get(row + 1)
        .is_some_and(|next| next.start == rows[row].end)
}

/// Byte index in `row` nearest to display column `col`. A soft-wrapped row stops
/// before its last character, so the cursor stays on that row and not the next.
fn index_at(text: &str, row: &Range<usize>, col: usize, wrapped: bool) -> usize {
    let mut used = 0;
    for (i, c) in text[row.clone()].char_indices() {
        if used + c.width().unwrap_or(0) > col {
            return row.start + i;
        }
        used += c.width().unwrap_or(0);
    }
    if wrapped {
        text[row.clone()]
            .char_indices()
            .next_back()
            .map_or(row.start, |(i, _)| row.start + i)
    } else {
        row.end
    }
}

/// Greedy word wrap of one logical line (`segment`, starting at byte `offset`).
/// Breaks after the last space that fits; a word longer than `width` is split.
fn wrap_segment(segment: &str, offset: usize, width: usize, rows: &mut Vec<Range<usize>>) {
    let mut start = 0;
    let mut col = 0;
    let mut break_after: Option<usize> = None;
    for (i, c) in segment.char_indices() {
        let w = c.width().unwrap_or(0);
        while col + w > width && col > 0 {
            match break_after.filter(|&b| b > start) {
                Some(b) => {
                    rows.push(offset + start..offset + b);
                    start = b;
                }
                None => {
                    rows.push(offset + start..offset + i);
                    start = i;
                }
            }
            col = segment[start..i].width();
            break_after = None;
        }
        col += w;
        if c.is_whitespace() {
            break_after = Some(i + c.len_utf8());
        }
    }
    rows.push(offset + start..offset + segment.len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::{Backend, TestBackend};

    fn at(text: &str, cursor: usize) -> TextInput {
        let mut input = TextInput::new();
        input.set(text);
        input.cursor = cursor;
        input
    }

    #[test]
    fn insert_in_the_middle_after_moving_left() {
        let mut input = at("abcdef", 6);
        for _ in 0..3 {
            input.left();
        }
        input.insert('X');
        assert_eq!(input.as_str(), "abcXdef");
        assert_eq!(input.cursor(), 4);
    }

    #[test]
    fn backspace_and_delete_at_the_edges_do_nothing() {
        let mut input = at("ab", 0);
        input.backspace();
        assert_eq!(input.as_str(), "ab");
        input.set("ab");
        input.delete();
        assert_eq!(input.as_str(), "ab");
        input.backspace();
        assert_eq!(input.as_str(), "a");
        input.left();
        input.delete();
        assert_eq!(input.as_str(), "");
    }

    #[test]
    fn unicode_keeps_the_cursor_on_char_boundaries() {
        let mut input = TextInput::new();
        for c in "áé😀x".chars() {
            input.insert(c);
            assert!(input.as_str().is_char_boundary(input.cursor()));
        }
        input.left();
        input.left();
        assert_eq!(input.cursor(), "áé".len());
        input.delete();
        assert_eq!(input.as_str(), "áéx");
        input.backspace();
        assert_eq!(input.as_str(), "áx");
        assert!(input.as_str().is_char_boundary(input.cursor()));
        input.right();
        assert_eq!(input.cursor(), input.as_str().len());
    }

    #[test]
    fn wide_emoji_counts_two_columns_in_the_cell() {
        // "😀" is 4 bytes and 2 columns wide; the cursor after "😀a" is column 3.
        let input = at("😀ab", 5);
        let rows = input.rows(10);
        assert_eq!(input.locate(&rows), (0, 3));
    }

    #[test]
    fn word_moves_skip_runs_of_spaces() {
        let mut input = at("uno dos  tres", 13);
        input.word_left();
        assert_eq!(input.cursor(), 9);
        input.word_left();
        assert_eq!(input.cursor(), 4);
        input.word_left();
        assert_eq!(input.cursor(), 0);
        input.word_right();
        assert_eq!(input.cursor(), 4);
        input.word_right();
        assert_eq!(input.cursor(), 9);
        input.word_right();
        assert_eq!(input.cursor(), 13);
    }

    #[test]
    fn ctrl_backspace_removes_one_word() {
        let mut input = at("uno dos", 7);
        input.delete_word_back();
        assert_eq!(input.as_str(), "uno ");
        assert_eq!(input.cursor(), 4);
    }

    #[test]
    fn home_and_end_work_per_logical_line() {
        let mut input = at("ab\ncd", 4);
        input.home();
        assert_eq!(input.cursor(), 3);
        input.end();
        assert_eq!(input.cursor(), 5);
        input.set("ab\ncd");
        input.cursor = 1;
        input.end();
        assert_eq!(input.cursor(), 2);
        input.home();
        assert_eq!(input.cursor(), 0);
    }

    #[test]
    fn rows_wrap_on_words_and_split_long_words() {
        let input = at("alfa bravo", 10);
        assert_eq!(input.rows(10).len(), 1);
        let rows = input.rows(5);
        assert_eq!(rows.len(), 2);
        assert_eq!(&input.as_str()[rows[0].clone()], "alfa ");
        assert_eq!(&input.as_str()[rows[1].clone()], "bravo");
        assert_eq!(at("abcdefghij", 0).rows(4).len(), 3);
        assert_eq!(at("", 0).rows(4).len(), 1);
    }

    #[test]
    fn up_and_down_move_between_visual_rows() {
        // Rows at width 5: "alfa " / "bravo" / "x".
        let mut input = at("alfa bravo\nx", 7); // "bravo" row, column 2
        input.width.set(5);
        input.up();
        assert_eq!(input.cursor(), 2);
        input.down();
        assert_eq!(input.cursor(), 7);
        input.down();
        assert_eq!(input.cursor(), 12, "hard line ends at its last column");
        input.down();
        assert_eq!(input.cursor(), 12, "no row below: stays put");
    }

    #[test]
    fn click_maps_cell_to_byte_index() {
        let mut input = at("ab\ncd", 0);
        input.set_cursor_from_cell(1, 1, 10);
        assert_eq!(input.cursor(), 4);
        input.set_cursor_from_cell(9, 0, 10);
        assert_eq!(input.cursor(), 2);
    }

    #[test]
    fn click_on_the_box_follows_the_scroll_of_render() {
        // Width 5 gives rows "aa ", "bb ", "cc ", "dd ee"; a 3-row box with the
        // cursor at the end scrolls to show rows 1..=3.
        let mut input = at("aa bb cc dd ee", 14);
        let area = Rect::new(4, 2, 5, 3);
        assert_eq!(input.rows(5).len(), 4);
        let mut terminal = Terminal::new(TestBackend::new(12, 6)).unwrap();
        terminal
            .draw(|frame| input.render(frame, area, Style::new(), true))
            .unwrap();
        input.place_cursor_at(area, 4, 2);
        assert_eq!(input.cursor(), 3, "first visible row is \"bb \"");
        input.place_cursor_at(area, 5, 3);
        assert_eq!(input.cursor(), 7, "second column of \"cc \"");
        input.place_cursor_at(area, 40, 40);
        assert_eq!(
            input.cursor(),
            14,
            "outside the box clamps to the last row end"
        );
    }

    #[test]
    fn click_places_cursor_where_render_draws_it() {
        let mut input = at("uno dos tres cuatro cinco seis siete", 35);
        let area = Rect::new(0, 0, 10, 2);
        let mut terminal = Terminal::new(TestBackend::new(10, 2)).unwrap();
        terminal
            .draw(|frame| input.render(frame, area, Style::new(), true))
            .unwrap();
        let drawn = terminal.backend_mut().get_cursor_position().unwrap();
        let before = input.cursor();
        input.place_cursor_at(area, drawn.x, drawn.y);
        assert_eq!(input.cursor(), before, "clicking the drawn cursor keeps it");
    }

    #[test]
    fn cursor_is_drawn_at_its_real_cell() {
        let mut input = at("abcdef", 6);
        for _ in 0..3 {
            input.left();
        }
        input.insert('X');
        let mut terminal = Terminal::new(TestBackend::new(20, 3)).unwrap();
        terminal
            .draw(|frame| input.render(frame, Rect::new(0, 0, 20, 3), Style::new(), true))
            .unwrap();
        terminal
            .backend_mut()
            .assert_cursor_position(Position::new(4, 0));
    }

    #[test]
    fn cursor_stays_visible_when_the_text_scrolls() {
        // Cursor at the end of a text that needs more rows than the 2-row box.
        let input = at("uno dos tres cuatro cinco seis siete", 35);
        assert!(input.rows(10).len() > 2);
        let mut terminal = Terminal::new(TestBackend::new(10, 2)).unwrap();
        terminal
            .draw(|frame| input.render(frame, Rect::new(0, 0, 10, 2), Style::new(), true))
            .unwrap();
        let y = terminal.backend_mut().get_cursor_position().unwrap().y;
        assert_eq!(y, 1, "the cursor row is the last visible row");
    }

    #[test]
    fn replace_before_cursor_touches_only_the_word() {
        let mut input = at("hola /de tail", 8);
        input.replace_before_cursor(5, "/deploy ");
        assert_eq!(input.as_str(), "hola /deploy  tail");
        assert_eq!(input.before_cursor(), "hola /deploy ");
        let mut plain = at("/dep", 4);
        plain.replace_before_cursor(0, "/deploy ");
        assert_eq!(plain.as_str(), "/deploy ");
        assert_eq!(plain.before_cursor(), "/deploy ");
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn altgr_ctrl_alt_types_its_char() {
        let key = press(
            KeyCode::Char('@'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(is_text_key(&key), Some('@'));
    }

    #[test]
    fn ctrl_alone_or_alt_alone_is_not_text() {
        let ctrl = press(KeyCode::Char('a'), KeyModifiers::CONTROL);
        let alt = press(KeyCode::Char('b'), KeyModifiers::ALT);
        assert_eq!(is_text_key(&ctrl), None);
        assert_eq!(is_text_key(&alt), None);
    }

    #[test]
    fn shift_and_plain_chars_are_text() {
        let shift = press(KeyCode::Char('A'), KeyModifiers::SHIFT);
        let plain = press(KeyCode::Char('x'), KeyModifiers::NONE);
        assert_eq!(is_text_key(&shift), Some('A'));
        assert_eq!(is_text_key(&plain), Some('x'));
    }

    #[test]
    fn non_char_keys_are_not_text() {
        let enter = press(KeyCode::Enter, KeyModifiers::NONE);
        let backspace = press(
            KeyCode::Backspace,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        );
        assert_eq!(is_text_key(&enter), None);
        assert_eq!(is_text_key(&backspace), None);
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    #[test]
    fn crlf_and_cr_become_lf() {
        assert_eq!(
            clean_paste("a\r\nb\rc\n", false),
            ("a\nb\nc\n".to_string(), false)
        );
    }

    #[test]
    fn single_line_turns_breaks_into_spaces() {
        assert_eq!(
            clean_paste("uno\r\ndos\ntres", true),
            ("uno dos tres".to_string(), false)
        );
    }

    #[test]
    fn long_paste_is_cut_and_flagged() {
        let text = "é".repeat(PASTE_MAX_CHARS + 5);
        let (clean, truncated) = clean_paste(&text, false);
        assert!(truncated);
        assert_eq!(clean.chars().count(), PASTE_MAX_CHARS);
    }

    #[test]
    fn paste_inserts_at_cursor_and_keeps_the_rest() {
        let mut input = TextInput::new();
        input.set("hola fin");
        input.cursor = 5;
        assert!(!input.paste("mundo\r\nun"));
        assert_eq!(input.as_str(), "hola mundo\nunfin");
        assert_eq!(input.before_cursor(), "hola mundo\nun");
    }

    #[test]
    fn paste_line_pushes_one_line() {
        let mut buf = String::from("a");
        assert!(!paste_line(&mut buf, "b\r\nc"));
        assert_eq!(buf, "ab c");
    }
}
