//! Every glyph the UI draws besides box borders lives here.
//!
//! All glyphs are single-width, text-presentation characters that exist in
//! Cascadia Mono / Consolas / Segoe UI Symbol (no emoji). `DRAGON_ASCII=1`
//! swaps each one for a plain ASCII fallback.

use std::cell::Cell;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    // Agent state.
    Running,
    Idle,
    Error,
    Ok,
    // Agents.
    Strata,
    ClaudeCode,
    Codex,
    Pi,
    Opencode,
    // Tools.
    ToolCall,
    Edit,
    Run,
    Search,
    // Roles.
    Orchestrator,
    Refiner,
    Developer,
    Tester,
    Deployer,
    // Pipeline stages.
    StageRefine,
    StageImplement,
    StageTest,
    StageDeploy,
    // Panel titles and misc.
    Conversations,
    Chat,
    Agents,
    Settings,
    Folder,
    Enrage,
    Logo,
    Prompt,
    Bar,
    Collapsed,
    Expanded,
    Dot,
    Question,
    Code,
    View,
    Save,
    Open,
    Copy,
    Close,
    Power,
    Warning,
}

impl Icon {
    #[cfg(test)]
    pub const ALL: [Icon; 43] = [
        Icon::Running,
        Icon::Idle,
        Icon::Error,
        Icon::Ok,
        Icon::Strata,
        Icon::ClaudeCode,
        Icon::Codex,
        Icon::Pi,
        Icon::Opencode,
        Icon::ToolCall,
        Icon::Edit,
        Icon::Run,
        Icon::Search,
        Icon::Orchestrator,
        Icon::Refiner,
        Icon::Developer,
        Icon::Tester,
        Icon::Deployer,
        Icon::StageRefine,
        Icon::StageImplement,
        Icon::StageTest,
        Icon::StageDeploy,
        Icon::Conversations,
        Icon::Chat,
        Icon::Agents,
        Icon::Settings,
        Icon::Folder,
        Icon::Enrage,
        Icon::Logo,
        Icon::Prompt,
        Icon::Bar,
        Icon::Collapsed,
        Icon::Expanded,
        Icon::Dot,
        Icon::Question,
        Icon::Code,
        Icon::View,
        Icon::Save,
        Icon::Open,
        Icon::Copy,
        Icon::Close,
        Icon::Power,
        Icon::Warning,
    ];

    /// Unicode glyph (width 1).
    pub fn unicode(self) -> &'static str {
        match self {
            Icon::Running => "●",
            Icon::Idle => "◐",
            Icon::Error => "✖",
            Icon::Ok => "✔",
            Icon::Strata => "◆",
            Icon::ClaudeCode => "✦",
            Icon::Codex => "⌬",
            Icon::Pi => "π",
            Icon::Opencode => "◈",
            Icon::ToolCall => "⚙",
            Icon::Edit => "✎",
            Icon::Run => "▶",
            Icon::Search => "⌕",
            Icon::Orchestrator => "♛",
            Icon::Refiner => "✎",
            Icon::Developer => "⌨",
            Icon::Tester => "✔",
            Icon::Deployer => "➤",
            Icon::StageRefine => "◇",
            Icon::StageImplement => "▣",
            Icon::StageTest => "◎",
            Icon::StageDeploy => "➤",
            Icon::Conversations => "⌂",
            Icon::Chat => "❯",
            Icon::Agents => "⚑",
            Icon::Settings => "⚙",
            Icon::Folder => "▤",
            Icon::Enrage => "ϟ",
            Icon::Logo => "Ѫ",
            Icon::Prompt => "›",
            Icon::Bar => "▌",
            Icon::Collapsed => "▸",
            Icon::Expanded => "▾",
            Icon::Dot => "·",
            Icon::Question => "¿",
            Icon::Code => "≡",
            Icon::View => "◉",
            Icon::Save => "↓",
            Icon::Open => "↗",
            Icon::Copy => "▪",
            Icon::Close => "✕",
            Icon::Power => "⏻",
            Icon::Warning => "⚠",
        }
    }

    /// Plain ASCII fallback.
    pub fn ascii(self) -> &'static str {
        match self {
            Icon::Running => "*",
            Icon::Idle => "~",
            Icon::Error => "x",
            Icon::Ok => "v",
            Icon::Strata => "S",
            Icon::ClaudeCode => "C",
            Icon::Codex => "X",
            Icon::Pi => "P",
            Icon::Opencode => "O",
            Icon::ToolCall => "*",
            Icon::Edit => "~",
            Icon::Run => ">",
            Icon::Search => "?",
            Icon::Orchestrator => "O",
            Icon::Refiner => "R",
            Icon::Developer => "D",
            Icon::Tester => "T",
            Icon::Deployer => ">",
            Icon::StageRefine => "r",
            Icon::StageImplement => "i",
            Icon::StageTest => "t",
            Icon::StageDeploy => "d",
            Icon::Conversations => "#",
            Icon::Chat => ">",
            Icon::Agents => "=",
            Icon::Settings => "*",
            Icon::Folder => "/",
            Icon::Enrage => "!",
            Icon::Logo => "@",
            Icon::Prompt => ">",
            Icon::Bar => "|",
            Icon::Collapsed => ">",
            Icon::Expanded => "v",
            Icon::Dot => ".",
            Icon::Question => "?",
            Icon::Code => "{",
            Icon::View => "o",
            Icon::Save => "d",
            Icon::Open => "^",
            Icon::Copy => "c",
            Icon::Close => "x",
            Icon::Power => "o",
            Icon::Warning => "!",
        }
    }

    /// Glyph for the active mode (`DRAGON_ASCII=1` selects ASCII).
    pub fn glyph(self) -> &'static str {
        if ascii_mode() {
            self.ascii()
        } else {
            self.unicode()
        }
    }
}

/// Icon of an agent identified by its id, name or model string.
pub fn agent_icon(name: &str) -> Icon {
    let lower = name.to_ascii_lowercase();
    if lower.contains("claude") {
        Icon::ClaudeCode
    } else if lower.contains("codex") {
        Icon::Codex
    } else if lower.contains("strata") {
        Icon::Strata
    } else if lower.contains("opencode") {
        Icon::Opencode
    } else if lower == "pi" || lower.starts_with("pi-") || lower.starts_with("pi ") {
        Icon::Pi
    } else {
        Icon::Logo
    }
}

/// Icon of a tool call by tool name (case-insensitive).
pub fn tool_icon(name: &str) -> Icon {
    let lower = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&["edit", "write", "patch"]) {
        Icon::Edit
    } else if has(&["bash", "shell", "run", "exec"]) {
        Icon::Run
    } else if has(&["grep", "glob", "search", "find", "read"]) {
        Icon::Search
    } else {
        Icon::ToolCall
    }
}

/// Shorthand for `icon.glyph()`.
pub fn g(icon: Icon) -> &'static str {
    icon.glyph()
}

/// Direction glyph of an inter-agent message (088): `⇠` for what comes in
/// (an ask), `⇄` for the rest. Two-character ASCII fallback, so it is not an `Icon`.
pub fn peer_glyph(incoming: bool) -> &'static str {
    match (ascii_mode(), incoming) {
        (true, true) => "<-",
        (true, false) => "<>",
        (false, true) => "⇠",
        (false, false) => "⇄",
    }
}

fn env_ascii() -> bool {
    static MODE: OnceLock<bool> = OnceLock::new();
    *MODE.get_or_init(|| ascii_from_env(std::env::var("DRAGON_ASCII").ok().as_deref()))
}

/// `DRAGON_ASCII=1` turns ASCII mode on; any other value keeps Unicode.
pub fn ascii_from_env(value: Option<&str>) -> bool {
    value == Some("1")
}

thread_local! {
    static OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Whether icons render as ASCII. A per-thread override (tests) wins over the env.
pub fn ascii_mode() -> bool {
    OVERRIDE.with(|o| o.get()).unwrap_or_else(env_ascii)
}

/// Runs `f` with ASCII mode forced on or off on this thread.
#[cfg(test)]
pub fn with_ascii<T>(ascii: bool, f: impl FnOnce() -> T) -> T {
    let previous = OVERRIDE.with(|o| o.replace(Some(ascii)));
    let out = f();
    OVERRIDE.with(|o| o.set(previous));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn every_icon_has_ascii_fallback() {
        for icon in Icon::ALL {
            let ascii = icon.ascii();
            assert!(!ascii.is_empty(), "{icon:?}");
            assert!(ascii.is_ascii(), "{icon:?} fallback {ascii:?}");
            assert_eq!(ascii.len(), 1, "{icon:?}");
        }
    }

    #[test]
    fn every_unicode_icon_is_width_one() {
        for icon in Icon::ALL {
            assert_eq!(icon.unicode().width(), 1, "{icon:?}");
            assert_eq!(icon.unicode().chars().count(), 1, "{icon:?}");
            assert!(!icon.unicode().is_ascii(), "{icon:?}");
        }
    }

    #[test]
    fn logo_is_width_one_with_ascii_fallback() {
        assert_eq!(Icon::Logo.unicode().width(), 1);
        assert_ne!(Icon::Logo.unicode(), "♨");
        assert_eq!(Icon::Logo.ascii(), "@");
        with_ascii(true, || assert_eq!(g(Icon::Logo), "@"));
    }

    #[test]
    fn app_icon_is_a_valid_ico_with_four_sizes() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/dragon.ico"))
            .expect("assets/dragon.ico");
        assert_eq!(&bytes[..4], &[0, 0, 1, 0]);
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 4);
        let sizes: Vec<u8> = (0..4).map(|n| bytes[6 + n * 16]).collect();
        assert_eq!(sizes, [16, 32, 48, 0], "0 means 256");
    }

    #[test]
    fn agent_icon_matches_known_agents() {
        assert_eq!(agent_icon("claude-sonnet"), Icon::ClaudeCode);
        assert_eq!(agent_icon("codex-1"), Icon::Codex);
        assert_eq!(agent_icon("strata"), Icon::Strata);
        assert_eq!(agent_icon("opencode"), Icon::Opencode);
        assert_eq!(agent_icon("pi"), Icon::Pi);
        assert_eq!(agent_icon("otro"), Icon::Logo);
    }

    #[test]
    fn tool_icon_matches_tool_names() {
        assert_eq!(tool_icon("Edit"), Icon::Edit);
        assert_eq!(tool_icon("Bash"), Icon::Run);
        assert_eq!(tool_icon("Grep"), Icon::Search);
        assert_eq!(tool_icon("tool-t1"), Icon::ToolCall);
    }

    #[test]
    fn env_value_selects_ascii() {
        assert!(ascii_from_env(Some("1")));
        assert!(!ascii_from_env(Some("0")));
        assert!(!ascii_from_env(None));
    }

    #[test]
    fn override_switches_glyphs() {
        with_ascii(true, || assert_eq!(g(Icon::Running), "*"));
        with_ascii(false, || assert_eq!(g(Icon::Running), "●"));
    }
}
