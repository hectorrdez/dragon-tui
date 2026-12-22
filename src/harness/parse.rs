use super::model::{FeatureInfo, FeatureState, KanbanConfig};

/// Parse `history.md` rows (`id|slug|STATE|role|commit|commit_url`).
/// Skips blank lines, `#` comments and the `id|...` header. Extra columns are ignored.
pub fn parse_history(text: &str) -> Vec<FeatureInfo> {
    let mut rows = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("id|") {
            continue;
        }
        let cols: Vec<&str> = line.split('|').map(str::trim).collect();
        let id = cols[0];
        if id.is_empty() {
            continue;
        }
        let field = |i: usize| cols.get(i).copied().unwrap_or("");
        rows.push(FeatureInfo {
            id: id.to_string(),
            slug: field(1).to_string(),
            state: FeatureState::parse(field(2)),
            role: field(3).to_string(),
            commit: Some(field(4)).filter(|c| !c.is_empty()).map(str::to_string),
            title: None,
            board_stage: None,
            repo: String::new(),
        });
    }
    rows
}

/// Read the `title:` key from a feature file's leading `---` front-matter block.
pub fn parse_front_matter_title(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" {
            break;
        }
        if let Some(value) = line.strip_prefix("title:") {
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'').trim();
            return (!value.is_empty()).then(|| value.to_string());
        }
    }
    None
}

/// Parse `kanban.json`. Returns `None` only when the JSON itself is invalid.
pub fn parse_kanban(text: &str) -> Option<KanbanConfig> {
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Copied from the real .claude/history.md of this repo.
    const REAL_HISTORY: &str = "\
# Task state - managed by scripts. Do not edit by hand.
# Format per row: id|slug|state|role|commit|commit_url
# States: PENDING IN_PROCESS TESTING ENDED
# commit/commit_url are empty until set-commit.cjs records the ENDED commit.
id|slug|state|role|commit|commit_url
001|scaffold-workspace|ENDED|backend|b67734ea3174efcaa941fabf13d8c5614fb8a832|https://github.com/hectorrdez/dragon-tui/commit/b67734ea3174efcaa941fabf13d8c5614fb8a832
002|event-model|ENDED|backend|ed4fd8a|https://github.com/hectorrdez/dragon-tui/commit/ed4fd8a
004|layout-3-columnas|ENDED|backend|0f08f6b|https://github.com/hectorrdez/dragon-tui/commit/0f08f6b
005|chat-input|PENDING|backend||
016|harness-detect|PENDING|backend||
";

    #[test]
    fn real_history_rows_parse() {
        let rows = parse_history(REAL_HISTORY);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].id, "001");
        assert_eq!(rows[0].slug, "scaffold-workspace");
        assert_eq!(rows[0].state, FeatureState::Ended);
        assert_eq!(
            rows[0].commit.as_deref(),
            Some("b67734ea3174efcaa941fabf13d8c5614fb8a832")
        );
        assert_eq!(rows[2].commit.as_deref(), Some("0f08f6b"));
        assert_eq!(rows[3].state, FeatureState::Pending);
        assert_eq!(rows[3].commit, None);
        assert_eq!(rows[4].slug, "harness-detect");
    }

    #[test]
    fn tolerates_blank_lines_unknown_states_and_short_rows() {
        let text = "\n   \n# comment\n|||\n007|x|in_process|backend\n008|y|BLOCKED\n";
        let rows = parse_history(text);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].state, FeatureState::InProcess);
        assert_eq!(rows[0].role, "backend");
        assert_eq!(rows[0].commit, None);
        assert_eq!(rows[1].state, FeatureState::Other);
        assert_eq!(rows[1].role, "");
    }

    #[test]
    fn crlf_history_parses() {
        let rows = parse_history("001|a|ENDED|backend|abc|\r\n002|b|TESTING|backend||\r\n");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].state, FeatureState::Testing);
    }

    #[test]
    fn front_matter_title_reads_plain_and_quoted() {
        let plain = "---\nid: \"016\"\ntitle: Deteccion y modelo del harness\n---\n# Body\n";
        assert_eq!(
            parse_front_matter_title(plain).as_deref(),
            Some("Deteccion y modelo del harness")
        );
        assert_eq!(
            parse_front_matter_title("---\ntitle: \"Quoted\"\n---\n").as_deref(),
            Some("Quoted")
        );
    }

    #[test]
    fn front_matter_title_missing_or_outside_block() {
        assert_eq!(
            parse_front_matter_title("# No front matter\ntitle: nope\n"),
            None
        );
        assert_eq!(
            parse_front_matter_title("---\nid: \"1\"\n---\ntitle: late\n"),
            None
        );
        assert_eq!(parse_front_matter_title("---\ntitle:\n---\n"), None);
    }

    #[test]
    fn kanban_parses_stages_and_defaults_missing_fields() {
        let text = r#"{
  "backend": "plane",
  "projectIdentifier": "DRAGO",
  "titleFormat": "{id} {slug}",
  "stages": {
    "doing": { "id": "6395", "name": "En progreso" }
  },
  "labels": { "repo:dragon-tui": "4710" }
}"#;
        let cfg = parse_kanban(text).expect("valid json");
        assert_eq!(cfg.backend, "plane");
        assert_eq!(cfg.project_identifier, "DRAGO");
        assert_eq!(cfg.title_format, "{id} {slug}");
        assert_eq!(cfg.workspace, "");
        assert_eq!(cfg.stages["doing"].name, "En progreso");
        assert_eq!(cfg.stages["doing"].id, "6395");
    }

    #[test]
    fn kanban_empty_object_is_default() {
        assert_eq!(parse_kanban("{}"), Some(KanbanConfig::default()));
        assert_eq!(parse_kanban("not json"), None);
    }
}
