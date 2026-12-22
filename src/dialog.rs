//! "Nueva conversacion" modal: picks agent, model, working directory and
//! title, then produces the `SessionMeta` for the new session.

use std::cell::{Cell, RefCell};
use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::icons::{self, Icon};
use crate::models::{self, ModelCache, ModelList};
use crate::session::store::SessionMeta;
use crate::text_input::is_text_key;
use crate::theme;

/// Title used when the user leaves the title field empty.
pub const DEFAULT_TITLE: &str = "Nueva conversacion";

const DIALOG_TITLE: &str = "Nueva conversacion";
const DIALOG_WIDTH: u16 = 64;
/// Fits the bordered panel: the model list always takes `MODEL_WINDOW` rows.
const DIALOG_HEIGHT: u16 = 19;
/// Rows of the model list visible at once.
const MODEL_WINDOW: usize = 5;
const OTRO_LABEL: &str = "Otro…";

/// Agents that can host a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

    /// Icon shown next to the agent name.
    pub fn icon(self) -> Icon {
        match self {
            AgentKind::Strata => Icon::Strata,
            AgentKind::ClaudeCode => Icon::ClaudeCode,
            AgentKind::Codex => Icon::Codex,
            AgentKind::Pi => Icon::Pi,
            AgentKind::Opencode => Icon::Opencode,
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
    /// Text typed on the "Otro…" row. Unused while a listed model is selected.
    pub model: String,
    /// Model list of `agent`. Behind a cell so render can apply discovery
    /// results that arrive while the dialog is open.
    models: RefCell<ModelList>,
    /// True until the discovered list of `agent` has been applied.
    models_pending: Cell<bool>,
    cache: ModelCache,
    pub cwd: String,
    pub title: String,
    pub field: Field,
}

impl NewConversationDialog {
    /// Dialog with the first agent, an empty model and title, and the
    /// current directory as working directory. Models come from the session cache.
    pub fn new() -> Self {
        Self::with_cache(models::shared())
    }

    fn with_cache(cache: ModelCache) -> Self {
        let cwd = std::env::current_dir()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| ".".into());
        let mut dialog = Self {
            agent: AgentKind::Strata,
            model: String::new(),
            models: RefCell::new(ModelList::new(Vec::new())),
            models_pending: Cell::new(false),
            cache,
            cwd,
            title: String::new(),
            field: Field::Agent,
        };
        dialog.reset_models();
        dialog
    }

    /// Rebuilds the list for the current agent: the discovered list when it
    /// is already cached, the static defaults otherwise. Starts discovery.
    fn reset_models(&mut self) {
        self.cache.request(self.agent);
        let found = self.cache.ready(self.agent);
        self.models_pending.set(found.is_none());
        let items = found.unwrap_or_else(|| models::default_models(self.agent));
        *self.models.borrow_mut() = ModelList::new(items);
        self.model.clear();
    }

    /// Applies the discovered list of the current agent once it has arrived.
    /// Called from render and from key handling; never blocks.
    fn sync_models(&self) {
        if !self.models_pending.get() {
            return;
        }
        let Some(found) = self.cache.ready(self.agent) else {
            return;
        };
        self.models_pending.set(false);
        let typing = {
            let list = self.models.borrow();
            list.custom && !self.model.is_empty()
        };
        self.models.borrow_mut().replace_items(found, typing);
    }

    /// Model that "Crear" uses: the listed model under the cursor, or the
    /// typed text on the "Otro…" row. Empty means the adapter's own default.
    pub fn selected_model(&self) -> String {
        let list = self.models.borrow();
        if list.custom {
            self.model.trim().to_string()
        } else {
            list.chosen().unwrap_or_default().to_string()
        }
    }

    /// Text buffer of the focused field, if that field is a text field. The
    /// model field is text only on the "Otro…" row.
    fn text_mut(&mut self) -> Option<&mut String> {
        match self.field {
            Field::Model => {
                if self.models.borrow().custom {
                    Some(&mut self.model)
                } else {
                    None
                }
            }
            Field::Cwd => Some(&mut self.cwd),
            Field::Title => Some(&mut self.title),
            Field::Agent | Field::Create | Field::Cancel => None,
        }
    }

    /// Pasted text goes to the focused text field, on one line (feature 070).
    /// True when the paste was truncated.
    pub fn paste(&mut self, text: &str) -> bool {
        match self.text_mut() {
            Some(buf) => crate::text_input::paste_line(buf, text),
            None => false,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> DialogResult {
        self.sync_models();
        match key.code {
            KeyCode::Esc => return DialogResult::Cancel,
            KeyCode::Tab => self.field = self.field.next(),
            KeyCode::BackTab => self.field = self.field.prev(),
            KeyCode::Up if self.field == Field::Model => self.models.borrow_mut().up(),
            KeyCode::Down if self.field == Field::Model => self.models.borrow_mut().down(),
            KeyCode::Up => {
                self.agent = self.agent.prev();
                self.reset_models();
            }
            KeyCode::Down => {
                self.agent = self.agent.next();
                self.reset_models();
            }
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
            KeyCode::Char(c) if is_text_key(&key).is_some() => {
                if let Some(text) = self.text_mut() {
                    text.push(c);
                }
            }
            _ => {}
        }
        DialogResult::Pending
    }

    /// Session metadata from the current values. Blank title becomes
    /// `DEFAULT_TITLE`; cwd is trimmed.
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
            model: self.selected_model(),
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

/// Rows of the model list around the cursor: `MODEL_WINDOW` lines, padded
/// with blank lines so the dialog height does not change. The selected row
/// gets the `▸` marker; on the "Otro…" row the typed text is shown inline.
fn model_rows(list: &ModelList, typed: &str, focused: bool) -> Vec<Line<'static>> {
    let offset = if list.selected >= MODEL_WINDOW {
        list.selected + 1 - MODEL_WINDOW
    } else {
        0
    };
    let end = (offset + MODEL_WINDOW).min(list.rows());
    let cursor = if focused { "_" } else { "" };
    let mut lines: Vec<Line<'static>> = (offset..end)
        .map(|row| {
            let selected = row == list.selected;
            let text = match list.items.get(row) {
                Some(name) => name.clone(),
                None if selected => format!("{OTRO_LABEL} {typed}{cursor}"),
                None => OTRO_LABEL.to_string(),
            };
            if selected {
                let style = if focused {
                    theme::selected_row_style()
                } else {
                    Style::new().fg(theme::TEXT)
                };
                Line::styled(format!("▸ {text}"), style)
            } else {
                Line::styled(format!("  {text}"), Style::new().fg(theme::TEXT_SECONDARY))
            }
        })
        .collect();
    lines.resize_with(MODEL_WINDOW, Line::default);
    lines
}

/// Draws the modal centered over `area`. Call after the main layout.
pub fn render(frame: &mut Frame, area: Rect, dialog: &NewConversationDialog) {
    dialog.sync_models();
    let popup = popup_area(area);
    frame.render_widget(Clear, popup);

    let mut lines: Vec<Line> = vec![Line::styled(
        "Agente",
        label_style(dialog.field == Field::Agent),
    )];
    for agent in AgentKind::ALL {
        if agent == dialog.agent {
            lines.push(Line::styled(
                format!(
                    "{} {} {}",
                    theme::selected_bar(),
                    icons::g(agent.icon()),
                    agent.label()
                ),
                theme::selected_row_style(),
            ));
        } else {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    format!("{} ", icons::g(agent.icon())),
                    Style::new().fg(theme::TEXT_SECONDARY),
                ),
                Span::styled(agent.label(), Style::new().fg(theme::TEXT)),
            ]));
        }
    }
    lines.push(Line::default());
    let focus = dialog.field;
    lines.push(Line::styled("Modelo", label_style(focus == Field::Model)));
    lines.extend(model_rows(
        &dialog.models.borrow(),
        &dialog.model,
        focus == Field::Model,
    ));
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
        Paragraph::new(lines).block(theme::panel_block(
            theme::panel_title(Icon::Logo, DIALOG_TITLE, None, true),
            true,
        )),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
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

    /// Cache whose Strata list is already known, so no discovery runs.
    fn cache_with_strata(list: &[&str]) -> ModelCache {
        let cache = ModelCache::with_discover(no_discovery);
        cache.store(
            AgentKind::Strata,
            list.iter().map(|name| name.to_string()).collect(),
        );
        cache
    }

    fn no_discovery(_: AgentKind) -> Vec<String> {
        panic!("discovery must not run in this test");
    }

    fn dialog_with_cwd() -> NewConversationDialog {
        NewConversationDialog {
            cwd: "C:/base".into(),
            ..NewConversationDialog::with_cache(cache_with_strata(&[]))
        }
    }

    /// Dialog on the ClaudeCode agent with its static list, Model field focused.
    fn claude_on_model_field() -> NewConversationDialog {
        let mut dialog = dialog_with_cwd();
        dialog.handle_key(key(KeyCode::Down)); // ClaudeCode
        dialog.handle_key(key(KeyCode::Tab)); // Model
        dialog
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
        let dialog = dialog_with_cwd();
        assert_eq!(dialog.field, Field::Agent);
        assert_eq!(dialog.agent, AgentKind::Strata);
        assert!(dialog.model.is_empty());
        assert!(dialog.title.is_empty());
        assert!(
            dialog.models.borrow().custom,
            "no Strata models: Otro selected"
        );
    }

    #[test]
    fn claude_list_starts_on_first_model_as_default() {
        let dialog = claude_on_model_field();
        assert_eq!(dialog.selected_model(), "sonnet");
        assert_eq!(
            dialog.models.borrow().items,
            models::default_models(AgentKind::ClaudeCode)
        );
    }

    #[test]
    fn up_and_down_move_model_selection_with_wrap() {
        let mut dialog = claude_on_model_field();
        dialog.handle_key(key(KeyCode::Down));
        assert_eq!(dialog.selected_model(), "opus");
        dialog.handle_key(key(KeyCode::Up));
        dialog.handle_key(key(KeyCode::Up));
        assert!(dialog.models.borrow().custom, "Up from first wraps to Otro");
        dialog.handle_key(key(KeyCode::Down));
        assert_eq!(dialog.selected_model(), "sonnet", "Down from Otro wraps");
        assert_eq!(dialog.agent, AgentKind::ClaudeCode, "agent untouched");
    }

    #[test]
    fn otro_row_turns_model_field_into_text_input() {
        let mut dialog = claude_on_model_field();
        dialog.handle_key(key(KeyCode::Up)); // Otro…
        type_str(&mut dialog, "gyro-x");
        dialog.handle_key(key(KeyCode::Backspace));
        assert_eq!(dialog.model, "gyro-");
        assert_eq!(dialog.selected_model(), "gyro-");

        dialog.handle_key(key(KeyCode::Down)); // back to a listed model
        type_str(&mut dialog, "ignored");
        assert_eq!(dialog.model, "gyro-", "typing is off on listed models");
        assert_eq!(dialog.selected_model(), "sonnet");
    }

    #[test]
    fn switching_agent_resets_model_list_to_its_defaults() {
        let mut dialog = claude_on_model_field();
        dialog.handle_key(key(KeyCode::Down));
        dialog.handle_key(key(KeyCode::Down)); // haiku-ish, third row
        dialog.handle_key(key(KeyCode::Up));
        dialog.handle_key(key(KeyCode::Up));
        dialog.handle_key(key(KeyCode::Up)); // Otro…
        type_str(&mut dialog, "custom");
        dialog.handle_key(key(KeyCode::BackTab)); // Agent field
        dialog.handle_key(key(KeyCode::Down)); // Codex

        assert_eq!(dialog.agent, AgentKind::Codex);
        assert_eq!(
            dialog.models.borrow().items,
            models::default_models(AgentKind::Codex)
        );
        assert_eq!(
            dialog.selected_model(),
            "gpt-5.5",
            "first model preselected"
        );
        assert!(dialog.model.is_empty(), "typed text is dropped");
    }

    #[test]
    fn discovered_models_replace_static_list_once_ready() {
        fn fake(_: AgentKind) -> Vec<String> {
            vec!["qwen-a".into(), "qwen-b".into()]
        }
        let cache = ModelCache::with_discover(fake);
        let mut dialog = NewConversationDialog::with_cache(cache.clone());
        let start = std::time::Instant::now();
        while cache.ready(AgentKind::Strata).is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        dialog.handle_key(key(KeyCode::Tab)); // applies the result
        assert_eq!(dialog.selected_model(), "qwen-a");
        assert_eq!(dialog.models.borrow().items, vec!["qwen-a", "qwen-b"]);
    }

    #[test]
    fn render_shows_model_list_with_marker() {
        let dialog = claude_on_model_field();
        let text = buffer_text(&render_buffer(&dialog));
        assert!(text.contains("▸ sonnet"), "selected row marked");
        assert!(text.contains("  opus"), "other rows listed");
        assert!(
            !text.contains("claude-haiku-5-5"),
            "list scrolls: rows past the window hidden"
        );
    }

    #[test]
    fn model_window_scrolls_to_keep_selection_visible() {
        let mut list = ModelList::new((0..9).map(|i| format!("m{i}")).collect());
        list.select(8);
        let rows = model_rows(&list, "", true);
        assert_eq!(rows.len(), MODEL_WINDOW);
        assert_eq!(rows[MODEL_WINDOW - 1].to_string(), "▸ m8");
        assert_eq!(rows[0].to_string(), "  m4");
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
        dialog.handle_key(key(KeyCode::Up)); // Otro…
        type_str(&mut dialog, " my-model ");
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
                assert_eq!(meta.model, "my-model");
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
    fn enter_on_create_uses_selected_listed_model() {
        let mut dialog = claude_on_model_field();
        dialog.handle_key(key(KeyCode::Down)); // opus
        dialog.handle_key(key(KeyCode::Tab)); // Cwd
        dialog.handle_key(key(KeyCode::Tab)); // Title
        dialog.handle_key(key(KeyCode::Tab)); // Create
        match dialog.handle_key(key(KeyCode::Enter)) {
            DialogResult::Create(meta) => assert_eq!(meta.model, "opus"),
            other => panic!("expected Create, got {other:?}"),
        }
    }

    #[test]
    fn modal_renders_all_labels() {
        let text = buffer_text(&render_buffer(&dialog_with_cwd()));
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

    #[test]
    fn modal_shows_title_icon_and_agent_icons() {
        let text = buffer_text(&render_buffer(&NewConversationDialog::new()));
        assert!(text.contains("Ѫ Nueva conversacion"));
        for kind in AgentKind::ALL {
            let expected = format!("{} {}", kind.icon().unicode(), kind.label());
            assert!(text.contains(&expected), "missing {expected}");
        }
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    #[test]
    fn paste_into_title_stays_on_one_line() {
        let mut dialog = NewConversationDialog::new();
        dialog.field = Field::Title;
        assert!(!dialog.paste("proyecto\r\nnuevo"));
        assert_eq!(dialog.title, "proyecto nuevo");
        // Paste never confirms: the dialog is still pending.
        assert!(matches!(
            dialog.handle_key(KeyEvent::from(KeyCode::Char('x'))),
            DialogResult::Pending
        ));
    }
}
