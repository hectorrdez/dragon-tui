//! Live watcher over a project's `.claude/` harness folder.
//!
//! Read-only: nothing here writes into the watched folder. Raw filesystem events
//! are coalesced on a plain OS thread (not the UI thread, not the tokio runtime),
//! so a change re-runs [`detect`] and sends only the state transitions out.

use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::thread;
use std::time::Duration;

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use super::model::{FeatureState, HarnessState};
use super::{FeatureInfo, detect};

/// Quiet period after the last raw event before the harness is re-read.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// A state transition observed in the harness between two reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessEvent {
    FeatureStateChanged {
        id: String,
        from: FeatureState,
        to: FeatureState,
    },
    FeatureAdded {
        id: String,
    },
    HandoffChanged {
        present: bool,
    },
}

/// Keeps the filesystem watches alive. Dropping it stops watching and ends the
/// background thread, which then closes the event receiver.
pub struct HarnessWatcher {
    _watcher: Option<RecommendedWatcher>,
}

impl HarnessWatcher {
    /// Watch `<dir>/.claude` (history.md, handoff.md) and `<dir>/.claude/features`
    /// non-recursively. Watching the parent folder catches atomic rewrites
    /// (write-temp-then-rename). Setup failures are tolerated: the watcher then
    /// simply never emits events, so the UI never fails because of it.
    pub fn spawn(dir: PathBuf) -> (Self, UnboundedReceiver<HarnessEvent>) {
        let (raw_tx, raw_rx) = std_mpsc::channel::<notify::Result<notify::Event>>();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let _ = raw_tx.send(res);
        })
        .ok()
        .map(|mut watcher| {
            let claude = dir.join(".claude");
            let _ = watcher.watch(&claude, RecursiveMode::NonRecursive);
            let _ = watcher.watch(&claude.join("features"), RecursiveMode::NonRecursive);
            watcher
        });

        // Read the baseline after the watches exist, so no change falls in the gap.
        let initial = detect(&dir).unwrap_or_default();
        let (tx, rx) = mpsc::unbounded_channel();
        thread::spawn(move || run(dir, initial, raw_rx, tx));

        (Self { _watcher: watcher }, rx)
    }
}

/// Background loop: wait for a raw event, coalesce bursts, re-read, diff, send.
fn run(
    dir: PathBuf,
    mut state: HarnessState,
    raw_rx: std_mpsc::Receiver<notify::Result<notify::Event>>,
    tx: UnboundedSender<HarnessEvent>,
) {
    while raw_rx.recv().is_ok() {
        loop {
            match raw_rx.recv_timeout(DEBOUNCE) {
                Ok(_) => continue,
                Err(std_mpsc::RecvTimeoutError::Timeout) => break,
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }

        let next = detect(&dir).unwrap_or_default();
        let events = diff_states(&state, &next);
        state = next;
        for event in events {
            if tx.send(event).is_err() {
                return; // receiver dropped: nobody is listening any more
            }
        }
    }
}

/// Transitions from `old` to `new`, in the order features appear in `new`,
/// then a handoff presence change if any. Features that disappear emit nothing.
pub fn diff_states(old: &HarnessState, new: &HarnessState) -> Vec<HarnessEvent> {
    let mut events = Vec::new();
    for feature in &new.features {
        match find_feature(old, &feature.id) {
            Some(prev) if prev.state != feature.state => {
                events.push(HarnessEvent::FeatureStateChanged {
                    id: feature.id.clone(),
                    from: prev.state,
                    to: feature.state,
                });
            }
            Some(_) => {}
            None => events.push(HarnessEvent::FeatureAdded {
                id: feature.id.clone(),
            }),
        }
    }

    let present = new.handoff.is_some();
    if old.handoff.is_some() != present {
        events.push(HarnessEvent::HandoffChanged { present });
    }
    events
}

fn find_feature<'a>(state: &'a HarnessState, id: &str) -> Option<&'a FeatureInfo> {
    state.features.iter().find(|f| f.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn feature(id: &str, state: FeatureState) -> FeatureInfo {
        FeatureInfo {
            id: id.to_string(),
            slug: format!("slug-{id}"),
            state,
            role: "backend".to_string(),
            commit: None,
            title: None,
            board_stage: None,
        }
    }

    fn harness(features: Vec<FeatureInfo>, handoff: Option<&str>) -> HarnessState {
        HarnessState {
            features,
            kanban: None,
            handoff: handoff.map(str::to_string),
        }
    }

    #[test]
    fn diff_identical_states_is_empty() {
        let s = harness(vec![feature("001", FeatureState::Ended)], Some("x"));
        assert!(diff_states(&s, &s.clone()).is_empty());
    }

    #[test]
    fn diff_reports_state_transition() {
        let old = harness(vec![feature("001", FeatureState::Pending)], None);
        let new = harness(vec![feature("001", FeatureState::InProcess)], None);
        assert_eq!(
            diff_states(&old, &new),
            vec![HarnessEvent::FeatureStateChanged {
                id: "001".into(),
                from: FeatureState::Pending,
                to: FeatureState::InProcess,
            }]
        );
    }

    #[test]
    fn diff_reports_added_feature_in_order() {
        let old = harness(vec![feature("001", FeatureState::Ended)], None);
        let new = harness(
            vec![
                feature("001", FeatureState::Ended),
                feature("002", FeatureState::Pending),
                feature("003", FeatureState::Pending),
            ],
            None,
        );
        assert_eq!(
            diff_states(&old, &new),
            vec![
                HarnessEvent::FeatureAdded { id: "002".into() },
                HarnessEvent::FeatureAdded { id: "003".into() },
            ]
        );
    }

    #[test]
    fn diff_ignores_removed_feature() {
        let old = harness(vec![feature("001", FeatureState::Ended)], None);
        let new = harness(vec![], None);
        assert!(diff_states(&old, &new).is_empty());
    }

    #[test]
    fn diff_reports_handoff_presence_only() {
        let none = harness(vec![], None);
        let some = harness(vec![], Some("## Next\n"));
        assert_eq!(
            diff_states(&none, &some),
            vec![HarnessEvent::HandoffChanged { present: true }]
        );
        assert_eq!(
            diff_states(&some, &none),
            vec![HarnessEvent::HandoffChanged { present: false }]
        );
        // Content change with the file still present is not a presence change.
        assert!(diff_states(&some, &harness(vec![], Some("other"))).is_empty());
    }

    /// Temp project dir with `.claude/`, removed on drop (even when a test panics).
    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "dragon-tui-watcher-{name}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join(".claude").join("features")).unwrap();
            Self(dir)
        }

        fn claude(&self) -> PathBuf {
            self.0.join(".claude")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const HISTORY_BEFORE: &str = "id|slug|state|role|commit|commit_url\n\
        001|scaffold|PENDING|backend||\n";
    const HISTORY_AFTER: &str = "id|slug|state|role|commit|commit_url\n\
        001|scaffold|ENDED|backend|abc123|\n";

    /// Write to a sibling temp file, then rename over the target (how the harness
    /// scripts rewrite files), so the watcher must catch a rename, not an in-place write.
    fn rewrite_atomic(path: &Path, text: &str) {
        let tmp = path.with_extension("md.tmp");
        fs::write(&tmp, text).unwrap();
        fs::rename(&tmp, path).unwrap();
    }

    #[tokio::test]
    async fn history_rewrite_emits_state_transition() {
        let fx = Fixture::new("history");
        fs::write(fx.claude().join("history.md"), HISTORY_BEFORE).unwrap();

        let (_watcher, mut rx) = HarnessWatcher::spawn(fx.0.clone());
        rewrite_atomic(&fx.claude().join("history.md"), HISTORY_AFTER);

        let deadline = Duration::from_secs(5);
        let started = Instant::now();
        let transition = loop {
            let remaining = deadline.saturating_sub(started.elapsed());
            let event = tokio::time::timeout(remaining, rx.recv())
                .await
                .expect("no harness event within 5s")
                .expect("watcher channel closed");
            if let HarnessEvent::FeatureStateChanged { .. } = event {
                break event;
            }
        };

        assert_eq!(
            transition,
            HarnessEvent::FeatureStateChanged {
                id: "001".into(),
                from: FeatureState::Pending,
                to: FeatureState::Ended,
            }
        );
    }
}
