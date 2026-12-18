//! Per-conversation message queue (feature 071).
//!
//! While an agent is busy, what the user sends waits here and is delivered one
//! message per turn, in order. The queue is pure data: the App (normal chat and
//! orchestrator conversations) and `Interact` (Enrage sessions) own the delivery.
//!
//! Public API for the management UI (feature 072): `MessageQueue::items`,
//! `edit`, `remove`, `move_to`, `move_by`, `clear` and `send_now`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Cap used when nothing else is configured.
pub const DEFAULT_MAX: usize = 10;
/// Selectable caps in Ajustes > Chat.
pub const MAX_CHOICES: [u8; 3] = [5, 10, 20];
/// Wait before an undelivered or just delivered head is tried again.
pub const RETRY: Duration = Duration::from_millis(750);

/// Suffix that flags a user message of the chat as still queued.
const MARK: &str = "\n\n*(en cola)*";

/// What happens to a message sent while the agent works (Ajustes > Chat).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueMode {
    /// Wait in the queue.
    #[default]
    Queue,
    /// Hand it to the agent at once, no queue.
    Direct,
}

impl QueueMode {
    pub fn step(self, step: isize) -> Self {
        let all = [Self::Queue, Self::Direct];
        let at = all.iter().position(|v| *v == self).unwrap_or(0) as isize;
        all[(at + step).rem_euclid(all.len() as isize) as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Queue => "cola",
            Self::Direct => "enviar directo",
        }
    }
}

/// Who releases the queued messages (Ajustes > Chat).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QueueSend {
    /// Delivered by themselves when the turn ends.
    #[default]
    Automatic,
    /// Only `send_now` (a key, feature 072) releases a message.
    Manual,
}

impl QueueSend {
    pub fn step(self, step: isize) -> Self {
        let all = [Self::Automatic, Self::Manual];
        let at = all.iter().position(|v| *v == self).unwrap_or(0) as isize;
        all[(at + step).rem_euclid(all.len() as isize) as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "automatico",
            Self::Manual => "manual",
        }
    }

    pub fn is_auto(self) -> bool {
        self == Self::Automatic
    }
}

/// When the queue panel shows above the input (Ajustes > Chat, feature 072).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuePanel {
    /// Always there, empty or not.
    Always,
    /// Only while something waits.
    #[default]
    OnlyWithQueue,
    /// Never drawn (the keys and the status bar still work).
    Hidden,
}

impl QueuePanel {
    pub fn step(self, step: isize) -> Self {
        let all = [Self::Always, Self::OnlyWithQueue, Self::Hidden];
        let at = all.iter().position(|v| *v == self).unwrap_or(0) as isize;
        all[(at + step).rem_euclid(all.len() as isize) as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Always => "siempre",
            Self::OnlyWithQueue => "solo con cola",
            Self::Hidden => "oculto",
        }
    }
}

/// `max` snapped to the nearest selectable cap (a hand-edited file may hold any).
pub fn snap_max(max: u8) -> u8 {
    MAX_CHOICES
        .iter()
        .copied()
        .find(|c| max <= *c)
        .unwrap_or(MAX_CHOICES[MAX_CHOICES.len() - 1])
}

/// Moves `max` by `step` through `MAX_CHOICES`, wrapping.
pub fn step_max(max: u8, step: isize) -> u8 {
    let at = MAX_CHOICES
        .iter()
        .position(|c| *c == snap_max(max))
        .unwrap_or(0) as isize;
    MAX_CHOICES[(at + step).rem_euclid(MAX_CHOICES.len() as isize) as usize]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    /// Waiting for the turn to end (or for `send_now` in manual mode).
    EnEspera,
    /// Handed to the adapter, delivery not confirmed yet.
    Enviando,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: u64,
    pub text: String,
    pub state: ItemState,
    /// App-generated (orchestrator feedback): not shown in the chat and never
    /// held back by manual mode.
    #[serde(default)]
    pub silent: bool,
    /// Released by `send_now`: goes out even in manual mode.
    #[serde(default)]
    pub released: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueFull(pub usize);

impl std::fmt::Display for QueueFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cola llena ({} mensajes)", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageQueue {
    items: Vec<QueueItem>,
    next_id: u64,
    #[serde(skip, default = "default_max")]
    max: usize,
}

fn default_max() -> usize {
    DEFAULT_MAX
}

impl Default for MessageQueue {
    fn default() -> Self {
        Self::new(DEFAULT_MAX)
    }
}

impl MessageQueue {
    pub fn new(max: usize) -> Self {
        Self {
            items: Vec::new(),
            next_id: 1,
            max,
        }
    }

    #[allow(dead_code)] // API for feature 072
    pub fn max(&self) -> usize {
        self.max
    }

    /// Changes the cap; items already queued are kept.
    pub fn set_max(&mut self, max: usize) {
        self.max = max;
    }

    #[allow(dead_code)] // API for feature 072
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.items.len() >= self.max
    }

    pub fn items(&self) -> &[QueueItem] {
        &self.items
    }

    pub fn get(&self, id: u64) -> Option<&QueueItem> {
        self.items.iter().find(|i| i.id == id)
    }

    /// Appends `text`; fails when the cap is reached.
    pub fn push(&mut self, text: &str, silent: bool) -> Result<u64, QueueFull> {
        if self.is_full() {
            return Err(QueueFull(self.max));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.items.push(QueueItem {
            id,
            text: text.to_string(),
            state: ItemState::EnEspera,
            silent,
            released: false,
        });
        Ok(id)
    }

    /// The item being delivered, if any.
    pub fn in_flight(&self) -> Option<&QueueItem> {
        self.items.iter().find(|i| i.state == ItemState::Enviando)
    }

    /// Oldest waiting item that may go out now. Nothing while one is in flight
    /// (one message per turn). Manual mode only lets silent or released items out.
    pub fn next_ready(&self, auto: bool) -> Option<&QueueItem> {
        if self.in_flight().is_some() {
            return None;
        }
        self.items.iter().find(|i| i.silent || i.released || auto)
    }

    /// Marks the next ready item as in flight and returns a copy of it.
    pub fn begin_send(&mut self, auto: bool) -> Option<QueueItem> {
        let id = self.next_ready(auto)?.id;
        let item = self.items.iter_mut().find(|i| i.id == id)?;
        item.state = ItemState::Enviando;
        Some(item.clone())
    }

    /// Delivery confirmed: the in-flight item leaves the queue.
    pub fn confirm_inflight(&mut self) -> Option<QueueItem> {
        let at = self
            .items
            .iter()
            .position(|i| i.state == ItemState::Enviando)?;
        Some(self.items.remove(at))
    }

    /// The adapter was busy: the in-flight item goes back to waiting, in place.
    pub fn fail_inflight(&mut self) -> Option<QueueItem> {
        let item = self
            .items
            .iter_mut()
            .find(|i| i.state == ItemState::Enviando)?;
        item.state = ItemState::EnEspera;
        Some(item.clone())
    }

    /// Delivery failed for good: the in-flight item is dropped, the rest stays.
    pub fn drop_inflight(&mut self) -> Option<QueueItem> {
        self.confirm_inflight()
    }

    /// Every in-flight item goes back to waiting (lost ack, reopened session).
    pub fn reset_inflight(&mut self) {
        for item in &mut self.items {
            item.state = ItemState::EnEspera;
        }
    }

    /// Replaces the text of a waiting item. Blank text is refused.
    pub fn edit(&mut self, id: u64, text: &str) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        match self
            .items
            .iter_mut()
            .find(|i| i.id == id && i.state == ItemState::EnEspera)
        {
            Some(item) => {
                item.text = text.to_string();
                true
            }
            None => false,
        }
    }

    /// Removes a waiting item.
    pub fn remove(&mut self, id: u64) -> Option<QueueItem> {
        let at = self
            .items
            .iter()
            .position(|i| i.id == id && i.state == ItemState::EnEspera)?;
        Some(self.items.remove(at))
    }

    /// Moves a waiting item to position `index` (clamped).
    pub fn move_to(&mut self, id: u64, index: usize) -> bool {
        let Some(at) = self
            .items
            .iter()
            .position(|i| i.id == id && i.state == ItemState::EnEspera)
        else {
            return false;
        };
        let item = self.items.remove(at);
        self.items.insert(index.min(self.items.len()), item);
        true
    }

    /// Moves a waiting item `delta` places (negative = earlier).
    pub fn move_by(&mut self, id: u64, delta: isize) -> bool {
        let Some(at) = self.items.iter().position(|i| i.id == id) else {
            return false;
        };
        let target = (at as isize + delta).clamp(0, self.items.len() as isize - 1);
        self.move_to(id, target as usize)
    }

    /// Drops every waiting item (the in-flight one stays) and returns them.
    pub fn clear(&mut self) -> Vec<QueueItem> {
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items)
            .into_iter()
            .partition(|i| i.state == ItemState::Enviando);
        self.items = kept;
        gone
    }

    /// Releases a waiting item: it goes to the front and leaves even in manual
    /// mode, as soon as no other message is in flight.
    pub fn send_now(&mut self, id: u64) -> bool {
        let Some(at) = self
            .items
            .iter()
            .position(|i| i.id == id && i.state == ItemState::EnEspera)
        else {
            return false;
        };
        let mut item = self.items.remove(at);
        item.released = true;
        let front = self
            .items
            .iter()
            .position(|i| i.state == ItemState::EnEspera)
            .unwrap_or(self.items.len());
        self.items.insert(front, item);
        true
    }

    /// Copy without the app-generated items: they only make sense in this run.
    pub fn without_silent(&self) -> Self {
        Self {
            items: self.items.iter().filter(|i| !i.silent).cloned().collect(),
            next_id: self.next_id,
            max: self.max,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Reads a saved queue; what was in flight when it was saved waits again.
    pub fn from_json(text: &str, max: usize) -> Option<Self> {
        let mut queue: Self = serde_json::from_str(text).ok()?;
        queue.max = max;
        queue.reset_inflight();
        Some(queue)
    }
}

/// The queues of many conversations plus the pause before a retry.
#[derive(Debug)]
pub struct QueueSet {
    queues: HashMap<String, MessageQueue>,
    wait: HashMap<String, Instant>,
    /// Pause after a delivery or a busy answer before the next attempt.
    pub retry: Duration,
}

impl Default for QueueSet {
    fn default() -> Self {
        Self {
            queues: HashMap::new(),
            wait: HashMap::new(),
            retry: RETRY,
        }
    }
}

impl QueueSet {
    pub fn get(&self, id: &str) -> Option<&MessageQueue> {
        self.queues.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut MessageQueue> {
        self.queues.get_mut(id)
    }

    /// Queue of `id` with its cap set to `max`, created when missing.
    pub fn entry(&mut self, id: &str, max: usize) -> &mut MessageQueue {
        let queue = self
            .queues
            .entry(id.to_string())
            .or_insert_with(|| MessageQueue::new(max));
        queue.set_max(max);
        queue
    }

    pub fn insert(&mut self, id: &str, queue: MessageQueue) {
        self.queues.insert(id.to_string(), queue);
    }

    pub fn remove(&mut self, id: &str) -> Option<MessageQueue> {
        self.wait.remove(id);
        self.queues.remove(id)
    }

    /// Ids whose queue holds something.
    pub fn pending_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .queues
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    #[cfg(test)]
    pub fn len(&self, id: &str) -> usize {
        self.queues.get(id).map_or(0, MessageQueue::len)
    }

    /// Starts the pause before the next attempt on `id`.
    pub fn hold(&mut self, id: &str) {
        if self.retry.is_zero() {
            self.wait.remove(id);
        } else {
            self.wait
                .insert(id.to_string(), Instant::now() + self.retry);
        }
    }

    /// False while the pause set by `hold` has not passed.
    pub fn is_open(&self, id: &str) -> bool {
        self.wait.get(id).is_none_or(|t| Instant::now() >= *t)
    }
}

/// A chat line that can hold a user message (normal chat or Enrage chat).
pub trait UserLine {
    fn user_text(&self) -> Option<&str>;
    fn set_user_text(&mut self, text: String);
}

/// `text` as shown while it waits in the queue.
pub fn marked(text: &str) -> String {
    format!("{text}{MARK}")
}

fn base(text: &str) -> Option<&str> {
    text.strip_suffix(MARK)
}

fn position<T: UserLine>(chat: &[T], text: &str, want_marked: bool, last: bool) -> Option<usize> {
    let hit = |l: &T| {
        l.user_text().is_some_and(|t| match base(t) {
            Some(b) => want_marked && b == text,
            None => !want_marked && t == text,
        })
    };
    if last {
        chat.iter().rposition(hit)
    } else {
        chat.iter().position(hit)
    }
}

/// Flags the newest plain user line equal to `text` as queued (busy answer).
pub fn show_mark<T: UserLine>(chat: &mut [T], text: &str) -> bool {
    match position(chat, text, false, true) {
        Some(at) => {
            chat[at].set_user_text(marked(text));
            true
        }
        None => false,
    }
}

/// Removes the queued flag of the oldest marked line equal to `text` (delivered).
pub fn clear_mark<T: UserLine>(chat: &mut [T], text: &str) -> bool {
    match position(chat, text, true, false) {
        Some(at) => {
            chat[at].set_user_text(text.to_string());
            true
        }
        None => false,
    }
}

/// Rewrites the oldest marked line equal to `old` with `new` (edited item).
pub fn rewrite_marked<T: UserLine>(chat: &mut [T], old: &str, new: &str) -> bool {
    match position(chat, old, true, false) {
        Some(at) => {
            chat[at].set_user_text(marked(new));
            true
        }
        None => false,
    }
}

/// Removes the oldest marked line equal to `text` (item removed or cleared).
pub fn remove_marked<T: UserLine>(chat: &mut Vec<T>, text: &str) -> bool {
    match position(chat, text, true, false) {
        Some(at) => {
            chat.remove(at);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Line(String);

    impl UserLine for Line {
        fn user_text(&self) -> Option<&str> {
            Some(&self.0)
        }
        fn set_user_text(&mut self, text: String) {
            self.0 = text;
        }
    }

    fn texts(q: &MessageQueue) -> Vec<&str> {
        q.items().iter().map(|i| i.text.as_str()).collect()
    }

    #[test]
    fn fifo_one_message_per_turn() {
        let mut q = MessageQueue::new(10);
        q.push("uno", false).unwrap();
        q.push("dos", false).unwrap();
        assert_eq!(q.begin_send(true).unwrap().text, "uno");
        assert!(q.begin_send(true).is_none(), "one in flight at a time");
        assert_eq!(q.confirm_inflight().unwrap().text, "uno");
        assert_eq!(q.begin_send(true).unwrap().text, "dos");
    }

    #[test]
    fn cap_refuses_extra_messages() {
        let mut q = MessageQueue::new(2);
        q.push("a", false).unwrap();
        q.push("b", false).unwrap();
        assert_eq!(q.push("c", false), Err(QueueFull(2)));
        q.set_max(3);
        assert!(q.push("c", false).is_ok());
    }

    #[test]
    fn busy_answer_keeps_the_message_in_place() {
        let mut q = MessageQueue::new(10);
        q.push("uno", false).unwrap();
        q.push("dos", false).unwrap();
        q.begin_send(true).unwrap();
        assert_eq!(q.fail_inflight().unwrap().state, ItemState::EnEspera);
        assert_eq!(texts(&q), ["uno", "dos"]);
        assert_eq!(q.begin_send(true).unwrap().text, "uno");
    }

    #[test]
    fn hard_failure_drops_only_that_message() {
        let mut q = MessageQueue::new(10);
        q.push("mala", false).unwrap();
        q.push("buena", false).unwrap();
        q.begin_send(true).unwrap();
        assert_eq!(q.drop_inflight().unwrap().text, "mala");
        assert_eq!(texts(&q), ["buena"]);
    }

    #[test]
    fn edit_remove_move_clear() {
        let mut q = MessageQueue::new(10);
        let a = q.push("a", false).unwrap();
        let b = q.push("b", false).unwrap();
        let c = q.push("c", false).unwrap();
        assert!(q.edit(a, "A"));
        assert!(!q.edit(a, "  "), "blank refused");
        assert!(q.move_to(c, 0));
        assert_eq!(texts(&q), ["c", "A", "b"]);
        assert!(q.move_by(c, 1));
        assert_eq!(texts(&q), ["A", "c", "b"]);
        assert!(q.move_by(b, -5), "clamped");
        assert_eq!(texts(&q), ["b", "A", "c"]);
        assert_eq!(q.remove(a).unwrap().text, "A");
        assert!(q.remove(a).is_none());
        assert_eq!(q.clear().len(), 2);
        assert!(q.is_empty());
    }

    #[test]
    fn in_flight_item_is_not_editable_or_clearable() {
        let mut q = MessageQueue::new(10);
        let a = q.push("a", false).unwrap();
        q.push("b", false).unwrap();
        q.begin_send(true).unwrap();
        assert!(!q.edit(a, "x"));
        assert!(q.remove(a).is_none());
        assert!(!q.move_to(a, 1));
        assert_eq!(q.clear().len(), 1);
        assert_eq!(texts(&q), ["a"]);
    }

    #[test]
    fn manual_mode_waits_for_send_now() {
        let mut q = MessageQueue::new(10);
        let a = q.push("a", false).unwrap();
        let b = q.push("b", false).unwrap();
        q.push("sys", true).unwrap();
        assert_eq!(q.next_ready(false).unwrap().text, "sys", "silent goes out");
        q.begin_send(false).unwrap();
        q.confirm_inflight();
        assert!(q.next_ready(false).is_none());
        assert!(q.send_now(b));
        assert_eq!(texts(&q), ["b", "a"]);
        assert_eq!(q.begin_send(false).unwrap().text, "b");
        assert!(!q.send_now(b), "already in flight");
        assert!(q.get(a).is_some());
    }

    #[test]
    fn json_round_trip_resets_what_was_in_flight() {
        let mut q = MessageQueue::new(10);
        q.push("a", false).unwrap();
        q.push("b", true).unwrap();
        q.begin_send(true).unwrap();
        let back = MessageQueue::from_json(&q.to_json(), 5).unwrap();
        assert_eq!(back.max(), 5);
        assert_eq!(texts(&back), ["a", "b"]);
        assert!(back.in_flight().is_none());
        assert!(back.items()[1].silent);
        assert!(MessageQueue::from_json("no json", 5).is_none());
    }

    #[test]
    fn options_step_and_snap() {
        assert_eq!(QueueMode::Queue.step(1), QueueMode::Direct);
        assert_eq!(QueueMode::Queue.step(-1), QueueMode::Direct);
        assert_eq!(QueueSend::Automatic.step(1), QueueSend::Manual);
        assert_eq!(QueueSend::Manual.step(1), QueueSend::Automatic);
        assert_eq!(step_max(5, 1), 10);
        assert_eq!(step_max(20, 1), 5);
        assert_eq!(step_max(5, -1), 20);
        assert_eq!(snap_max(0), 5);
        assert_eq!(snap_max(7), 10);
        assert_eq!(snap_max(99), 20);
    }

    #[test]
    fn set_pauses_between_attempts() {
        let mut set = QueueSet::default();
        assert!(set.is_open("a"));
        set.hold("a");
        assert!(!set.is_open("a"));
        set.retry = Duration::ZERO;
        set.hold("a");
        assert!(set.is_open("a"));
        set.entry("a", 3).push("x", false).unwrap();
        assert_eq!(set.pending_ids(), ["a"]);
        assert_eq!(set.len("a"), 1);
        set.remove("a");
        assert!(set.pending_ids().is_empty());
    }

    #[test]
    fn marks_follow_the_queued_line() {
        let mut chat = vec![Line("hola".into()), Line("hola".into())];
        assert!(show_mark(&mut chat, "hola"));
        assert_eq!(chat[1].0, marked("hola"), "newest plain line");
        assert!(rewrite_marked(&mut chat, "hola", "adios"));
        assert_eq!(chat[1].0, marked("adios"));
        assert!(clear_mark(&mut chat, "adios"));
        assert_eq!(chat[1].0, "adios");
        assert!(show_mark(&mut chat, "adios"));
        assert!(remove_marked(&mut chat, "adios"));
        assert_eq!(chat.len(), 1);
        assert!(!remove_marked(&mut chat, "adios"));
    }
}
