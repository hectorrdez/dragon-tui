//! Read-only model of a project's dev harness (`.claude/`).
//! Nothing here writes to the project; the harness scripts own those files.

mod model;
mod parse;
pub mod watcher;

use std::fs;
use std::path::{Path, PathBuf};

#[allow(unused_imports)]
pub use model::{FeatureInfo, FeatureState, HarnessState, KanbanConfig, KanbanStage};

/// Detect a harness in `dir`: the project's own, else (workspace mode) the
/// harnesses of the repos below an orchestrator folder.
pub fn detect(dir: &Path) -> Option<HarnessState> {
    detect_project(dir).or_else(|| detect_workspace(dir))
}

/// Harness of a single project (`<dir>/.claude/history.md`). Returns `None`
/// when that file is missing or unreadable. Missing optional files (features,
/// kanban.json, handoff.md) are tolerated.
fn detect_project(dir: &Path) -> Option<HarnessState> {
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

/// Folder names (sorted) of the repos below `dir` that carry their own harness,
/// when `dir` is an orchestrator root: no harness of its own but an `AGENTS.md`
/// or `CLAUDE.md`. Hidden folders are skipped. Empty when `dir` is not one.
pub fn workspace_repos(dir: &Path) -> Vec<String> {
    if dir.join(".claude").join("history.md").is_file()
        || !(dir.join("AGENTS.md").is_file() || dir.join("CLAUDE.md").is_file())
    {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut repos: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(is_real_dir)
        .filter(|e| e.path().join(".claude").join("history.md").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    repos.sort();
    repos
}

/// A plain directory: symlinks, junctions and other reparse points are
/// skipped so a repo folder can never lead outside the workspace root.
fn is_real_dir(entry: &fs::DirEntry) -> bool {
    let Ok(kind) = entry.file_type() else {
        return false;
    };
    if !kind.is_dir() || kind.is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if entry
            .metadata()
            .map_or(true, |m| m.file_attributes() & REPARSE_POINT != 0)
        {
            return false;
        }
    }
    true
}

/// Short per-repo labels: the folder names without their shared prefix
/// (`server-mc-nazaret-backend` -> `backend`), never empty and never repeated
/// (any clash falls back to the full folder name, which is unique on disk).
fn repo_labels(repos: &[String]) -> Vec<String> {
    let first = repos.first().map(String::as_str).unwrap_or("");
    let mut prefix_len = first.len();
    for name in repos {
        prefix_len = first
            .bytes()
            .zip(name.bytes())
            .take(prefix_len)
            .take_while(|(a, b)| a == b)
            .count();
    }
    while !first.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }
    // Cut at the last '-' so labels are whole words.
    let cut = first[..prefix_len].rfind('-').map_or(0, |i| i + 1);
    let labels: Vec<String> = repos
        .iter()
        .map(|name| match &name[cut..] {
            "" => name.clone(),
            label => label.replace(':', "_"),
        })
        .collect();
    labels
        .iter()
        .zip(repos)
        .map(|(label, name)| {
            if labels.iter().filter(|l| *l == label).count() > 1 {
                name.replace(':', "_")
            } else {
                label.clone()
            }
        })
        .collect()
}

/// Features of every repo below an orchestrator root, one pipeline. Ids become
/// `label:NNN`. Kanban: the root's `kanban.json`, else the stages of the repos'
/// (first repo wins per key). Handoff: the root's (`.claude/` or `.agents/`)
/// plus each repo's, each under a `## <folder>` header when there is more than one.
fn detect_workspace(dir: &Path) -> Option<HarnessState> {
    let repos = workspace_repos(dir);
    if repos.is_empty() {
        return None;
    }
    let labels = repo_labels(&repos);
    let mut features = Vec::new();
    let mut kanban = fs::read_to_string(dir.join(".claude").join("kanban.json"))
        .ok()
        .and_then(|text| parse::parse_kanban(&text));
    let root_kanban = kanban.is_some();
    let mut handoffs: Vec<(String, String)> = [".claude", ".agents"]
        .iter()
        .find_map(|d| fs::read_to_string(dir.join(d).join("handoff.md")).ok())
        .map(|text| (".".to_string(), text))
        .into_iter()
        .collect();
    for (repo, label) in repos.iter().zip(&labels) {
        let Some(state) = detect_project(&dir.join(repo)) else {
            continue;
        };
        for mut feature in state.features {
            feature.id = format!("{label}:{}", feature.id);
            feature.repo = repo.clone();
            features.push(feature);
        }
        if !root_kanban && let Some(own) = state.kanban {
            match &mut kanban {
                None => kanban = Some(own),
                Some(merged) => {
                    for (key, stage) in own.stages {
                        merged.stages.entry(key).or_insert(stage);
                    }
                }
            }
        }
        if let Some(text) = state.handoff {
            handoffs.push((repo.clone(), text));
        }
    }
    let handoff = match handoffs.len() {
        0 => None,
        1 => handoffs.pop().map(|(_, text)| text),
        _ => Some(
            handoffs
                .iter()
                .map(|(name, text)| format!("## {name}\n{text}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    };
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

    #[test]
    fn detect_workspace_aggregates_child_harnesses() {
        let fx = Fixture::new("workspace");
        fs::remove_dir_all(fx.0.join(".claude")).unwrap();
        fx.write("AGENTS.md", "# orquestador\n");
        fx.write(".claude/handoff.md", "nota\n");
        fx.write(
            "srv-api/.claude/history.md",
            "001|login|PENDING|backend||\n",
        );
        fx.write(
            "srv-api/.claude/features/001_login.md",
            "---\ntitle: Login\n---\n",
        );
        fx.write(
            "srv-web/.claude/history.md",
            "001|shell|IN_PROCESS|frontend||\n",
        );
        fx.write("_backup/readme.md", "x");

        let state = detect(&fx.0).expect("workspace harness");
        let ids: Vec<&str> = state.features.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["api:001", "web:001"]);
        assert_eq!(state.features[0].repo, "srv-api");
        assert_eq!(state.features[0].raw_id(), "001");
        assert_eq!(
            state.features[0].file_rel(),
            "srv-api/.claude/features/001_login.md"
        );
        assert_eq!(state.features[1].state, FeatureState::InProcess);
        assert_eq!(state.handoff.as_deref(), Some("nota\n"));
    }

    #[test]
    fn workspace_needs_an_orchestrator_file_and_no_own_harness() {
        let fx = Fixture::new("ws-guard");
        fs::remove_dir_all(fx.0.join(".claude")).unwrap();
        fx.write("a/.claude/history.md", "001|x|PENDING|backend||\n");
        assert!(detect(&fx.0).is_none(), "no AGENTS.md/CLAUDE.md");
        fx.write("CLAUDE.md", "x");
        assert!(detect(&fx.0).is_some());
        fx.write(".claude/history.md", "009|own|PENDING|backend||\n");
        let own = detect(&fx.0).unwrap();
        assert_eq!(own.features[0].id, "009", "own harness wins");
    }

    #[test]
    fn repo_labels_drop_the_shared_prefix() {
        let names: Vec<String> = [
            "server-x-backend",
            "server-x-backend-testing",
            "server-x-web",
        ]
        .map(String::from)
        .into();
        assert_eq!(repo_labels(&names), ["backend", "backend-testing", "web"]);
        assert_eq!(repo_labels(&["solo".to_string()]), ["solo"]);
        // Labels never repeat: a clash falls back to the folder names.
        let clash: Vec<String> = ["p-x", "p-x-"].map(String::from).into();
        let labels = repo_labels(&clash);
        assert_ne!(labels[0], labels[1]);
    }

    #[test]
    fn workspace_mirrors_a_mc_nazaret_like_folder() {
        let fx = Fixture::new("mc-like");
        fs::remove_dir_all(fx.0.join(".claude")).unwrap();
        fx.write("AGENTS.md", "# orquestador\n");
        fx.write("CLAUDE.md", "@AGENTS.md\n");
        fx.write(".claude/handoff.md", "root note\n");
        let repos = [
            "server-mc-backend",
            "server-mc-backend-testing",
            "server-mc-frontend",
            "server-mc-frontend-testing",
        ];
        for (n, repo) in repos.iter().enumerate() {
            let rows: String = (1..=n + 1)
                .map(|i| format!("{i:03}|f{i}|ENDED|backend|abc|\n"))
                .collect();
            fx.write(&format!("{repo}/.claude/history.md"), &rows);
        }
        fx.write(
            "server-mc-frontend/.claude/history.md",
            "001|a|ENDED|frontend|abc|\n002|b|IN_PROCESS|frontend||\n003|c|PENDING|frontend||\n",
        );
        fx.write("server-mc-frontend/.claude/handoff.md", "fe note\n");
        fx.write(
            "server-mc-backend/.claude/kanban.json",
            "{\"stages\":{\"doing\":{\"id\":\"1\",\"name\":\"Doing\"}}}",
        );
        fx.write("_backup/old.txt", "x");

        let state = detect(&fx.0).expect("workspace");
        assert_eq!(state.features.len(), 1 + 2 + 3 + 4);
        let mut ids: Vec<&str> = state.features.iter().map(|f| f.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 10, "ids unique across repos");
        assert!(ids.contains(&"frontend-testing:004"));
        let handoff = state.handoff.unwrap();
        assert!(
            handoff.contains("## .\nroot note")
                && handoff.contains("## server-mc-frontend\nfe note")
        );
        assert!(state.kanban.unwrap().stages.contains_key("doing"));
    }

    #[test]
    fn folder_without_any_harness_is_none() {
        let fx = Fixture::new("no-harness");
        fs::remove_dir_all(fx.0.join(".claude")).unwrap();
        fx.write("AGENTS.md", "x");
        fx.write("sub/readme.md", "x");
        assert!(detect(&fx.0).is_none());
    }

    #[test]
    fn workspace_repos_skip_symlinked_folders() {
        let fx = Fixture::new("ws-link");
        fs::remove_dir_all(fx.0.join(".claude")).unwrap();
        fx.write("AGENTS.md", "x");
        fx.write("real/.claude/history.md", "001|x|PENDING|backend||\n");
        let outside = Fixture::new("ws-link-outside");
        outside.write("evil/.claude/history.md", "001|x|PENDING|backend||\n");
        let target = outside.0.join("evil");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&target, fx.0.join("linked")).is_ok();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, fx.0.join("linked")).is_ok();
        // Symlink creation may need privileges (Windows); the guard is checked when it works.
        let _ = linked;
        assert_eq!(workspace_repos(&fx.0), ["real"]);
    }
}
