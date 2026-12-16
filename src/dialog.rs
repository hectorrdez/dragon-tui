//! "Nueva conversacion" modal: picks agent, model, working directory and
//! title, then produces the `SessionMeta` for the new session.

use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::session::store::SessionMeta;
use crate::theme::{self, SELECTED_BAR};

/// Title used when the user leaves the title field empty.
pub const DEFAULT_TITLE: &str = "Nueva conversacion";

const DIALOG_TITLE: &str = " Nueva conversacion ";
const DIALOG_WIDTH: u16 = 64;
const DIALOG_HEIGHT: u16 = 16;

/// Agents that can host a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Strata,
    ClaudeCode,
    Codex,
    Pi,
    Opencode,
}

impl AgentKind {
    pub const ALL: [AgentKind; 5] = [
        AgentKind::Strata,
        AgentKind::ClaudeCode,
        AgentKind::Codex,
        AgentKind::Pi,
        AgentKind::Opencode,
    ];

    /// Name shown in the agent list.
    pub fn label(self) -> &'static str {
        match self {
            AgentKind::Strata => "Strata",
            AgentKind::ClaudeCode => "Claude Code",
            AgentKind::Codex => "Codex",
            AgentKind::Pi => "Pi",
            AgentKind::Opencode => "Opencode",
        }
    }

    /// Identifier stored in `SessionMeta::agent`.
    pub fn id(self) -> &'static str {
        match self {
            AgentKind::Strata => "strata",
            AgentKind::ClaudeCode => "claude-code",
            AgentKind::Codex => "codex",
            AgentKind::Pi => "pi",
            AgentKind::Opencode => "opencode",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|a| *a == self).unwrap_or(0)
    }

    fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// Focusable elements of the dialog, in Tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Agent,
    Model,
    Cwd,
    Title,
    Create,
    Cancel,
}

impl Field {
    const ORDER: [Field; 6] = [
        Field::Agent,
        Field::Model,
        Field::Cwd,
        Field::Title,
        Field::Create,
        Field::Cancel,
    ];

    fn index(self) -> usize {
        Self::ORDER.iter().position(|f| *f == self).unwrap_or(0)
    }

    fn next(self) -> Self {
        Self::ORDER[(self.index() + 1) % Self::ORDER.len()]
    }

    fn prev(self) -> Self {
        Self::ORDER[(self.index() + Self::ORDER.len() - 1) % Self::ORDER.len()]
    }
}

/// Outcome of a key press inside the dialog.
#[derive(Debug, Clone, PartialEq)]
pub enum DialogResult {
    /// Dialog stays open.
    Pending,
    /// User confirmed; the new session's metadata.
    Create(SessionMeta),
    /// User dismissed the dialog.
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewConversationDialog {
    pub agent: AgentKind,
    pub model: String,
    pub cwd: String,
    pub title: String,
    pub field: Field,
}

impl NewConversationDialog {
    /// Dialog with the first agent, an empty model and title, and the
    /// current directory as working directory.
    pub fn new() -> Self {
        let cwd = std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| ".".into());
        Self {
            agent: AgentKind::Strata,
            model: String::new(),
            cwd,
            title: String::new(),
            field: Field::Agent,
        }
    }

    /// Text buffer of the focused field, if that field is a text field.
    fn text_mut(&mut self) -> Option<&mut String> {
        match self.field {
            Field::Model => Some(&mut self.model),
            Field::Cwd => Some(&mut self.cwd),
            Field::Title => Some(&mut self.title),
            Field::Agent | Field::Create | Field::Cancel => None,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult {
        let ctrl_or_alt = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => return DialogResult::Cancel,
            KeyCode::Tab => self.field = self.field.next(),
            KeyCode::BackTab => self.field = self.field.prev(),
            KeyCode::Up => self.agent = self.agent.prev(),
            KeyCode::Down => self.agent = self.agent.next(),
            KeyCode::Enter => match self.field {
                Field::Create => return DialogResult::Create(self.build_meta()),
                Field::Cancel => return DialogResult::Cancel,
                _ => self.field = self.field.next(),
            },
            KeyCode::Backspace => {
                if let Some(text) = self.text_mut() {
                    text.pop();
                }
            }
            KeyCode::Char(c) if !ctrl_or_alt => {
                if let Some(text) = self.text_mut() {
                    text.push(c);
                }
            }
            _ => {}
        }
        DialogResult::Pending
    }

    /// Session metadata from the current values. Blank title becomes
    /// `DEFAULT_TITLE`; model and cwd are trimmed.
    pub fn build_meta(&self) -> SessionMeta {
        let title = self.title.trim();
        SessionMeta {
            id: new_session_id(),
            title: if title.is_empty() {
                DEFAULT_TITLE.into()
            } else {
                title.into()
            },
            agent: self.agent.id().into(),
            model: self.model.trim().into(),
            cwd: self.cwd.trim().into(),
            created_at: unix_secs(),
        }
    }
}

impl Default for NewConversationDialog {
    fn default() -> Self {
        Self::new()
    }
}

fn unix_now() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn unix_secs() -> u64 {
    unix_now().as_secs()
}

/// Id derived from the current time with nanosecond resolution.
fn new_session_id() -> String {
    unix_now().as_nanos().to_string()
}

/// Centered popup inside `area`, clamped to its size.
fn popup_area(area: Rect) -> Rect {
    let width = area.width.min(DIALOG_WIDTH);
    let height = area.height.min(DIALOG_HEIGHT);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

fn label_style(focused: bool) -> Style {
    if focused {
        Style::new().fg(theme::ACCENT)
    } else {
        Style::new().fg(theme::TEXT_SECONDARY)
    }
}

fn text_line(label: &'static str, value: &str, focused: bool) -> Line<'static> {
    let cursor = if focused { "_" } else { "" };
    Line::from(vec![
        Span::styled(format!("{label}: "), label_style(focused)),
        Span::styled(format!("{value}{cursor}"), Style::new().fg(theme::TEXT)),
    ])
}

/// Draws the modal centered over `area`. Call after the main layout.
pub fn render(frame: &mut Frame, area: Rect, dialog: &NewConversationDialog) {
    let popup = popup_area(area);
    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line> = vec![Line::styled(
        "Agente",
        label_style(dialog.field == Field::Agent),
    )];
    for agent in AgentKind::ALL {
        if agent == dialog.agent {
            lines.push(Line::styled(
                format!("{SELECTED_BAR} {}", agent.label()),
                theme::selected_row_style(),
            ));
        } else {
            lines.push(Line::styled(
                format!("  {}", agent.label()),
                Style::new().fg(theme::TEXT),
            ));
        }
    }
    lines.push(Line::default());
    let focus = dialog.field;
    lines.push(text_line("Modelo", &dialog.model, focus == Field::Model));
    lines.push(text_line(
        "Directorio de trabajo",
        &dialog.cwd,
        focus == Field::Cwd,
    ));
    lines.push(text_line("Titulo", &dialog.title, focus == Field::Title));
    lines.push(Line::default());

    let button = |label: &'static str, field: Field| {
        if focus == field {
            Span::styled(label, theme::selected_row_style())
        } else {
            Span::styled(label, Style::new().fg(theme::TEXT))
        }
    };
    lines.push(Line::from(vec![
        button("[Crear]", Field::Create),
        Span::raw("  "),
        button("[Cancelar]", Field::Cancel),
    ]));

    frame.render_widget(
        Paragraph::new(lines).block(theme::panel_block(DIALOG_TITLE, true)),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn type_str(dialog: &mut NewConversationDialog, text: &str) {
        for c in text.chars() {
            dialog.handle_key(key(KeyCode::Char(c)));
        }
    }

    fn dialog_with_cwd() -> NewConversationDialog {
        NewConversationDialog {
            cwd: "C:/base".into(),
            ..NewConversationDialog::new()
        }
    }

    fn render_buffer(dialog: &NewConversationDialog) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, dialog);
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    #[test]
    fn starts_on_agent_field_with_first_agent() {
        let dialog = NewConversationDialog::new();
        assert_eq!(dialog.field, Field::Agent);
        assert_eq!(dialog.agent, AgentKind::Strata);
        assert!(dialog.model.is_empty());
        assert!(dialog.title.is_empty());
    }

    #[test]
    fn tab_cycles_fields_forward_and_wraps() {
        let mut dialog = dialog_with_cwd();
        let expected = [
            Field::Model,
            Field::Cwd,
            Field::Title,
            Field::Create,
            Field::Cancel,
            Field::Agent,
        ];
        for field in expected {
            dialog.handle_key(key(KeyCode::Tab));
            assert_eq!(dialog.field, field);
        }
    }

    #[test]
    fn backtab_cycles_fields_backward_and_wraps() {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::BackTab));
        assert_eq!(dialog.field, Field::Cancel);
        dialog.handle_key(key(KeyCode::BackTab));
        assert_eq!(dialog.field, Field::Create);
    }

    #[test]
    fn up_and_down_change_agent_with_wrap() {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::Down));
        assert_eq!(dialog.agent, AgentKind::ClaudeCode);
        dialog.handle_key(key(KeyCode::Up));
        dialog.handle_key(key(KeyCode::Up));
        assert_eq!(
            dialog.agent,
            AgentKind::Opencode,
            "Up wraps to the last agent"
        );
        dialog.handle_key(key(KeyCode::Down));
        assert_eq!(
            dialog.agent,
            AgentKind::Strata,
            "Down wraps to the first agent"
        );
    }

    #[test]
    fn typing_edits_focused_text_field_only() {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::Tab)); // Model
        type_str(&mut dialog, "coder-x");
        dialog.handle_key(key(KeyCode::Backspace));
        assert_eq!(dialog.model, "coder-");

        dialog.handle_key(key(KeyCode::Tab)); // Cwd
        dialog.handle_key(key(KeyCode::Backspace));
        dialog.handle_key(key(KeyCode::Backspace));
        assert_eq!(dialog.cwd, "C:/ba");

        dialog.handle_key(key(KeyCode::Tab)); // Title
        type_str(&mut dialog, "hola");
        assert_eq!(dialog.title, "hola");
        assert_eq!(dialog.model, "coder-", "other fields untouched");
    }

    #[test]
    fn chars_on_agent_field_do_not_edit_anything() {
        let mut dialog = dialog_with_cwd();
        type_str(&mut dialog, "abc");
        assert_eq!(dialog.agent, AgentKind::Strata);
        assert!(dialog.model.is_empty());
        assert!(dialog.title.is_empty());
    }

    #[test]
    fn ctrl_chars_are_not_inserted() {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::Tab));
        dialog.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert!(dialog.model.is_empty());
    }

    #[test]
    fn enter_on_text_field_advances_focus() {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::Enter));
        assert_eq!(dialog.field, Field::Model);
    }

    #[test]
    fn enter_on_create_returns_meta_with_chosen_values() {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::Down)); // ClaudeCode
        dialog.handle_key(key(KeyCode::Tab)); // Model
        type_str(&mut dialog, " sonnet ");
        dialog.handle_key(key(KeyCode::Tab)); // Cwd
        for _ in 0.."C:/base".len() {
            dialog.handle_key(key(KeyCode::Backspace));
        }
        type_str(&mut dialog, "D:/work");
        dialog.handle_key(key(KeyCode::Tab)); // Title
        type_str(&mut dialog, "Refactor");
        dialog.handle_key(key(KeyCode::Tab)); // Create

        match dialog.handle_key(key(KeyCode::Enter)) {
            DialogResult::Create(meta) => {
                assert_eq!(meta.agent, "claude-code");
                assert_eq!(meta.model, "sonnet");
                assert_eq!(meta.cwd, "D:/work");
                assert_eq!(meta.title, "Refactor");
                assert!(!meta.id.is_empty());
                assert!(meta.created_at > 0);
            }
            other => panic!("expected Create, got {other:?}"),
        }
    }

    #[test]
    fn empty_title_falls_back_to_default() {
        let mut dialog = dialog_with_cwd();
        dialog.title = "   ".into();
        assert_eq!(dialog.build_meta().title, DEFAULT_TITLE);
    }

    #[test]
    fn enter_on_cancel_and_esc_return_cancel() {
        let mut dialog = dialog_with_cwd();
        dialog.field = Field::Cancel;
        assert_eq!(dialog.handle_key(key(KeyCode::Enter)), DialogResult::Cancel);

        let mut dialog = dialog_with_cwd();
        assert_eq!(dialog.handle_key(key(KeyCode::Esc)), DialogResult::Cancel);
    }

    #[test]
    fn other_keys_keep_dialog_open() {
        let mut dialog = dialog_with_cwd();
        assert_eq!(dialog.handle_key(key(KeyCode::Tab)), DialogResult::Pending);
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('x'))),
            DialogResult::Pending
        );
    }

    #[test]
    fn modal_renders_all_labels() {
        let text = buffer_text(&render_buffer(&NewConversationDialog::new()));
        for label in [
            "Nueva conversacion",
            "Agente",
            "Strata",
            "Claude Code",
            "Codex",
            "Pi",
            "Opencode",
            "Modelo",
            "Directorio de trabajo",
            "Titulo",
            "[Crear]",
            "[Cancelar]",
        ] {
            assert!(text.contains(label), "missing {label:?}");
        }
    }

    #[test]
    fn modal_shows_typed_values() {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::Tab));
        type_str(&mut dialog, "gyro");
        let text = buffer_text(&render_buffer(&dialog));
        assert!(text.contains("gyro"));
        assert!(text.contains("C:/base"));
    }

    #[test]
    fn popup_is_centered_and_clamped() {
        let area = Rect::new(0, 0, 80, 24);
        let popup = popup_area(area);
        assert_eq!(popup.width, DIALOG_WIDTH);
        assert_eq!(popup.height, DIALOG_HEIGHT);
        assert_eq!(popup.x, (80 - DIALOG_WIDTH) / 2);

        let tiny = popup_area(Rect::new(0, 0, 20, 5));
        assert_eq!((tiny.width, tiny.height), (20, 5));
    }
}
