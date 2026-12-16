//! Read-only model of a project's dev harness (`.claude/`).
//! Nothing here writes to the project; the harness scripts own those files.

mod model;
mod parse;
pub mod watcher;

use std::fs;
use std::path::{Path, PathBuf};

#[allow(unused_imports)]
pub use model::{FeatureInfo, FeatureState, HarnessState, KanbanConfig, KanbanStage};

/// Detect a harness in `dir`. Returns `None` when `<dir>/.claude/history.md` is missing or unreadable.
/// Missing optional files (features, kanban.json, handoff.md) are tolerated.
pub fn detect(dir: &Path) -> Option<HarnessState> {
    let claude = dir.join(".claude");
    let history = fs::read_to_string(claude.join("history.md")).ok()?;

    let mut features = parse::parse_history(&history);
    for feature in &mut features {
        feature.title = find_feature_file(&claude.join("features"), &feature.id)
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| parse::parse_front_matter_title(&text));
    }

    let kanban = fs::read_to_string(claude.join("kanban.json"))
        .ok()
        .and_then(|text| parse::parse_kanban(&text));
    let handoff = fs::read_to_string(claude.join("handoff.md")).ok();

    Some(HarnessState {
        features,
        kanban,
        handoff,
    })
}

/// First `features/{id}_*.md` in name order.
fn find_feature_file(features_dir: &Path, id: &str) -> Option<PathBuf> {
    let prefix = format!("{id}_");
    let mut matches: Vec<PathBuf> = fs::read_dir(features_dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.extension().and_then(|e| e.to_str()) == Some("md")
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Temp project dir, removed on drop (even when a test panics).
    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "dragon-tui-harness-{name}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join(".claude")).unwrap();
            Self(dir)
        }

        fn write(&self, rel: &str, text: &str) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn detect_returns_none_without_history() {
        let fx = Fixture::new("no-history");
        fx.write(".claude/notes.md", "# notes\n");
        assert!(detect(&fx.0).is_none());
    }

    #[test]
    fn detect_returns_none_for_plain_folder() {
        let dir =
            std::env::temp_dir().join(format!("dragon-tui-harness-plain-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(detect(&dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_loads_features_kanban_and_handoff() {
        let fx = Fixture::new("full");
        fx.write(
            ".claude/history.md",
            "# Task state\nid|slug|state|role|commit|commit_url\n\
             001|scaffold-workspace|ENDED|backend|b67734e|https://example/commit/b67734e\n\
             002|event-model|IN_PROCESS|backend||\n\
             003|session-store|TESTING|backend||\n\
             004|layout|PENDING|backend||\n\
             005|odd|WHATEVER|frontend||\n",
        );
        fx.write(
            ".claude/features/001_scaffold-workspace.md",
            "---\nid: \"001\"\nslug: scaffold-workspace\ntitle: Scaffold del workspace\n---\n\n# Body\n",
        );
        fx.write(
            ".claude/features/002_event-model.md",
            "---\ntitle: 'Modelo de eventos'\n---\n",
        );
        fx.write(
            ".claude/kanban.json",
            r#"{"backend":"plane","mode":"harness"}"#,
        );
        fx.write(".claude/handoff.md", "## Next\nrun tests\n");

        let state = detect(&fx.0).expect("harness present");

        assert_eq!(state.features.len(), 5);
        let f1 = &state.features[0];
        assert_eq!(f1.id, "001");
        assert_eq!(f1.slug, "scaffold-workspace");
        assert_eq!(f1.state, FeatureState::Ended);
        assert_eq!(f1.role, "backend");
        assert_eq!(f1.commit.as_deref(), Some("b67734e"));
        assert_eq!(f1.title.as_deref(), Some("Scaffold del workspace"));

        assert_eq!(state.features[1].state, FeatureState::InProcess);
        assert_eq!(state.features[1].commit, None);
        assert_eq!(
            state.features[1].title.as_deref(),
            Some("Modelo de eventos")
        );
        assert_eq!(state.features[2].state, FeatureState::Testing);
        assert_eq!(state.features[3].state, FeatureState::Pending);
        assert_eq!(state.features[3].title, None);
        assert_eq!(state.features[4].state, FeatureState::Other);

        let kanban = state.kanban.expect("kanban parsed");
        assert_eq!(kanban.backend, "plane");
        assert_eq!(kanban.mode, "harness");
        assert_eq!(kanban.base_url, "");

        assert_eq!(state.handoff.as_deref(), Some("## Next\nrun tests\n"));
    }

    #[test]
    fn detect_tolerates_missing_optional_files() {
        let fx = Fixture::new("minimal");
        fx.write(
            ".claude/history.md",
            "id|slug|state|role|commit|url\n001|a|ENDED|backend|abc|\n",
        );

        let state = detect(&fx.0).expect("harness present");
        assert_eq!(state.features.len(), 1);
        assert_eq!(state.features[0].title, None);
        assert!(state.kanban.is_none());
        assert!(state.handoff.is_none());
    }

    #[test]
    fn detect_ignores_invalid_kanban_json() {
        let fx = Fixture::new("bad-kanban");
        fx.write(".claude/history.md", "001|a|PENDING|backend||\n");
        fx.write(".claude/kanban.json", "{ not json");

        let state = detect(&fx.0).expect("harness present");
        assert!(state.kanban.is_none());
    }
}
