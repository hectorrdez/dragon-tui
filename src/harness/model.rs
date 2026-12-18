use std::collections::BTreeMap;

use serde::Deserialize;

/// Feature state as written in `history.md`. Unknown states map to `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureState {
    Pending,
    InProcess,
    Testing,
    Ended,
    Other,
}

impl FeatureState {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_uppercase().as_str() {
            "PENDING" => Self::Pending,
            "IN_PROCESS" => Self::InProcess,
            "TESTING" => Self::Testing,
            "ENDED" => Self::Ended,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureInfo {
    pub id: String,
    pub slug: String,
    pub state: FeatureState,
    pub role: String,
    /// `None` until `set-commit.cjs` records a commit (empty column in history.md).
    pub commit: Option<String>,
    /// Front-matter `title` of `features/{id}_{slug}.md`, when the file is readable.
    pub title: Option<String>,
    /// Board stage key (a `stages` key of `kanban.json`, e.g. `testing`) of the
    /// card, when known. No local file records it yet, so it stays `None`.
    pub board_stage: Option<String>,
    /// Folder (relative to the workspace root) of the repo this feature belongs
    /// to. Empty in a plain single-harness project. In a workspace `id` is
    /// `label:NNN` so ids stay unique across repos.
    pub repo: String,
}

impl FeatureInfo {
    /// The id as written in `history.md` and in the feature file name.
    pub fn raw_id(&self) -> &str {
        self.id.rsplit(':').next().unwrap_or(&self.id)
    }

    /// Feature file path relative to the harness root (workspace root or project).
    pub fn file_rel(&self) -> String {
        let name = format!(".claude/features/{}_{}.md", self.raw_id(), self.slug);
        if self.repo.is_empty() {
            name
        } else {
            format!("{}/{name}", self.repo)
        }
    }
}

/// One board stage from `kanban.json`. Missing fields become empty strings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct KanbanStage {
    pub id: String,
    pub name: String,
}

/// Read-only view of `.claude/kanban.json`. Every field is optional in the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KanbanConfig {
    pub backend: String,
    pub base_url: String,
    pub workspace: String,
    pub project: String,
    pub project_name: String,
    pub project_identifier: String,
    pub repo: String,
    pub mode: String,
    pub assignee: String,
    pub title_format: String,
    pub stages: BTreeMap<String, KanbanStage>,
}

/// Everything the TUI reads from a project's `.claude/` folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HarnessState {
    pub features: Vec<FeatureInfo>,
    pub kanban: Option<KanbanConfig>,
    /// Raw text of `handoff.md`, when the file exists.
    pub handoff: Option<String>,
}
