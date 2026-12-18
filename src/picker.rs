//! Dropdown-style picker for the structured questions an agent asks
//! (`AgentEvent::Question`). Keyboard driven, Claude Code style.
//!
//! Limitation: `claude -p` (headless) cannot receive the `tool_result` of the
//! `AskUserQuestion` tool in the middle of a turn, so the answer travels as the
//! NEXT user message, formatted as `<header>: <chosen labels>` (one line per
//! question, in order). Esc cancels the whole picker and sends nothing.

use std::collections::VecDeque;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Clear;

use crate::agent::event::{AgentEvent, QuestionOption};
use crate::icons::{self, Icon};
use crate::theme;
use crate::wrap;

pub const OTRO_LABEL: &str = "Otro…";
const POPUP_WIDTH: u16 = 64;
const FOOTER_SINGLE: &str = "↑↓/jk mover · Enter elegir · 1-9 atajo · Esc cancelar";
const FOOTER_MULTI: &str = "↑↓/jk mover · Espacio marcar · Enter confirmar · Esc cancelar";
const FOOTER_TEXT: &str = "Escribe tu respuesta · Enter aceptar · Esc volver";

/// One pending question.
#[derive(Debug, Clone, PartialEq)]
pub struct PickerQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

impl PickerQuestion {
    /// `Some` for `AgentEvent::Question`, `None` for any other event.
    pub fn from_event(event: &AgentEvent) -> Option<Self> {
        match event {
            AgentEvent::Question {
                id,
                header,
                question,
                options,
                multi_select,
            } => Some(Self {
                id: id.clone(),
                header: header.clone(),
                question: question.clone(),
                options: options.clone(),
                multi_select: *multi_select,
            }),
            _ => None,
        }
    }

    fn label(&self) -> &str {
        if self.header.is_empty() {
            &self.question
        } else {
            &self.header
        }
    }
}

/// Outcome of one key press.
#[derive(Debug, Clone, PartialEq)]
pub enum PickerResult {
    Pending,
    /// Esc on the list: nothing is sent.
    Cancel,
    /// Every queued question was answered: the message to send to the agent.
    Answer(String),
}

/// State of the questions of one session. The front of the queue is on screen.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Picker {
    queue: VecDeque<PickerQuestion>,
    /// Focused row; `options.len()` is the "Otro…" row.
    pub selected: usize,
    /// Multi-select marks, one per option.
    pub marks: Vec<bool>,
    /// Free text of "Otro…".
    pub other: String,
    /// True while typing the free text.
    pub typing: bool,
    /// Answers of the questions already resolved, in order.
    answers: Vec<String>,
}

impl Picker {
    pub fn push(&mut self, question: PickerQuestion) {
        if self.queue.is_empty() {
            self.reset_for(&question);
        }
        self.queue.push_back(question);
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Questions still to answer, including the one on screen.
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    pub fn current(&self) -> Option<&PickerQuestion> {
        self.queue.front()
    }

    fn reset_for(&mut self, question: &PickerQuestion) {
        self.selected = 0;
        self.marks = vec![false; question.options.len()];
        self.other.clear();
        self.typing = false;
    }

    fn rows(&self) -> usize {
        self.current().map_or(0, |q| q.options.len() + 1)
    }

    fn other_row(&self) -> usize {
        self.rows().saturating_sub(1)
    }

    fn mv(&mut self, down: bool) {
        let rows = self.rows();
        if rows == 0 {
            return;
        }
        self.selected = if down {
            (self.selected + 1) % rows
        } else {
            (self.selected + rows - 1) % rows
        };
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PickerResult {
        if self.current().is_none() {
            return PickerResult::Cancel;
        }
        if self.typing {
            return self.on_text_key(key);
        }
        match key.code {
            KeyCode::Esc => PickerResult::Cancel,
            KeyCode::Up | KeyCode::Char('k') => {
                self.mv(false);
                PickerResult::Pending
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.mv(true);
                PickerResult::Pending
            }
            KeyCode::Char(' ') => {
                if self.multi() {
                    self.toggle(self.selected);
                }
                PickerResult::Pending
            }
            KeyCode::Char(c @ '1'..='9') => {
                let index = c as usize - '1' as usize;
                if index >= self.rows() {
                    return PickerResult::Pending;
                }
                self.selected = index;
                if self.multi() {
                    self.toggle(index);
                    PickerResult::Pending
                } else {
                    self.confirm()
                }
            }
            KeyCode::Enter => self.confirm(),
            _ => PickerResult::Pending,
        }
    }

    fn multi(&self) -> bool {
        self.current().is_some_and(|q| q.multi_select)
    }

    /// Marks an option; on the "Otro…" row it opens the text input instead.
    fn toggle(&mut self, row: usize) {
        if row == self.other_row() {
            self.typing = true;
        } else if let Some(mark) = self.marks.get_mut(row) {
            *mark = !*mark;
        }
    }

    /// Pasted text goes to the free-text answer while it is being typed (feature 070).
    pub fn paste(&mut self, text: &str) -> bool {
        self.typing && crate::text_input::paste_line(&mut self.other, text)
    }

    fn on_text_key(&mut self, key: KeyEvent) -> PickerResult {
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                PickerResult::Pending
            }
            KeyCode::Backspace => {
                self.other.pop();
                PickerResult::Pending
            }
            KeyCode::Enter => {
                if self.other.trim().is_empty() {
                    return PickerResult::Pending;
                }
                self.typing = false;
                if self.multi() {
                    PickerResult::Pending
                } else {
                    self.finish_current()
                }
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.other.push(c);
                PickerResult::Pending
            }
            _ => PickerResult::Pending,
        }
    }

    /// Enter (or a number shortcut) on the focused row.
    fn confirm(&mut self) -> PickerResult {
        let other_row = self.other_row();
        if !self.multi() {
            if self.selected == other_row {
                self.typing = true;
                return PickerResult::Pending;
            }
            return self.finish_current();
        }
        // Multi: Enter on "Otro…" without text opens the input first.
        if self.selected == other_row && self.other.trim().is_empty() {
            self.typing = true;
            return PickerResult::Pending;
        }
        // Nothing marked: the focused option counts as the choice.
        let any = self.marks.iter().any(|m| *m) || !self.other.trim().is_empty();
        if !any && let Some(mark) = self.marks.get_mut(self.selected) {
            *mark = true;
        }
        self.finish_current()
    }

    /// Resolves the question on screen and moves to the next one.
    fn finish_current(&mut self) -> PickerResult {
        let Some(question) = self.queue.pop_front() else {
            return PickerResult::Cancel;
        };
        let mut labels: Vec<String> = Vec::new();
        if question.multi_select {
            for (i, option) in question.options.iter().enumerate() {
                if self.marks.get(i).copied().unwrap_or(false) {
                    labels.push(option.label.clone());
                }
            }
        } else if let Some(option) = question.options.get(self.selected) {
            labels.push(option.label.clone());
        }
        let typed = self.other.trim();
        if !typed.is_empty() && (question.multi_select || self.selected >= question.options.len()) {
            labels.push(typed.to_string());
        }
        self.answers
            .push(format!("{}: {}", question.label(), labels.join(", ")));
        match self.queue.front().cloned() {
            Some(next) => {
                self.reset_for(&next);
                PickerResult::Pending
            }
            None => PickerResult::Answer(std::mem::take(&mut self.answers).join("\n")),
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

/// Draws the question on screen, centered over `area`. No-op without a question.
pub fn render(frame: &mut Frame, area: Rect, picker: &Picker) {
    let Some(question) = picker.current() else {
        return;
    };
    // Width the body text really gets: the popup minus the panel borders and padding.
    let popup_width = area.width.min(POPUP_WIDTH);
    let text_width = theme::panel_block(Line::default(), true)
        .inner(Rect::new(0, 0, popup_width, 0))
        .width;
    let focused_desc = question
        .options
        .get(picker.selected)
        .map_or("", |o| o.description.as_str());
    let footer = if picker.typing {
        FOOTER_TEXT
    } else if question.multi_select {
        FOOTER_MULTI
    } else {
        FOOTER_SINGLE
    };

    let mut lines: Vec<Line> = vec![
        Line::styled(question.question.clone(), Style::new().fg(theme::TEXT)),
        Line::default(),
    ];
    let cursor = if picker.typing { "_" } else { "" };
    for row in 0..picker.rows() {
        let selected = row == picker.selected;
        let other = row == question.options.len();
        let mark = if !question.multi_select {
            String::new()
        } else {
            let on = if other {
                !picker.other.trim().is_empty()
            } else {
                picker.marks.get(row).copied().unwrap_or(false)
            };
            if on { "[x] ".into() } else { "[ ] ".into() }
        };
        let label = if other {
            if picker.other.is_empty() && !picker.typing {
                OTRO_LABEL.to_string()
            } else {
                format!("{OTRO_LABEL} {}{cursor}", picker.other)
            }
        } else {
            question.options[row].label.clone()
        };
        let number = if row < 9 {
            format!("{}. ", row + 1)
        } else {
            "   ".into()
        };
        let marker = if selected {
            icons::g(Icon::Collapsed)
        } else {
            " "
        };
        let text = format!("{marker} {number}{mark}{label}");
        lines.push(if selected {
            Line::styled(text, theme::selected_row_style())
        } else {
            Line::styled(text, Style::new().fg(theme::TEXT_SECONDARY))
        });
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        focused_desc.to_string(),
        theme::dim().add_modifier(Modifier::ITALIC),
    )));
    lines.push(Line::default());
    lines.push(Line::styled(footer, theme::dim()));

    // Height from the same paragraph that is drawn (feature 056), plus the two borders.
    let body = wrap::paragraph(lines);
    let height = 2 + u16::try_from(body.line_count(text_width)).unwrap_or(u16::MAX);
    let popup = popup_area(area, height);

    let title = if question.header.is_empty() {
        "Pregunta"
    } else {
        question.header.as_str()
    };
    let count = (picker.pending() > 1).then(|| picker.pending());
    frame.render_widget(Clear, popup);
    frame.render_widget(
        body.block(theme::panel_block(
            theme::panel_title(Icon::Question, title, count, true),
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

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn opt(label: &str) -> QuestionOption {
        QuestionOption {
            label: label.into(),
            description: format!("desc {label}"),
        }
    }

    fn question(multi: bool) -> PickerQuestion {
        PickerQuestion {
            id: "q-0".into(),
            header: "Base".into(),
            question: "Que base de datos?".into(),
            options: vec![opt("PG"), opt("SQLite"), opt("Mongo")],
            multi_select: multi,
        }
    }

    fn picker(multi: bool) -> Picker {
        let mut p = Picker::default();
        p.push(question(multi));
        p
    }

    fn type_str(p: &mut Picker, text: &str) {
        for c in text.chars() {
            p.handle_key(key(KeyCode::Char(c)));
        }
    }

    #[test]
    fn navigation_wraps_with_arrows_and_jk() {
        let mut p = picker(false);
        p.handle_key(key(KeyCode::Down));
        p.handle_key(key(KeyCode::Char('j')));
        assert_eq!(p.selected, 2);
        p.handle_key(key(KeyCode::Down)); // Otro
        p.handle_key(key(KeyCode::Down)); // wraps
        assert_eq!(p.selected, 0);
        p.handle_key(key(KeyCode::Up));
        assert_eq!(p.selected, 3);
        p.handle_key(key(KeyCode::Char('k')));
        assert_eq!(p.selected, 2);
    }

    #[test]
    fn enter_selects_focused_option() {
        let mut p = picker(false);
        p.handle_key(key(KeyCode::Down));
        assert_eq!(
            p.handle_key(key(KeyCode::Enter)),
            PickerResult::Answer("Base: SQLite".into())
        );
        assert!(p.is_empty());
    }

    #[test]
    fn number_shortcut_selects_directly() {
        let mut p = picker(false);
        assert_eq!(
            p.handle_key(key(KeyCode::Char('3'))),
            PickerResult::Answer("Base: Mongo".into())
        );
    }

    #[test]
    fn number_out_of_range_is_ignored() {
        let mut p = picker(false);
        assert_eq!(p.handle_key(key(KeyCode::Char('9'))), PickerResult::Pending);
        assert!(!p.is_empty());
    }

    #[test]
    fn esc_cancels() {
        let mut p = picker(false);
        assert_eq!(p.handle_key(key(KeyCode::Esc)), PickerResult::Cancel);
    }

    #[test]
    fn multi_marks_with_space_and_numbers_then_enter_confirms() {
        let mut p = picker(true);
        p.handle_key(key(KeyCode::Char(' '))); // PG
        p.handle_key(key(KeyCode::Char('3'))); // Mongo
        assert_eq!(p.marks, vec![true, false, true]);
        p.handle_key(key(KeyCode::Char(' '))); // unmark PG? focus moved to Mongo
        assert_eq!(p.marks, vec![true, false, false]);
        p.handle_key(key(KeyCode::Up));
        p.handle_key(key(KeyCode::Up)); // PG
        p.handle_key(key(KeyCode::Char(' ')));
        p.handle_key(key(KeyCode::Down));
        p.handle_key(key(KeyCode::Char(' '))); // SQLite
        assert_eq!(
            p.handle_key(key(KeyCode::Enter)),
            PickerResult::Answer("Base: SQLite".into())
        );
    }

    #[test]
    fn multi_enter_without_marks_takes_focused_option() {
        let mut p = picker(true);
        p.handle_key(key(KeyCode::Down));
        assert_eq!(
            p.handle_key(key(KeyCode::Enter)),
            PickerResult::Answer("Base: SQLite".into())
        );
    }

    #[test]
    fn otro_opens_text_and_answers_with_typed_text() {
        let mut p = picker(false);
        p.handle_key(key(KeyCode::Char('4'))); // Otro row
        assert!(p.typing);
        // j/k/digits are text while typing
        type_str(&mut p, "k9 mia");
        assert_eq!(p.other, "k9 mia");
        p.handle_key(key(KeyCode::Backspace));
        assert_eq!(
            p.handle_key(key(KeyCode::Enter)),
            PickerResult::Answer("Base: k9 mi".into())
        );
    }

    #[test]
    fn otro_empty_text_does_not_answer_and_esc_returns_to_list() {
        let mut p = picker(false);
        p.handle_key(key(KeyCode::Up)); // wraps to Otro
        p.handle_key(key(KeyCode::Enter));
        assert!(p.typing);
        assert_eq!(p.handle_key(key(KeyCode::Enter)), PickerResult::Pending);
        assert_eq!(p.handle_key(key(KeyCode::Esc)), PickerResult::Pending);
        assert!(!p.typing);
        assert_eq!(p.handle_key(key(KeyCode::Esc)), PickerResult::Cancel);
    }

    #[test]
    fn multi_otro_adds_typed_text_to_marks() {
        let mut p = picker(true);
        p.handle_key(key(KeyCode::Char(' '))); // PG
        p.handle_key(key(KeyCode::Char('4'))); // Otro: opens text
        type_str(&mut p, "duck");
        p.handle_key(key(KeyCode::Enter)); // back to list
        assert!(!p.typing);
        assert_eq!(
            p.handle_key(key(KeyCode::Enter)),
            PickerResult::Answer("Base: PG, duck".into())
        );
    }

    #[test]
    fn queued_questions_answer_in_sequence_and_send_once() {
        let mut p = picker(false);
        let mut second = question(false);
        second.header = "Lang".into();
        second.options = vec![opt("Rust"), opt("Go")];
        p.push(second);
        assert_eq!(p.pending(), 2);
        assert_eq!(p.handle_key(key(KeyCode::Enter)), PickerResult::Pending);
        assert_eq!(p.current().unwrap().header, "Lang");
        assert_eq!(p.selected, 0);
        assert_eq!(
            p.handle_key(key(KeyCode::Char('2'))),
            PickerResult::Answer("Base: PG\nLang: Go".into())
        );
    }

    fn draw(p: &Picker, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render(f, area, p);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn render_shows_question_marker_and_description() {
        let p = picker(false);
        let text = draw(&p, 80, 24);
        assert!(text.contains("Que base de datos?"));
        assert!(text.contains("▸ 1. PG"));
        assert!(text.contains("desc PG"));
        assert!(text.contains(OTRO_LABEL));
        assert!(text.contains("Esc cancelar"));
    }

    #[test]
    fn render_multi_shows_checkboxes() {
        let mut p = picker(true);
        p.handle_key(key(KeyCode::Char(' ')));
        let text = draw(&p, 80, 24);
        assert!(text.contains("[x] PG"));
        assert!(text.contains("[ ] SQLite"));
    }

    #[test]
    fn render_in_tiny_area_does_not_panic() {
        let p = picker(true);
        draw(&p, 20, 5);
    }

    #[test]
    fn empty_picker_renders_nothing() {
        let text = draw(&Picker::default(), 40, 10);
        assert!(text.trim().is_empty());
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    #[test]
    fn paste_goes_to_free_text_only_while_typing() {
        let mut p = Picker::default();
        p.push(PickerQuestion {
            id: "q".into(),
            header: "h".into(),
            question: "pregunta".into(),
            options: vec![],
            multi_select: false,
        });
        assert!(!p.paste("ignorado"), "not typing");
        assert!(p.other.is_empty());
        p.typing = true;
        assert!(!p.paste("uno\r\ndos"));
        assert_eq!(p.other, "uno dos");
    }
}
