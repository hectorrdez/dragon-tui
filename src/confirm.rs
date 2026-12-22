//! Yes/No confirmation modal for destructive actions (delete a conversation or
//! an agent). The default answer is No.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Clear;

use crate::icons::Icon;
use crate::theme;
use crate::wrap;

const POPUP_WIDTH: u16 = 52;
pub const KEY_HINTS: &str = " s Si   n No   Izq/Der elegir   Enter confirmar   Esc cancelar";

/// What a confirmed modal does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    DeleteConversation(String),
    DeleteAgent(String),
    /// Empties the message queue of that chat (feature 072).
    ClearQueue(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmResult {
    Pending,
    Yes,
    No,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmModal {
    pub action: ConfirmAction,
    pub title: String,
    pub message: String,
    /// Highlighted button. Starts on No.
    pub yes_selected: bool,
}

impl ConfirmModal {
    pub fn new(action: ConfirmAction, title: &str, message: &str) -> Self {
        Self {
            action,
            title: title.to_string(),
            message: message.to_string(),
            yes_selected: false,
        }
    }

    /// Every key is consumed while the modal is open.
    pub fn handle_key(&mut self, key: KeyEvent) -> ConfirmResult {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return ConfirmResult::Pending;
        }
        match key.code {
            KeyCode::Char('s' | 'S' | 'y' | 'Y') => ConfirmResult::Yes,
            KeyCode::Char('n' | 'N') | KeyCode::Esc => ConfirmResult::No,
            KeyCode::Enter if self.yes_selected => ConfirmResult::Yes,
            KeyCode::Enter => ConfirmResult::No,
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Char('h' | 'l') => {
                self.yes_selected = !self.yes_selected;
                ConfirmResult::Pending
            }
            _ => ConfirmResult::Pending,
        }
    }
}

fn popup_area(area: Rect, height: u16) -> Rect {
    let width = area.width.min(POPUP_WIDTH);
    let height = area.height.min(height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

pub fn render(frame: &mut Frame, area: Rect, modal: &ConfirmModal) {
    // Width the body text really gets: the popup minus the panel borders and padding.
    let popup_width = area.width.min(POPUP_WIDTH);
    let text_width = theme::panel_block(Line::default(), true)
        .inner(Rect::new(0, 0, popup_width, 0))
        .width;

    let button = |label: &str, selected: bool| {
        let text = format!("[ {label} ]");
        if selected {
            Span::styled(text, theme::selected_row_style())
        } else {
            Span::styled(text, Style::new().fg(theme::TEXT_SECONDARY))
        }
    };
    let mut lines: Vec<Line> = modal
        .message
        .split('\n')
        .map(|l| Line::styled(l.to_string(), Style::new().fg(theme::TEXT)))
        .collect();
    lines.push(Line::default());
    lines.push(Line::from(vec![
        button("Si", modal.yes_selected),
        Span::raw("  "),
        button("No", !modal.yes_selected),
    ]));
    lines.push(Line::styled(
        "s Si   n/Esc No   Enter confirmar",
        theme::dim().add_modifier(Modifier::ITALIC),
    ));
    // Height from the same paragraph that is drawn (feature 056), plus the two borders.
    let body = wrap::paragraph(lines);
    let height = 2 + u16::try_from(body.line_count(text_width)).unwrap_or(u16::MAX);
    let popup = popup_area(area, height);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        body.block(theme::panel_block(
            theme::panel_title(Icon::Close, &modal.title, None, true),
            true,
        )),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn modal() -> ConfirmModal {
        ConfirmModal::new(
            ConfirmAction::DeleteConversation("s1".into()),
            "Eliminar",
            "Borrar la conversacion?",
        )
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    #[test]
    fn default_is_no_so_enter_cancels() {
        let mut m = modal();
        assert!(!m.yes_selected);
        assert_eq!(m.handle_key(key(KeyCode::Enter)), ConfirmResult::No);
    }

    #[test]
    fn toggle_then_enter_confirms() {
        let mut m = modal();
        assert_eq!(m.handle_key(key(KeyCode::Right)), ConfirmResult::Pending);
        assert!(m.yes_selected);
        assert_eq!(m.handle_key(key(KeyCode::Enter)), ConfirmResult::Yes);
    }

    #[test]
    fn letters_and_esc_answer_directly() {
        assert_eq!(
            modal().handle_key(key(KeyCode::Char('s'))),
            ConfirmResult::Yes
        );
        assert_eq!(
            modal().handle_key(key(KeyCode::Char('y'))),
            ConfirmResult::Yes
        );
        assert_eq!(
            modal().handle_key(key(KeyCode::Char('n'))),
            ConfirmResult::No
        );
        assert_eq!(modal().handle_key(key(KeyCode::Esc)), ConfirmResult::No);
        assert_eq!(
            modal().handle_key(key(KeyCode::Char('z'))),
            ConfirmResult::Pending
        );
    }

    #[test]
    fn render_shows_message_buttons_and_hint() {
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|f| render(f, f.area(), &modal())).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("Borrar la conversacion?"));
        assert!(text.contains("[ Si ]"));
        assert!(text.contains("[ No ]"));
        assert!(text.contains("Esc No"));
    }
}
