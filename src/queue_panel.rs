//! Queue panel above the message input (feature 072): which messages wait,
//! the keys and mouse that manage them, and the geometry both the render and
//! the hit tests use. The normal chat, the orchestrator panel and the session
//! view share it, like `input_box`.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::config::ChatConfig;
use crate::queue::{ItemState, QueueItem, QueuePanel, QueueSend};
use crate::theme;

/// Most message rows the panel shows before it scrolls.
pub const MAX_ROWS: usize = 5;
/// Two clicks on the same row within this time edit it.
pub const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Rows the transcript keeps no matter how many messages wait.
const MIN_MESSAGES_ROWS: u16 = 3;

/// Keys of the focused panel (status bar).
pub const KEY_HINTS: &str = " Arriba/Abajo mover   Enter editar   d borrar   Alt+Arriba/Abajo ordenar   s enviar ya   x vaciar   Esc volver";

/// What the queue ops need from the owner of a queue: the normal chat (`App`)
/// or the Enrage instances (`Interact`).
pub trait QueueHost {
    fn queue_items(&self, id: &str) -> Vec<QueueItem>;
    fn queue_edit(&mut self, id: &str, item: u64, text: &str) -> bool;
    fn queue_remove(&mut self, id: &str, item: u64) -> bool;
    fn queue_move(&mut self, id: &str, item: u64, delta: isize) -> bool;
    fn queue_send_now(&mut self, id: &str, item: u64) -> Result<(), String>;
}

/// Messages the panel lists: the ones the user wrote (app feedback is hidden).
pub fn visible(items: Vec<QueueItem>) -> Vec<QueueItem> {
    items.into_iter().filter(|i| !i.silent).collect()
}

/// Height of the panel (border included) for `count` messages, within `avail`
/// rows. 0 means it is not drawn.
pub fn height(cfg: &ChatConfig, count: usize, avail: u16) -> u16 {
    let wanted = match cfg.queue_panel {
        QueuePanel::Hidden => return 0,
        QueuePanel::OnlyWithQueue if count == 0 => return 0,
        _ => count.clamp(1, MAX_ROWS) as u16 + 2,
    };
    let room = avail.saturating_sub(MIN_MESSAGES_ROWS);
    if room < 3 { 0 } else { wanted.min(room) }
}

/// Rows of messages inside the panel `area`.
pub fn rows_area(area: Rect) -> Rect {
    Block::bordered().inner(area)
}

/// Index of the first listed message when `rows` fit and `selected` must show.
pub fn first_row(count: usize, selected: usize, rows: usize) -> usize {
    if rows == 0 || count <= rows {
        return 0;
    }
    (selected + 1).saturating_sub(rows).min(count - rows)
}

/// Index of the message drawn at (`x`, `y`) in the panel `area`, if any. Same
/// scroll as the render, so the click lands on what the user sees.
pub fn row_at(area: Rect, count: usize, selected: usize, x: u16, y: u16) -> Option<usize> {
    let inner = rows_area(area);
    if area.height == 0 || !inner.contains(ratatui::layout::Position::new(x, y)) {
        return None;
    }
    let index = first_row(count, selected, usize::from(inner.height)) + usize::from(y - inner.y);
    (index < count).then_some(index)
}

fn state_label(item: &QueueItem, send: QueueSend) -> &'static str {
    match item.state {
        ItemState::Enviando => "enviando",
        ItemState::EnEspera if item.released => "liberado",
        ItemState::EnEspera if send == QueueSend::Manual => "manual",
        ItemState::EnEspera => "en espera",
    }
}

/// `text` cut to `width` columns, on one line.
fn fit(text: &str, width: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    if flat.width() <= width {
        return flat;
    }
    let mut out = String::new();
    for c in flat.chars() {
        if (out.clone() + &c.to_string()).width() + 1 > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// One listed row: number, truncated text and state, `width` columns.
fn row_line(
    n: usize,
    item: &QueueItem,
    send: QueueSend,
    width: usize,
    selected: bool,
) -> Line<'static> {
    let state = state_label(item, send);
    let head = format!("{n:>2} ");
    let room = width.saturating_sub(head.width() + state.width() + 1);
    let text = fit(&item.text, room);
    let pad = width.saturating_sub(head.width() + text.width() + state.width());
    let base = if selected {
        theme::selected_row_style()
    } else {
        Style::new().fg(theme::TEXT)
    };
    Line::from(vec![
        Span::styled(head, base),
        Span::styled(text, base),
        Span::styled(" ".repeat(pad), base),
        Span::styled(
            state,
            if selected {
                base
            } else {
                Style::new().fg(theme::STATUS_IDLE)
            },
        ),
    ])
}

/// Draws the panel in `area` (height from `height`). `items` are the visible
/// messages.
pub fn render(frame: &mut Frame, area: Rect, items: &[QueueItem], ui: &QueueUi, send: QueueSend) {
    if area.height < 3 {
        return;
    }
    let mut title = vec![Span::styled(
        format!(" Cola ({}) ", items.len()),
        Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
    )];
    if send == QueueSend::Manual {
        title.push(Span::styled(
            "manual: Alt+N envia el siguiente ",
            Style::new().fg(theme::STATUS_IDLE),
        ));
    } else if !ui.focused && !items.is_empty() {
        title.push(Span::styled("Alt+Q gestionar ", theme::dim()));
    }
    let block = Block::bordered()
        .title(Line::from(title))
        .border_style(Style::new().fg(theme::border_color(ui.focused)))
        .style(Style::new().bg(theme::PANEL_BG).fg(theme::TEXT));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::styled("sin mensajes en cola", theme::dim())),
            inner,
        );
        return;
    }
    let selected = ui.index_in(items);
    let rows = usize::from(inner.height);
    let first = first_row(items.len(), selected.unwrap_or(0), rows);
    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip(first)
        .take(rows)
        .map(|(i, item)| {
            row_line(
                i + 1,
                item,
                send,
                usize::from(inner.width),
                ui.focused && selected == Some(i),
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// What a key or click did in the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Notice(String),
    /// Load `text` into the input; its submit goes back to `item`.
    Edit {
        item: u64,
        text: String,
    },
    /// Ask before emptying the queue (this many messages).
    ConfirmClear(usize),
}

/// How an Enter in the input ended with respect to an edited queue message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditEnd {
    /// Nothing was being edited, or the message already left: send as new.
    Send,
    /// The text went back into its place.
    Saved,
    /// Blank text: nothing happens.
    Blank,
}

/// Selection and edit state of the queue panel of one chat.
#[derive(Debug, Default)]
pub struct QueueUi {
    pub focused: bool,
    selected: Option<u64>,
    /// Queue message whose text is in the input.
    pub editing: Option<u64>,
    last_click: Option<(u64, Instant)>,
}

/// Keys that work from the input, without the panel focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Global {
    /// Alt+Q: focus the panel.
    Focus,
    /// Alt+N: send the next waiting message (manual mode).
    SendNext,
}

pub fn global_key(key: &KeyEvent) -> Option<Global> {
    if !key.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    match key.code {
        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'q') => Some(Global::Focus),
        KeyCode::Char(c) if c.eq_ignore_ascii_case(&'n') => Some(Global::SendNext),
        _ => None,
    }
}

impl QueueUi {
    /// Position of the selected message in `items`.
    pub fn index_in(&self, items: &[QueueItem]) -> Option<usize> {
        let id = self.selected?;
        items.iter().position(|i| i.id == id)
    }

    /// Selects message `index` of `items` (clamped); None when there are none.
    fn select(&mut self, items: &[QueueItem], index: usize) {
        self.selected = items
            .get(index.min(items.len().saturating_sub(1)))
            .map(|i| i.id);
    }

    /// Keeps the selection valid: the same message, else the first.
    fn normalize(&mut self, items: &[QueueItem]) -> usize {
        match self.index_in(items) {
            Some(at) => at,
            None => {
                self.select(items, 0);
                0
            }
        }
    }

    /// Gives the panel the keys (Alt+Q).
    pub fn focus(&mut self, host: &dyn QueueHost, id: &str) -> Outcome {
        let items = visible(host.queue_items(id));
        if items.is_empty() {
            return Outcome::Notice("cola vacia".into());
        }
        self.normalize(&items);
        self.focused = true;
        Outcome::Done
    }

    /// Key while the panel is focused. Every key is consumed.
    pub fn key(&mut self, host: &mut dyn QueueHost, id: &str, key: KeyEvent) -> Outcome {
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let items = visible(host.queue_items(id));
        if items.is_empty() {
            if matches!(key.code, KeyCode::Esc | KeyCode::Tab) || global_key(&key).is_some() {
                self.focused = false;
            }
            return Outcome::Done;
        }
        let at = self.normalize(&items);
        let item = &items[at];
        match key.code {
            KeyCode::Esc | KeyCode::Tab => self.focused = false,
            KeyCode::Char(c) if alt && c.eq_ignore_ascii_case(&'q') => self.focused = false,
            KeyCode::Char(c) if alt && c.eq_ignore_ascii_case(&'n') => {
                return self.send_next(host, id);
            }
            KeyCode::Up if alt => return self.reorder(host, id, &items, at, -1),
            KeyCode::Down if alt => return self.reorder(host, id, &items, at, 1),
            KeyCode::Up => self.select(&items, at.saturating_sub(1)),
            KeyCode::Down => self.select(&items, at + 1),
            KeyCode::Home => self.select(&items, 0),
            KeyCode::End => self.select(&items, items.len()),
            KeyCode::Enter | KeyCode::Char('e') => return self.edit_selected(host, id),
            KeyCode::Char('d') | KeyCode::Delete => {
                if item.state != ItemState::EnEspera {
                    return Outcome::Notice("ya se esta enviando".into());
                }
                let item_id = item.id;
                if host.queue_remove(id, item_id) {
                    let left = visible(host.queue_items(id));
                    self.select(&left, at);
                    if left.is_empty() {
                        self.focused = false;
                    }
                }
            }
            KeyCode::Char('s') => {
                let item_id = item.id;
                return match host.queue_send_now(id, item_id) {
                    Ok(()) => Outcome::Done,
                    Err(err) => Outcome::Notice(err),
                };
            }
            KeyCode::Char('n') => return self.send_next(host, id),
            KeyCode::Char('x') => {
                let waiting = items
                    .iter()
                    .filter(|i| i.state == ItemState::EnEspera)
                    .count();
                if waiting > 0 {
                    return Outcome::ConfirmClear(waiting);
                }
            }
            _ => {}
        }
        Outcome::Done
    }

    fn reorder(
        &mut self,
        host: &mut dyn QueueHost,
        id: &str,
        items: &[QueueItem],
        at: usize,
        step: isize,
    ) -> Outcome {
        let Some(neighbour) = at
            .checked_add_signed(step)
            .and_then(|n| items.get(n))
            .filter(|n| n.state == ItemState::EnEspera)
        else {
            return Outcome::Done;
        };
        let item = &items[at];
        if item.state != ItemState::EnEspera {
            return Outcome::Done;
        }
        // The queue also holds hidden items: move by the distance between the two.
        let raw = host.queue_items(id);
        let pos = |wanted: u64| raw.iter().position(|i| i.id == wanted);
        if let (Some(from), Some(to)) = (pos(item.id), pos(neighbour.id)) {
            host.queue_move(id, item.id, to as isize - from as isize);
        }
        Outcome::Done
    }

    /// Loads the selected message into the input (Enter / `e` / double click).
    pub fn edit_selected(&mut self, host: &dyn QueueHost, id: &str) -> Outcome {
        let items = visible(host.queue_items(id));
        let Some(item) = self.index_in(&items).map(|at| &items[at]) else {
            return Outcome::Done;
        };
        if item.state != ItemState::EnEspera {
            return Outcome::Notice("ya se esta enviando".into());
        }
        self.editing = Some(item.id);
        self.focused = false;
        Outcome::Edit {
            item: item.id,
            text: item.text.clone(),
        }
    }

    /// Releases the first waiting message (manual mode key, Alt+N).
    pub fn send_next(&mut self, host: &mut dyn QueueHost, id: &str) -> Outcome {
        let items = visible(host.queue_items(id));
        let Some(next) = items.iter().find(|i| i.state == ItemState::EnEspera) else {
            return Outcome::Notice("no hay mensajes en espera".into());
        };
        match host.queue_send_now(id, next.id) {
            Ok(()) => Outcome::Done,
            Err(err) => Outcome::Notice(err),
        }
    }

    /// Takes the last waiting message out of the queue and returns its text
    /// (Esc in the input). It is not an edit: sending it queues it again.
    pub fn pull_back(&mut self, host: &mut dyn QueueHost, id: &str) -> Option<String> {
        let items = visible(host.queue_items(id));
        let last = items
            .iter()
            .rfind(|i| i.state == ItemState::EnEspera)?
            .clone();
        host.queue_remove(id, last.id).then_some(last.text)
    }

    /// Enter in the input while a queue message is being edited.
    pub fn finish_edit(&mut self, host: &mut dyn QueueHost, id: &str, text: &str) -> EditEnd {
        let Some(item) = self.editing else {
            return EditEnd::Send;
        };
        if text.trim().is_empty() {
            return EditEnd::Blank;
        }
        self.editing = None;
        if host.queue_edit(id, item, text.trim_end()) {
            self.selected = Some(item);
            EditEnd::Saved
        } else {
            EditEnd::Send
        }
    }

    /// Esc in the input while editing: forget the edit. True when there was one.
    pub fn cancel_edit(&mut self) -> bool {
        self.editing.take().is_some()
    }

    /// Click on message `index` of `items`: selects it and focuses the panel.
    /// True when it is the second click of a double click.
    pub fn click(&mut self, items: &[QueueItem], index: usize, now: Instant) -> bool {
        let Some(item) = items.get(index) else {
            return false;
        };
        self.selected = Some(item.id);
        self.focused = true;
        let double = self
            .last_click
            .is_some_and(|(id, at)| id == item.id && now.duration_since(at) <= DOUBLE_CLICK);
        self.last_click = if double { None } else { Some((item.id, now)) };
        double
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::MessageQueue;
    use crossterm::event::KeyModifiers;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    struct Fake {
        queue: MessageQueue,
        sent: Vec<u64>,
    }

    impl Fake {
        fn with(texts: &[&str]) -> Self {
            let mut queue = MessageQueue::new(20);
            for t in texts {
                queue.push(t, false).unwrap();
            }
            Self {
                queue,
                sent: Vec::new(),
            }
        }

        fn texts(&self) -> Vec<String> {
            self.queue.items().iter().map(|i| i.text.clone()).collect()
        }
    }

    impl QueueHost for Fake {
        fn queue_items(&self, _: &str) -> Vec<QueueItem> {
            self.queue.items().to_vec()
        }
        fn queue_edit(&mut self, _: &str, item: u64, text: &str) -> bool {
            self.queue.edit(item, text)
        }
        fn queue_remove(&mut self, _: &str, item: u64) -> bool {
            self.queue.remove(item).is_some()
        }
        fn queue_move(&mut self, _: &str, item: u64, delta: isize) -> bool {
            self.queue.move_by(item, delta)
        }
        fn queue_send_now(&mut self, _: &str, item: u64) -> Result<(), String> {
            self.sent.push(item);
            self.queue.send_now(item);
            Ok(())
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn alt(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::ALT)
    }

    fn focused(host: &Fake) -> QueueUi {
        let mut ui = QueueUi::default();
        assert_eq!(ui.focus(host, "c"), Outcome::Done);
        ui
    }

    #[test]
    fn up_and_down_move_the_selection_within_the_list() {
        let mut host = Fake::with(&["a", "b", "c"]);
        let mut ui = focused(&host);
        let items = visible(host.queue_items("c"));
        assert_eq!(ui.index_in(&items), Some(0));
        ui.key(&mut host, "c", key(KeyCode::Up));
        assert_eq!(ui.index_in(&items), Some(0), "stops at the top");
        ui.key(&mut host, "c", key(KeyCode::Down));
        ui.key(&mut host, "c", key(KeyCode::Down));
        ui.key(&mut host, "c", key(KeyCode::Down));
        assert_eq!(ui.index_in(&items), Some(2), "stops at the bottom");
    }

    #[test]
    fn alt_arrows_reorder_and_the_selection_follows_the_message() {
        let mut host = Fake::with(&["a", "b", "c"]);
        let mut ui = focused(&host);
        ui.key(&mut host, "c", key(KeyCode::Down));
        ui.key(&mut host, "c", alt(KeyCode::Up));
        assert_eq!(host.texts(), ["b", "a", "c"]);
        ui.key(&mut host, "c", alt(KeyCode::Up));
        assert_eq!(host.texts(), ["b", "a", "c"], "already first");
        ui.key(&mut host, "c", alt(KeyCode::Down));
        ui.key(&mut host, "c", alt(KeyCode::Down));
        assert_eq!(host.texts(), ["a", "c", "b"]);
        let items = visible(host.queue_items("c"));
        assert_eq!(ui.index_in(&items), Some(2));
    }

    #[test]
    fn reorder_skips_over_hidden_items() {
        let mut host = Fake::with(&["a"]);
        host.queue.push("feedback", true).unwrap();
        host.queue.push("b", false).unwrap();
        let mut ui = focused(&host);
        ui.key(&mut host, "c", alt(KeyCode::Down));
        let order: Vec<_> = visible(host.queue_items("c"))
            .iter()
            .map(|i| i.text.clone())
            .collect();
        assert_eq!(order, ["b", "a"]);
    }

    #[test]
    fn enter_and_e_ask_to_edit_and_finishing_keeps_the_position() {
        let mut host = Fake::with(&["a", "b", "c"]);
        let mut ui = focused(&host);
        ui.key(&mut host, "c", key(KeyCode::Down));
        let out = ui.key(&mut host, "c", key(KeyCode::Char('e')));
        let Outcome::Edit { item, text } = out else {
            panic!("expected an edit, got {out:?}");
        };
        assert_eq!(text, "b");
        assert!(!ui.focused, "the input takes the keys back");
        assert_eq!(ui.editing, Some(item));
        assert_eq!(ui.finish_edit(&mut host, "c", "bb"), EditEnd::Saved);
        assert_eq!(host.texts(), ["a", "bb", "c"]);
        assert_eq!(ui.editing, None);
    }

    #[test]
    fn finishing_an_edit_of_a_message_that_left_sends_it_as_new() {
        let mut host = Fake::with(&["a"]);
        let mut ui = focused(&host);
        ui.key(&mut host, "c", key(KeyCode::Enter));
        let id = host.queue.items()[0].id;
        host.queue.remove(id);
        assert_eq!(ui.finish_edit(&mut host, "c", "x"), EditEnd::Send);
        assert_eq!(ui.finish_edit(&mut host, "c", "x"), EditEnd::Send, "idle");
    }

    #[test]
    fn blank_edit_is_refused_and_cancel_forgets_it() {
        let mut host = Fake::with(&["a"]);
        let mut ui = focused(&host);
        ui.key(&mut host, "c", key(KeyCode::Enter));
        assert_eq!(ui.finish_edit(&mut host, "c", "  "), EditEnd::Blank);
        assert!(ui.editing.is_some());
        assert!(ui.cancel_edit());
        assert!(!ui.cancel_edit());
        assert_eq!(host.texts(), ["a"]);
    }

    #[test]
    fn d_deletes_and_selects_the_neighbour() {
        let mut host = Fake::with(&["a", "b", "c"]);
        let mut ui = focused(&host);
        ui.key(&mut host, "c", key(KeyCode::Down));
        ui.key(&mut host, "c", key(KeyCode::Char('d')));
        assert_eq!(host.texts(), ["a", "c"]);
        let items = visible(host.queue_items("c"));
        assert_eq!(ui.index_in(&items), Some(1));
        ui.key(&mut host, "c", key(KeyCode::Delete));
        ui.key(&mut host, "c", key(KeyCode::Char('d')));
        assert!(host.texts().is_empty());
        assert!(!ui.focused, "an empty queue gives the keys back");
    }

    #[test]
    fn s_sends_the_selected_one_now_and_n_the_first() {
        let mut host = Fake::with(&["a", "b", "c"]);
        let ids: Vec<u64> = host.queue.items().iter().map(|i| i.id).collect();
        let mut ui = focused(&host);
        ui.key(&mut host, "c", key(KeyCode::Down));
        ui.key(&mut host, "c", key(KeyCode::Down));
        ui.key(&mut host, "c", key(KeyCode::Char('s')));
        assert_eq!(host.sent, [ids[2]]);
        let out = ui.send_next(&mut host, "c");
        assert_eq!(out, Outcome::Done);
        assert_eq!(host.sent, [ids[2], ids[2]], "the released one is first");
    }

    #[test]
    fn x_asks_for_confirmation_with_the_waiting_count() {
        let mut host = Fake::with(&["a", "b"]);
        let mut ui = focused(&host);
        assert_eq!(
            ui.key(&mut host, "c", key(KeyCode::Char('x'))),
            Outcome::ConfirmClear(2)
        );
        assert_eq!(
            host.texts().len(),
            2,
            "nothing is dropped before the answer"
        );
    }

    #[test]
    fn esc_and_tab_hand_the_keys_back() {
        let mut host = Fake::with(&["a"]);
        let mut ui = focused(&host);
        ui.key(&mut host, "c", key(KeyCode::Esc));
        assert!(!ui.focused);
        ui.focus(&host, "c");
        ui.key(&mut host, "c", key(KeyCode::Tab));
        assert!(!ui.focused);
        ui.focus(&host, "c");
        ui.key(&mut host, "c", alt(KeyCode::Char('q')));
        assert!(!ui.focused);
    }

    #[test]
    fn focus_on_an_empty_queue_only_notices() {
        let host = Fake::with(&[]);
        let mut ui = QueueUi::default();
        assert!(matches!(ui.focus(&host, "c"), Outcome::Notice(_)));
        assert!(!ui.focused);
    }

    #[test]
    fn pull_back_takes_the_last_waiting_message() {
        let mut host = Fake::with(&["a", "b"]);
        let mut ui = QueueUi::default();
        assert_eq!(ui.pull_back(&mut host, "c").as_deref(), Some("b"));
        assert_eq!(host.texts(), ["a"]);
        assert_eq!(ui.pull_back(&mut host, "c").as_deref(), Some("a"));
        assert_eq!(ui.pull_back(&mut host, "c"), None);
    }

    #[test]
    fn global_keys_are_alt_q_and_alt_n() {
        assert_eq!(global_key(&alt(KeyCode::Char('q'))), Some(Global::Focus));
        assert_eq!(global_key(&alt(KeyCode::Char('n'))), Some(Global::SendNext));
        assert_eq!(global_key(&key(KeyCode::Char('q'))), None);
    }

    #[test]
    fn click_selects_and_a_second_quick_click_is_double() {
        let host = Fake::with(&["a", "b"]);
        let items = visible(host.queue_items("c"));
        let mut ui = QueueUi::default();
        let t0 = Instant::now();
        assert!(!ui.click(&items, 1, t0));
        assert!(ui.focused);
        assert_eq!(ui.index_in(&items), Some(1));
        assert!(ui.click(&items, 1, t0 + Duration::from_millis(100)));
        assert!(
            !ui.click(&items, 1, t0 + Duration::from_millis(150)),
            "reset"
        );
        assert!(
            !ui.click(&items, 0, t0 + Duration::from_millis(200)),
            "other row"
        );
        assert!(
            !ui.click(&items, 0, t0 + Duration::from_secs(2)),
            "too slow"
        );
        assert!(!ui.click(&items, 9, t0), "out of range");
    }

    #[test]
    fn panel_modes_decide_the_height() {
        let mut cfg = ChatConfig {
            queue_panel: QueuePanel::OnlyWithQueue,
            ..ChatConfig::default()
        };
        assert_eq!(height(&cfg, 0, 30), 0);
        assert_eq!(height(&cfg, 2, 30), 4);
        assert_eq!(height(&cfg, 12, 30), MAX_ROWS as u16 + 2, "capped, scrolls");
        cfg.queue_panel = QueuePanel::Always;
        assert_eq!(height(&cfg, 0, 30), 3, "empty still shows one row");
        cfg.queue_panel = QueuePanel::Hidden;
        assert_eq!(height(&cfg, 4, 30), 0);
        cfg.queue_panel = QueuePanel::Always;
        assert_eq!(height(&cfg, 4, 5), 0, "never starves the transcript");
        assert_eq!(height(&cfg, 4, 8), 5, "shrinks to the room left");
    }

    #[test]
    fn row_hit_test_matches_the_scrolled_render() {
        let area = Rect::new(2, 10, 40, 7);
        assert_eq!(row_at(area, 12, 0, 5, 11), Some(0));
        assert_eq!(row_at(area, 12, 0, 5, 15), Some(4));
        // Selected 9 scrolls the window to rows 5..10.
        assert_eq!(first_row(12, 9, 5), 5);
        assert_eq!(row_at(area, 12, 9, 5, 11), Some(5));
        assert_eq!(row_at(area, 12, 9, 5, 15), Some(9));
        assert_eq!(row_at(area, 12, 0, 5, 10), None, "border");
        assert_eq!(row_at(area, 3, 0, 5, 15), None, "below the last message");
        assert_eq!(row_at(Rect::default(), 3, 0, 0, 0), None);
    }

    fn draw(items: &[QueueItem], ui: &QueueUi, send: QueueSend, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| render(f, f.area(), items, ui, send))
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn render_lists_numbered_truncated_rows_with_state() {
        let host = Fake::with(&["primero", "un mensaje muy largo que no cabe en la fila"]);
        let items = visible(host.queue_items("c"));
        let text = draw(&items, &QueueUi::default(), QueueSend::Automatic, 30, 4);
        assert!(text.contains("Cola (2)"));
        assert!(text.contains(" 1 primero"));
        assert!(text.contains("en espera"));
        assert!(text.contains('…'), "long text is cut");
        assert!(text.contains("Alt+Q"), "hint to manage it");
    }

    #[test]
    fn render_marks_manual_mode_and_states() {
        let mut host = Fake::with(&["a", "b"]);
        let first = host.queue.items()[0].id;
        host.queue.send_now(first);
        let items = visible(host.queue_items("c"));
        let text = draw(&items, &QueueUi::default(), QueueSend::Manual, 50, 4);
        assert!(text.contains("manual: Alt+N"));
        assert!(text.contains("liberado"));
        assert!(text.contains("manual"));
    }

    #[test]
    fn render_empty_panel_says_so() {
        let text = draw(&[], &QueueUi::default(), QueueSend::Automatic, 30, 3);
        assert!(text.contains("Cola (0)"));
        assert!(text.contains("sin mensajes en cola"));
    }

    #[test]
    fn render_scrolls_to_keep_the_selection_visible() {
        let texts: Vec<String> = (1..=8).map(|n| format!("msg{n}")).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let host = Fake::with(&refs);
        let items = visible(host.queue_items("c"));
        let mut ui = QueueUi::default();
        ui.click(&items, 7, Instant::now());
        let text = draw(&items, &ui, QueueSend::Automatic, 30, 7);
        assert!(text.contains("msg8"));
        assert!(!text.contains("msg1 "), "first rows scrolled out");
    }
}
