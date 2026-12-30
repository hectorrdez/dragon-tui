//! Commands the TUI runs itself when the chat box holds exactly `/name`. They
//! are never sent to the agent, stored or queued. Add one by adding a row to
//! `COMMANDS` and an arm to `CommandAction`.

use crate::skills::MenuRow;

/// What a command does. Handled by `App::run_command`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAction {
    /// Opens the new-conversation dialog (same as Ctrl+N).
    NewConversation,
    /// Starts the agent of the active conversation without its earlier context (091).
    ClearContext,
}

/// One TUI command: typed as `/name`, listed in the `/` menu with `description`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
    pub action: CommandAction,
}

/// Every command the TUI handles, in menu order.
pub const COMMANDS: &[Command] = &[
    Command {
        name: "new",
        description: "Nueva conversacion (como Ctrl+N)",
        action: CommandAction::NewConversation,
    },
    Command {
        name: "clear",
        description: "Limpia el contexto del agente (el historial se queda)",
        action: CommandAction::ClearContext,
    },
];

/// Tag shown on command rows in the `/` menu, next to the skill origins.
pub const MENU_TAG: &str = "tui";

/// The action of the command typed exactly as `text` (`/name`, spaces around
/// ignored). `None` for anything else: `/new x`, `/newfoo`, plain text.
pub fn exact(text: &str) -> Option<CommandAction> {
    let name = text.trim().strip_prefix('/')?;
    COMMANDS
        .iter()
        .find(|command| command.name == name)
        .map(|command| command.action)
}

/// Whether a command is called `name`. Skills with such a name are hidden from
/// the menu, so the command wins the name.
pub fn is_command_name(name: &str) -> bool {
    COMMANDS.iter().any(|command| command.name == name)
}

/// Menu rows of the commands whose name or description contains `query`
/// (case-insensitive), in `COMMANDS` order.
pub fn menu_rows(query: &str) -> Vec<MenuRow> {
    let q = query.to_lowercase();
    COMMANDS
        .iter()
        .filter(|command| {
            command.name.to_lowercase().contains(&q)
                || command.description.to_lowercase().contains(&q)
        })
        .map(|command| MenuRow {
            label: format!("/{}", command.name),
            insert: format!("/{} ", command.name),
            detail: command.description.to_string(),
            tag: MENU_TAG.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_matches_only_the_bare_command() {
        assert_eq!(exact("/new"), Some(CommandAction::NewConversation));
        assert_eq!(exact("  /new \n"), Some(CommandAction::NewConversation));
        assert_eq!(exact("/new x"), None);
        assert_eq!(exact("/newfoo"), None);
        assert_eq!(exact("new"), None);
        assert_eq!(exact("hola /new"), None);
        assert_eq!(exact("/"), None);
    }

    #[test]
    fn clear_is_a_command_and_listed_in_the_menu() {
        assert_eq!(exact("/clear"), Some(CommandAction::ClearContext));
        assert_eq!(exact("/clear x"), None);
        assert!(is_command_name("clear"));
        let rows = menu_rows("cl");
        assert!(rows.iter().any(|row| row.label == "/clear"));
        assert!(menu_rows("").iter().any(|row| row.label == "/clear"));
    }

    #[test]
    fn menu_rows_filter_by_query() {
        let rows = menu_rows("ne");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "/new");
        assert_eq!(rows[0].insert, "/new ");
        assert_eq!(rows[0].tag, MENU_TAG);
        assert_eq!(menu_rows("").len(), COMMANDS.len());
        assert!(menu_rows("zzz").is_empty());
    }
}
