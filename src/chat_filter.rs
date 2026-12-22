//! Display filter of the orchestrator chat (feature 045). Pure: it works on the
//! whole accumulated text of one assistant chat line, so a block split across
//! many streamed chunks is hidden as soon as its opening shows up. It only
//! affects what is painted; `orchestrator::BlockParser` keeps reading the
//! original, unfiltered text.

/// `<system-reminder>` blocks (hooks and harness context the model echoes).
const REMINDER_OPEN: &str = "<system-reminder>";
const REMINDER_CLOSE: &str = "</system-reminder>";

/// Opening and closing fence of the orchestrator protocol blocks.
const DRAGON_OPEN: &str = "```dragon";
const FENCE: &str = "```";

/// Real noise lines are short; longer lines are prose and always stay.
const MAX_NOISE_LINE: usize = 160;

/// How a noise line is recognised (all comparisons ignore ASCII case).
#[derive(Clone, Copy)]
enum Pat {
    /// The line starts with this text.
    Prefix(&'static str),
    /// A short line that contains this text (MCP notices).
    Contains(&'static str),
    /// `<Event>:<name> hook ...` as printed for hook output: the first word
    /// holds a colon and the second one is `hook`.
    HookShape,
}

/// The one place that lists the noisy lines. Add a pattern here to hide more.
const NOISE_LINES: &[Pat] = &[
    // Hook output.
    Pat::HookShape,
    Pat::Prefix("UserPromptSubmit hook"),
    Pat::Prefix("PreToolUse hook"),
    Pat::Prefix("PostToolUse hook"),
    Pat::Prefix("SessionStart:"),
    Pat::Prefix("[usage]"),
    // Deferred tools and MCP notices.
    Pat::Prefix("The following deferred tools"),
    Pat::Contains("MCP servers require authentication"),
    Pat::Contains("MCP servers are still connecting"),
    Pat::Contains("MCP server is still connecting"),
];

fn is_noise_line(line: &str) -> bool {
    let text = line.trim();
    if text.chars().count() > MAX_NOISE_LINE {
        return false;
    }
    NOISE_LINES.iter().any(|pat| match pat {
        Pat::Prefix(p) => starts_with_ci(text, p),
        Pat::Contains(p) => text.to_ascii_lowercase().contains(&p.to_ascii_lowercase()),
        Pat::HookShape => {
            let mut words = text.split_whitespace();
            words
                .next()
                .is_some_and(|w| w.contains(':') && !w.ends_with(':'))
                && words.next().is_some_and(|w| w.eq_ignore_ascii_case("hook"))
        }
    })
}

fn starts_with_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Drops every `<system-reminder>` block; an unclosed one hides the rest, and
/// so does a partially streamed opening tag at the very end.
fn strip_reminders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(REMINDER_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + REMINDER_OPEN.len()..];
        match after.find(REMINDER_CLOSE) {
            Some(end) => rest = &after[end + REMINDER_CLOSE.len()..],
            None => return out,
        }
    }
    out.push_str(trim_partial_suffix(rest, REMINDER_OPEN));
    out
}

/// `text` without a trailing proper prefix (2+ chars) of `tag` (a tag still
/// being streamed). Legitimate text never ends like that for long.
fn trim_partial_suffix<'a>(text: &'a str, tag: &str) -> &'a str {
    let tail = tag.len().saturating_sub(1).min(text.len());
    for cut in (2..=tail).rev() {
        if let Some(head) = text.len().checked_sub(cut)
            && text.is_char_boundary(head)
            && tag.starts_with(&text[head..])
        {
            return &text[..head];
        }
    }
    text
}

/// Same rule as `BlockParser`: the fence starts the (trimmed) line, with the
/// `dragon` tag after it and no second fence on the line.
fn opens_dragon(line: &str) -> bool {
    line.strip_prefix(FENCE)
        .is_some_and(|rest| !rest.contains(FENCE) && rest.trim() == &DRAGON_OPEN[FENCE.len()..])
}

/// Line-based pass: `dragon` fences (whole, split or unclosed) and noise lines.
fn strip_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_dragon = false;
    let mut in_other = false;
    for piece in text.split_inclusive('\n') {
        let line = piece.trim();
        if in_dragon {
            if line == FENCE {
                in_dragon = false;
            }
            continue;
        }
        if in_other {
            if line.starts_with(FENCE) {
                in_other = false;
            }
            out.push_str(piece);
            continue;
        }
        if opens_dragon(line) {
            in_dragon = true;
            continue;
        }
        // The unfinished last line may still turn into a dragon fence
        // ("```", "```dra"): hide it until it is clear. Never a closed fence,
        // because `in_other` handled those above.
        if !piece.ends_with('\n') && line.len() >= FENCE.len() && DRAGON_OPEN.starts_with(line) {
            continue;
        }
        if line.starts_with(FENCE) && !line[FENCE.len()..].contains(FENCE) {
            in_other = true;
            out.push_str(piece);
            continue;
        }
        if is_noise_line(line) {
            continue;
        }
        out.push_str(piece);
    }
    out
}

/// Text of an orchestrator chat line as it must be shown.
pub fn clean(text: &str) -> String {
    let without_reminders = strip_reminders(text);
    let cleaned = strip_lines(&without_reminders);
    if cleaned.len() == text.len() {
        return cleaned;
    }
    // Something was removed: do not leave blank lines at the edges.
    cleaned.trim_matches(['\n', '\r']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legitimate_text_is_untouched() {
        let text = "Hola.\n\nHay 3 features:\n- una\n- dos\n\n```rust\nfn main() {}\n```\nFin.";
        assert_eq!(clean(text), text);
        assert_eq!(
            clean("  espacios\n  y sangria  \n"),
            "  espacios\n  y sangria  \n"
        );
        assert_eq!(clean(""), "");
    }

    #[test]
    fn hides_complete_and_unclosed_reminders() {
        assert_eq!(
            clean("antes <system-reminder>secreto\nmas</system-reminder> despues"),
            "antes  despues"
        );
        assert_eq!(clean("hola\n<system-reminder>sin cerrar\nmas"), "hola");
        assert_eq!(clean("hola <system-rem"), "hola ");
        assert_eq!(
            clean("a <system-reminder>x</system-reminder> b <system-reminder>y"),
            "a  b "
        );
    }

    #[test]
    fn hides_hook_lines() {
        let text = "SessionStart:startup hook success: ok\nUserPromptSubmit hook additional context\n[usage] 12%\nresto del texto";
        assert_eq!(clean(text), "resto del texto");
        assert_eq!(clean("hecho\nPostToolUse:Write hook success"), "hecho");
    }

    #[test]
    fn hides_mcp_and_deferred_tool_notices() {
        let text = "Lo que sigue\nThe following deferred tools are now available via ToolSearch.\n2 MCP servers require authentication\nMCP servers are still connecting\nfin";
        assert_eq!(clean(text), "Lo que sigue\nfin");
    }

    #[test]
    fn hides_dragon_blocks_whole_split_and_unclosed() {
        let whole = "Voy a lanzar uno.\n```dragon\n{\"cmd\":\"spawn\",\"role\":\"programador\"}\n```\nListo.";
        assert_eq!(clean(whole), "Voy a lanzar uno.\nListo.");
        // Streamed prefixes of the same text never show the block.
        for cut in 0..whole.len() {
            if !whole.is_char_boundary(cut) {
                continue;
            }
            let shown = clean(&whole[..cut]);
            assert!(!shown.contains("cmd"), "leaked at {cut}: {shown:?}");
            assert!(!shown.contains("```dra"), "leaked tag at {cut}: {shown:?}");
        }
        assert_eq!(clean("hola\n```dragon\n{\"cmd\":"), "hola");
        assert_eq!(clean("hola\n```dra"), "hola");
    }

    #[test]
    fn other_fences_survive_even_when_they_quote_dragon() {
        let text = "ejemplo\n```text\n```dragon\nnada\n```\ndespues";
        assert_eq!(clean(text), text);
    }

    #[test]
    fn mixed_chunk_keeps_only_the_conversation() {
        let text = "Hola\n<system-reminder>ctx</system-reminder>\nSessionStart:resume hook success\nAhora creo uno.\n```dragon\n{\"cmd\":\"close\",\"instance\":\"x\"}\n```\nMCP servers require authentication\nHecho.";
        assert_eq!(clean(text), "Hola\n\nAhora creo uno.\nHecho.");
    }

    #[test]
    fn noise_words_inside_a_sentence_are_kept() {
        let text = "El hook de SessionStart se ejecuta al abrir.";
        assert_eq!(clean(text), text);
    }

    #[test]
    fn legit_prose_with_noise_phrases_stays_visible() {
        for text in [
            "Los deferred tools se cargan bajo demanda.",
            "El script imprime hook success cuando termina.",
            "SessionStart se dispara al abrir la sesion.",
            "Dije que MCP servers require authentication segun la doc oficial y por eso conviene revisar la configuracion antes de lanzar nada mas en esta maquina concreta, ya que sin credenciales no hay nada que hacer.",
            "Config: hook success es el mensaje esperado",
        ] {
            assert_eq!(clean(text), text, "{text}");
        }
    }

    #[test]
    fn real_noise_shapes_are_hidden() {
        for text in [
            "SessionStart:startup hook success: ok",
            "PostToolUse:Write hook success",
            "UserPromptSubmit hook additional context: x",
            "SessionStart:resume",
            "The following deferred tools are now available via ToolSearch:",
            "[usage] 12%",
            "2 MCP servers require authentication",
        ] {
            assert_eq!(clean(&format!("a\n{text}\nb")), "a\nb", "{text}");
        }
    }

    #[test]
    fn trailing_bare_fence_is_hidden_only_while_unfinished() {
        assert_eq!(clean("hola\n```"), "hola");
        assert_eq!(clean("hola\n```d"), "hola");
        // A closed fence (inside an open block) stays.
        assert_eq!(clean("```rust\ncodigo\n```"), "```rust\ncodigo\n```");
        // Finished lines are never hidden by the partial rule.
        assert_eq!(clean("hola\n```\n"), "hola\n```\n");
    }

    #[test]
    fn fence_matching_is_the_same_as_block_parser() {
        // Mid-line fences do not open a block for the parser, nor for the filter.
        let mid = "texto ```dragon\n{\"cmd\":\"close\",\"instance\":\"x\"}\n```\n";
        assert_eq!(clean(mid), mid);
        assert!(crate::orchestrator::BlockParser::new().feed(mid).is_empty());
        // Space before the tag: the parser accepts it, so the filter hides it.
        let spaced = "``` dragon\n{\"cmd\":\"close\",\"instance\":\"x\"}\n```\nfin";
        assert_eq!(clean(spaced), "fin");
        assert_eq!(
            crate::orchestrator::BlockParser::new().feed(spaced).len(),
            1
        );
    }
}
