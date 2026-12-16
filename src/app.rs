use crossterm::event::KeyCode;

/// Panel that currently receives focus. Tab cycles it forward, BackTab backward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Conversations,
    Chat,
    Agents,
}

impl Focus {
    pub fn cycle_forward(self) -> Self {
        match self {
            Focus::Conversations => Focus::Chat,
            Focus::Chat => Focus::Agents,
            Focus::Agents => Focus::Conversations,
        }
    }

    pub fn cycle_backward(self) -> Self {
        match self {
            Focus::Conversations => Focus::Agents,
            Focus::Chat => Focus::Conversations,
            Focus::Agents => Focus::Chat,
        }
    }
}

pub struct App {
    pub should_quit: bool,
    pub focus: Focus,
}

impl App {
    pub fn new() -> Self {
        Self {
            should_quit: false,
            focus: Focus::Chat,
        }
    }

    pub fn on_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Tab => self.focus = self.focus.cycle_forward(),
            KeyCode::BackTab => self.focus = self.focus.cycle_backward(),
            _ => {}
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_sets_should_quit() {
        let mut app = App::new();
        app.on_key(KeyCode::Char('q'));
        assert!(app.should_quit);
    }

    #[test]
    fn other_keys_do_not_quit() {
        let mut app = App::new();
        app.on_key(KeyCode::Char('j'));
        assert!(!app.should_quit);
    }

    #[test]
    fn default_focus_is_chat() {
        let app = App::new();
        assert_eq!(app.focus, Focus::Chat);
    }

    #[test]
    fn tab_cycles_focus_forward() {
        let mut app = App::new();
        app.on_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Agents);
        app.on_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Conversations);
        app.on_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Chat);
    }

    #[test]
    fn backtab_cycles_focus_backward() {
        let mut app = App::new();
        app.on_key(KeyCode::BackTab);
        assert_eq!(app.focus, Focus::Conversations);
        app.on_key(KeyCode::BackTab);
        assert_eq!(app.focus, Focus::Agents);
        app.on_key(KeyCode::BackTab);
        assert_eq!(app.focus, Focus::Chat);
    }

    #[test]
    fn tab_does_not_quit() {
        let mut app = App::new();
        app.on_key(KeyCode::Tab);
        assert!(!app.should_quit);
    }
}
