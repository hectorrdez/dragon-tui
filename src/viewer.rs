//! Full-screen text viewer with line numbers (feature 036, button Ver).

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::icons::{self, Icon};
use crate::theme;

pub const KEY_HINTS: &str = "Esc cerrar   Up/Down desplazar   PgUp/PgDn pagina   Home/End";

#[derive(Debug)]
pub struct Viewer {
    pub title: String,
    pub lines: Vec<String>,
    pub scroll: usize,
    /// Rows of text shown by the last render; sizes page jumps.
    height: Cell<usize>,
}

impl Viewer {
    pub fn new(title: &str, text: &str) -> Self {
        Self {
            title: title.to_string(),
            lines: text
                .split('\n')
                .map(|l| l.trim_end_matches('\r').replace('\t', "    "))
                .collect(),
            scroll: 0,
            height: Cell::new(20),
        }
    }

    fn max_scroll(&self) -> usize {
        self.lines.len().saturating_sub(self.height.get().max(1))
    }

    /// Moves the view `lines` towards the top, never above line 0.
    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_sub(lines);
    }

    /// Moves the view `lines` towards the end, never past the last page.
    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_add(lines).min(self.max_scroll());
    }

    /// Returns true when the viewer should close.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        let page = self.height.get().max(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Up | KeyCode::Char('k') => self.scroll_up(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(page),
            KeyCode::PageDown => self.scroll_down(page),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.max_scroll(),
            _ => {}
        }
        false
    }
}

pub fn render(frame: &mut Frame, area: Rect, viewer: &Viewer) {
    frame.render_widget(Clear, area);
    let title = Line::from(vec![
        Span::styled(
            format!(" {} ", icons::g(Icon::View)),
            Style::new().fg(theme::ACCENT),
        ),
        Span::styled(format!("{} ", viewer.title), Style::new().fg(theme::TEXT)),
    ]);
    let block = Block::bordered()
        .title(title)
        .title_bottom(Line::from(theme::hint_chips(KEY_HINTS)))
        .border_style(Style::new().fg(theme::ACCENT))
        .style(Style::new().bg(theme::PANEL_BG).fg(theme::TEXT));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    viewer.height.set(inner.height as usize);

    let digits = viewer.lines.len().to_string().len();
    let text_width = (inner.width as usize).saturating_sub(digits + 3);
    let start = viewer.scroll.min(viewer.max_scroll());
    let lines: Vec<Line> = viewer
        .lines
        .iter()
        .enumerate()
        .skip(start)
        .take(inner.height as usize)
        .map(|(i, text)| {
            let shown: String = text.chars().take(text_width).collect();
            Line::from(vec![
                Span::styled(format!("{:>digits$} ", i + 1), theme::dim()),
                Span::styled(
                    format!("{} ", icons::g(Icon::Bar)),
                    Style::new().fg(theme::BORDER_UNFOCUSED),
                ),
                Span::styled(shown, Style::new().fg(theme::TEXT)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(viewer: &Viewer) -> String {
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal.draw(|f| render(f, f.area(), viewer)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn scroll_helpers_clamp_at_both_ends() {
        let mut v = sample();
        v.scroll_down(100);
        assert_eq!(
            v.scroll,
            30 - 20,
            "30 lines, 20 rows: the last page starts at 10"
        );
        v.scroll_up(4);
        assert_eq!(v.scroll, 6);
        v.scroll_up(100);
        assert_eq!(v.scroll, 0, "never above line 0");
    }

    fn sample() -> Viewer {
        let text = (1..=30)
            .map(|i| format!("linea{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        Viewer::new("a.txt", &text)
    }

    #[test]
    fn shows_line_numbers_and_title() {
        let v = sample();
        let out = draw(&v);
        assert!(out.contains("a.txt"));
        assert!(out.contains(" 1 ") && out.contains("linea1"));
        assert!(!out.contains("linea20"));
    }

    #[test]
    fn scrolls_with_arrows_and_pages_and_esc_closes() {
        let mut v = sample();
        draw(&v); // learn the height
        assert!(!v.handle_key(KeyEvent::from(KeyCode::Down)));
        assert_eq!(v.scroll, 1);
        v.handle_key(KeyEvent::from(KeyCode::PageDown));
        assert_eq!(v.scroll, 1 + 8);
        v.handle_key(KeyEvent::from(KeyCode::End));
        assert_eq!(v.scroll, 30 - 8);
        assert!(draw(&v).contains("linea30"));
        v.handle_key(KeyEvent::from(KeyCode::Down));
        assert_eq!(v.scroll, 30 - 8, "cannot scroll past the end");
        v.handle_key(KeyEvent::from(KeyCode::Home));
        assert_eq!(v.scroll, 0);
        assert!(v.handle_key(KeyEvent::from(KeyCode::Esc)));
    }
}
