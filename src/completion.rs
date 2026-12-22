//! Trigger detection for inline completions (feature 063): the `/` skills menu
//! now, `@` file mentions later (feature 064). Pure text logic; the caller keeps
//! the text and cursor in a `TextInput` and replaces the word with
//! `TextInput::replace_before_cursor`.

/// The word ending at the cursor, when that word starts with `trigger`.
///
/// `before` is the text before the cursor. A word starts at the beginning of the
/// text or after any whitespace (space, tab, newline), so a trigger in the middle
/// of a word (`a/b`) does not match. Returns the byte index where the word starts
/// and the query typed after the trigger (empty for the bare trigger).
pub fn trigger_query(before: &str, trigger: char) -> Option<(usize, &str)> {
    let start = before
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    let query = before[start..].strip_prefix(trigger)?;
    Some((start, query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_at_input_start() {
        assert_eq!(trigger_query("/", '/'), Some((0, "")));
        assert_eq!(trigger_query("/dep", '/'), Some((0, "dep")));
    }

    #[test]
    fn trigger_after_space_or_newline_uses_current_word() {
        assert_eq!(trigger_query("hola /de", '/'), Some((5, "de")));
        assert_eq!(trigger_query("hola\n/x", '/'), Some((5, "x")));
        assert_eq!(trigger_query("a\t/", '/'), Some((2, "")));
    }

    #[test]
    fn no_trigger_inside_a_word_or_after_a_space() {
        assert_eq!(trigger_query("hola/x", '/'), None);
        assert_eq!(trigger_query("hola ", '/'), None);
        assert_eq!(trigger_query("/a b", '/'), None);
        assert_eq!(trigger_query("", '/'), None);
    }

    #[test]
    fn other_trigger_chars_and_multibyte_text() {
        assert_eq!(trigger_query("ñ @fi", '@'), Some((3, "fi")));
        assert_eq!(trigger_query("ñ /ñ", '/'), Some((3, "ñ")));
    }
}
