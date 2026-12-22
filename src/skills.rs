//! Skill discovery for the `/` dropdown of the chat input (feature 047).
//!
//! Discovery is pure (directories in, `Vec<Skill>` out) so it can be tested with
//! temp dirs; `SkillCache` runs it on a worker thread, once per (agent, cwd).
//! Menu interaction lives in `app.rs`; rendering is here.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::dialog::AgentKind;
use crate::icons::{self, Icon};
use crate::theme;

/// Invocation prefix per agent. Codex uses `$name` for direct skill invocation.
const PREFIX_CLAUDE: char = '/';
const PREFIX_CODEX: char = '$';
const PREFIX_PI: char = '/';
const PREFIX_OPENCODE: char = '/';

const SKILL_FILE: &str = "SKILL.md";
/// Plugin skills are `plugins/<...>/skills/<name>/SKILL.md`; bound the walk.
const PLUGIN_MAX_DEPTH: usize = 8;
const MAX_ROWS: usize = 8;
pub const FOOTER: &str = "↑↓ mover · Enter/Tab insertar · Esc cerrar";

/// Where a skill was found. Lower variants lose against earlier ones on a name clash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Local,
    Global,
    Plugin,
}

impl Origin {
    pub fn label(self) -> &'static str {
        match self {
            Origin::Local => "local",
            Origin::Global => "global",
            Origin::Plugin => "plugin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub origin: Origin,
}

/// Agent whose skill folders `agent` reads: Strata uses the Claude Code set (063).
pub fn skill_source(agent: AgentKind) -> AgentKind {
    match agent {
        AgentKind::Strata => AgentKind::ClaudeCode,
        other => other,
    }
}

/// Invocation prefix of `agent`.
pub fn prefix(agent: AgentKind) -> Option<char> {
    match agent {
        AgentKind::Strata => Some(PREFIX_CLAUDE),
        AgentKind::ClaudeCode => Some(PREFIX_CLAUDE),
        AgentKind::Codex => Some(PREFIX_CODEX),
        AgentKind::Pi => Some(PREFIX_PI),
        AgentKind::Opencode => Some(PREFIX_OPENCODE),
    }
}

/// Agent for a `SessionMeta::agent` id.
pub fn agent_from_id(id: &str) -> Option<AgentKind> {
    AgentKind::ALL.into_iter().find(|a| a.id() == id)
}

/// User home from the environment.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Parses the YAML frontmatter of a `SKILL.md`: `(name, description)`.
/// `None` when the frontmatter is absent or not closed. A missing `name` is
/// returned empty so the caller can use the folder name.
pub fn parse_frontmatter(text: &str) -> Option<(String, String)> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let mut body: Vec<&str> = Vec::new();
    let mut closed = false;
    for line in lines {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        body.push(line);
    }
    if !closed {
        return None;
    }
    let mut name = String::new();
    let mut description = String::new();
    let mut i = 0;
    while i < body.len() {
        let line = body[i];
        i += 1;
        if line.starts_with(char::is_whitespace) {
            continue;
        }
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once(':')?;
        let key = key.trim();
        if key != "name" && key != "description" {
            continue;
        }
        let mut value = value.trim().to_string();
        if (value.starts_with('"') && !value.ends_with('"'))
            || (value.starts_with('\'') && !value.ends_with('\''))
        {
            return None;
        }
        if matches!(value.as_str(), ">" | "|" | ">-" | "|-" | ">+" | "|+") {
            let mut parts = Vec::new();
            while i < body.len() && (body[i].starts_with(char::is_whitespace) || body[i].is_empty())
            {
                parts.push(body[i].trim());
                i += 1;
            }
            value = parts
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
        } else {
            value = unquote(&value);
        }
        if key == "name" {
            name = value;
        } else {
            description = value;
        }
    }
    Some((name, description))
}

fn unquote(value: &str) -> String {
    let v = value.trim();
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
            return v[1..v.len() - 1].to_string();
        }
    }
    v.to_string()
}

/// Reads one skill folder; `None` when `SKILL.md` is missing or has bad frontmatter.
fn read_skill(dir: &Path, origin: Origin) -> Option<Skill> {
    let text = fs::read_to_string(dir.join(SKILL_FILE)).ok()?;
    let (name, description) = parse_frontmatter(&text)?;
    let name = if name.trim().is_empty() {
        dir.file_name()?.to_string_lossy().into_owned()
    } else {
        name.trim().to_string()
    };
    Some(Skill {
        name,
        description,
        origin,
    })
}

/// Skills in `<dir>/*/SKILL.md`. Unreadable entries are skipped.
pub fn scan_dir(dir: &Path, origin: Origin) -> Vec<Skill> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    paths
        .iter()
        .filter(|p| p.is_dir())
        .filter_map(|p| read_skill(p, origin))
        .collect()
}

/// Skills of installed plugins: every `SKILL.md` under `root` whose folder sits in
/// a directory named `skills`, up to `max_depth` levels.
pub fn scan_plugins(root: &Path, max_depth: usize) -> Vec<Skill> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let in_skills = dir.file_name().is_some_and(|n| n == "skills");
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name();
            if name == ".git" || name == "node_modules" {
                continue;
            }
            if in_skills && let Some(skill) = read_skill(&path, Origin::Plugin) {
                found.push(skill);
            }
            if depth + 1 < max_depth {
                stack.push((path, depth + 1));
            }
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Project-relative skill folders of `agent`.
fn local_subdirs(agent: AgentKind) -> &'static [&'static str] {
    match agent {
        AgentKind::Strata => &[".claude/skills"],
        AgentKind::ClaudeCode => &[".claude/skills"],
        AgentKind::Codex => &[".codex/skills", ".agents/skills"],
        AgentKind::Pi => &[".pi/skills"],
        AgentKind::Opencode => &[".opencode/skills", ".agents/skills"],
    }
}

/// Home-relative skill folders of `agent`.
fn global_subdirs(agent: AgentKind) -> &'static [&'static str] {
    match agent {
        AgentKind::Strata => &[".claude/skills"],
        AgentKind::ClaudeCode => &[".claude/skills"],
        AgentKind::Codex => &[".codex/skills", ".agents/skills"],
        AgentKind::Pi => &[".pi/agent/skills"],
        AgentKind::Opencode => &[".config/opencode/skills"],
    }
}

/// `cwd` and its ancestors up to (and including) the git root. Without a repo
/// only `cwd` itself.
pub fn project_dirs(cwd: &Path) -> Vec<PathBuf> {
    let has_repo = cwd.ancestors().any(|d| d.join(".git").exists());
    if !has_repo {
        return vec![cwd.to_path_buf()];
    }
    let mut dirs = Vec::new();
    for dir in cwd.ancestors() {
        dirs.push(dir.to_path_buf());
        if dir.join(".git").exists() {
            break;
        }
    }
    dirs
}

/// All skills of `agent` visible from `cwd`, sorted by name. Local beats global
/// beats plugin on equal names; nearer folders beat farther ones.
pub fn discover(agent: AgentKind, cwd: &Path, home: Option<&Path>) -> Vec<Skill> {
    let agent = skill_source(agent);
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Skill> = Vec::new();
    let mut add = |skills: Vec<Skill>| {
        for skill in skills {
            if seen.insert(skill.name.clone()) {
                out.push(skill);
            }
        }
    };
    for dir in project_dirs(cwd) {
        for sub in local_subdirs(agent) {
            add(scan_dir(&dir.join(sub), Origin::Local));
        }
    }
    if let Some(home) = home {
        for sub in global_subdirs(agent) {
            add(scan_dir(&home.join(sub), Origin::Global));
        }
        if agent == AgentKind::ClaudeCode {
            add(scan_plugins(
                &home.join(".claude").join("plugins"),
                PLUGIN_MAX_DEPTH,
            ));
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

/// Skills whose name or description contains `query` (case-insensitive). Name
/// matches come first.
pub fn filter<'a>(skills: &'a [Skill], query: &str) -> Vec<&'a Skill> {
    let q = query.to_lowercase();
    let (mut by_name, mut by_desc) = (Vec::new(), Vec::new());
    for skill in skills {
        if skill.name.to_lowercase().contains(&q) {
            by_name.push(skill);
        } else if skill.description.to_lowercase().contains(&q) {
            by_desc.push(skill);
        }
    }
    by_name.extend(by_desc);
    by_name
}

type CacheKey = (AgentKind, PathBuf);

/// Discovery results per (agent, cwd), filled by worker threads so the input
/// never blocks. Only the current key is kept: asking for another drops the rest.
pub struct SkillCache {
    home: Option<PathBuf>,
    ready: HashMap<CacheKey, Vec<Skill>>,
    pending: HashSet<CacheKey>,
    tx: Sender<(CacheKey, Vec<Skill>)>,
    rx: Receiver<(CacheKey, Vec<Skill>)>,
}

impl SkillCache {
    pub fn new() -> Self {
        Self::with_home(home_dir())
    }

    /// Cache that resolves global folders under `home` (tests inject a temp dir).
    pub fn with_home(home: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            home,
            ready: HashMap::new(),
            pending: HashSet::new(),
            tx,
            rx,
        }
    }

    /// Discard cached and in-flight scans, including results arriving later.
    pub fn invalidate(&mut self) {
        self.ready.clear();
        self.pending.clear();
        let (tx, rx) = mpsc::channel();
        self.tx = tx;
        self.rx = rx;
    }

    /// Starts a scan for (agent, cwd) unless one is cached or running.
    pub fn request(&mut self, agent: AgentKind, cwd: &Path) {
        let key = (agent, cwd.to_path_buf());
        self.ready.retain(|k, _| *k == key);
        self.pending.retain(|k| *k == key);
        if self.ready.contains_key(&key) || self.pending.contains(&key) {
            return;
        }
        self.pending.insert(key.clone());
        let tx = self.tx.clone();
        let home = self.home.clone();
        std::thread::spawn(move || {
            let skills = discover(key.0, &key.1, home.as_deref());
            let _ = tx.send((key, skills));
        });
    }

    /// Applies finished scans. Call once per loop turn.
    pub fn poll(&mut self) {
        while let Ok((key, skills)) = self.rx.try_recv() {
            if self.pending.remove(&key) {
                self.ready.insert(key, skills);
            }
        }
    }

    /// Result for (agent, cwd); `None` while the scan runs.
    pub fn get(&self, agent: AgentKind, cwd: &Path) -> Option<&[Skill]> {
        self.ready
            .get(&(agent, cwd.to_path_buf()))
            .map(Vec::as_slice)
    }
}

/// One line of a dropdown. `label` is what the user sees first, `insert` the text
/// that replaces the typed word on Enter/Tab, `detail` a dim description and
/// `tag` a short bracketed mark (empty for none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRow {
    pub label: String,
    pub insert: String,
    pub detail: String,
    pub tag: String,
}

/// What a `/` or `@` dropdown shows. `title` and `noun` only name the panel
/// ("Skills" / "skills"), so the same widget serves every menu.
pub struct MenuView {
    pub title: &'static str,
    pub noun: &'static str,
    pub rows: Vec<MenuRow>,
    pub selected: usize,
    pub loading: bool,
}

/// Rows of the skills menu: `/name` (or `$name` for Codex) with its description.
pub fn skill_rows(prefix: char, skills: &[&Skill]) -> Vec<MenuRow> {
    skills
        .iter()
        .map(|skill| MenuRow {
            label: format!("{prefix}{}", skill.name),
            insert: format!("{prefix}{} ", skill.name),
            detail: skill.description.clone(),
            tag: skill.origin.label().to_string(),
        })
        .collect()
}

/// Draws the dropdown right above `input_area`.
pub fn render(frame: &mut Frame, input_area: Rect, view: &MenuView) {
    let rows = view.rows.len().clamp(1, MAX_ROWS);
    let height = (rows as u16 + 3).min(input_area.y);
    if height < 4 || input_area.width < 12 {
        return;
    }
    let area = Rect::new(
        input_area.x,
        input_area.y - height,
        input_area.width,
        height,
    );
    frame.render_widget(Clear, area);

    let inner_width = area.width.saturating_sub(4) as usize;
    let mut lines: Vec<Line> = Vec::new();
    if view.rows.is_empty() {
        let text = if view.loading {
            format!("buscando {}…", view.noun)
        } else {
            format!("sin {}", view.noun)
        };
        lines.push(Line::styled(text, theme::dim()));
    } else {
        let selected = view.selected.min(view.rows.len() - 1);
        let top = (selected + 1).saturating_sub(MAX_ROWS);
        for (idx, row) in view.rows.iter().enumerate().skip(top).take(MAX_ROWS) {
            lines.push(menu_line(row, idx == selected, inner_width));
        }
    }
    lines.push(Line::styled(FOOTER, theme::dim()));

    frame.render_widget(
        Paragraph::new(lines).block(theme::panel_block(
            theme::panel_title(Icon::Prompt, view.title, Some(view.rows.len()), true),
            true,
        )),
        area,
    );
}

fn menu_line(row: &MenuRow, selected: bool, width: usize) -> Line<'static> {
    let marker = if selected {
        icons::g(Icon::Collapsed)
    } else {
        " "
    };
    let head = format!("{marker} {}", row.label);
    let tag = if row.tag.is_empty() {
        String::new()
    } else {
        format!(" [{}]", row.tag)
    };
    let used = head.chars().count() + tag.chars().count() + 2;
    let desc = truncate(&row.detail, width.saturating_sub(used));
    if selected {
        let style = theme::selected_row_style();
        Line::from(vec![
            Span::styled(head, style),
            Span::styled(format!("  {desc}"), style.remove_modifier(Modifier::BOLD)),
            Span::styled(tag, style.remove_modifier(Modifier::BOLD)),
        ])
    } else {
        Line::from(vec![
            Span::styled(head, Style::new().fg(theme::TEXT)),
            Span::styled(format!("  {desc}"), theme::dim()),
            Span::styled(tag, theme::dim()),
        ])
    }
}

fn truncate(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let keep = max.saturating_sub(1);
    let mut cut: String = text.chars().take(keep).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dragon-skills-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn write_skill(root: &Path, folder: &str, content: &str) {
        let dir = root.join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(SKILL_FILE), content).unwrap();
    }

    fn fm(name: &str, desc: &str) -> String {
        format!("---\nname: {name}\ndescription: {desc}\n---\nbody\n")
    }

    #[test]
    fn frontmatter_valid() {
        let parsed = parse_frontmatter("---\nname: foo\ndescription: \"Hace cosas\"\n---\nx");
        assert_eq!(parsed, Some(("foo".into(), "Hace cosas".into())));
    }

    #[test]
    fn frontmatter_folded_description_and_crlf() {
        let text = "---\r\nname: foo\r\ndescription: >\r\n  una linea\r\n  otra linea\r\n---\r\n";
        assert_eq!(
            parse_frontmatter(text),
            Some(("foo".into(), "una linea otra linea".into()))
        );
    }

    #[test]
    fn frontmatter_absent_or_malformed_is_none() {
        assert_eq!(parse_frontmatter("# solo texto"), None);
        assert_eq!(parse_frontmatter("---\nname: foo\nsin cierre"), None);
        assert_eq!(parse_frontmatter(""), None);
    }

    #[test]
    fn missing_name_uses_folder_name_and_bad_skill_is_skipped() {
        let root = temp("names");
        write_skill(&root, "carpeta", "---\ndescription: d\n---\n");
        write_skill(&root, "rota", "sin frontmatter");
        write_skill(&root, "ok", &fm("ok", "bien"));
        let skills = scan_dir(&root, Origin::Global);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["carpeta", "ok"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn global_discovery_per_agent() {
        let home = temp("home");
        let cwd = temp("cwd-global");
        write_skill(&home.join(".claude/skills"), "c1", &fm("c1", "claude"));
        write_skill(&home.join(".codex/skills"), "x1", &fm("x1", "codex"));
        write_skill(&home.join(".agents/skills"), "x2", &fm("x2", "agents"));
        write_skill(&home.join(".config/opencode/skills"), "o1", &fm("o1", "oc"));
        write_skill(&home.join(".pi/agent/skills"), "p1", &fm("p1", "pi"));
        let names = |agent| -> Vec<String> {
            discover(agent, &cwd, Some(&home))
                .into_iter()
                .map(|s| s.name)
                .collect()
        };
        assert_eq!(names(AgentKind::ClaudeCode), vec!["c1"]);
        assert_eq!(names(AgentKind::Codex), vec!["x1", "x2"]);
        assert_eq!(names(AgentKind::Opencode), vec!["o1"]);
        assert_eq!(names(AgentKind::Pi), vec!["p1"]);
        assert_eq!(
            names(AgentKind::Strata),
            vec!["c1"],
            "Strata reads the Claude set"
        );
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn plugin_skills_are_found_for_claude() {
        let home = temp("home-plugin");
        let cwd = temp("cwd-plugin");
        let skills = home.join(".claude/plugins/cache/mp/plug/1.0/skills");
        write_skill(&skills, "p", &fm("plug:p", "de plugin"));
        // A SKILL.md outside a `skills` folder is not a skill.
        write_skill(
            &home.join(".claude/plugins/cache/mp/plug/1.0/docs"),
            "d",
            &fm("d", ""),
        );
        let found = discover(AgentKind::ClaudeCode, &cwd, Some(&home));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].origin, Origin::Plugin);
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn local_beats_global_with_one_entry() {
        let home = temp("home-prec");
        let cwd = temp("cwd-prec");
        write_skill(&home.join(".claude/skills"), "dup", &fm("dup", "global"));
        write_skill(&cwd.join(".claude/skills"), "dup", &fm("dup", "local"));
        write_skill(&cwd.join(".claude/skills"), "solo", &fm("solo", "l"));
        let found = discover(AgentKind::ClaudeCode, &cwd, Some(&home));
        assert_eq!(found.len(), 2);
        let dup = found.iter().find(|s| s.name == "dup").unwrap();
        assert_eq!(
            (dup.origin, dup.description.as_str()),
            (Origin::Local, "local")
        );
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&cwd);
    }

    #[test]
    fn local_search_walks_up_to_git_root_only() {
        let outer = temp("walk");
        let repo = outer.join("repo");
        let deep = repo.join("a/b");
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        write_skill(&repo.join(".claude/skills"), "root", &fm("root", "r"));
        // Above the repo root: must not be seen.
        write_skill(&outer.join(".claude/skills"), "above", &fm("above", "x"));
        let found = discover(AgentKind::ClaudeCode, &deep, None);
        let names: Vec<&str> = found.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["root"]);
        let _ = fs::remove_dir_all(&outer);
    }

    #[test]
    fn without_repo_only_cwd_is_searched() {
        let outer = temp("norepo");
        let sub = outer.join("sub");
        fs::create_dir_all(&sub).unwrap();
        write_skill(&outer.join(".claude/skills"), "parent", &fm("parent", ""));
        write_skill(&sub.join(".claude/skills"), "mine", &fm("mine", ""));
        // The temp dir may itself sit inside a repo; only assert on the no-repo case.
        if !sub.ancestors().any(|d| d.join(".git").exists()) {
            let found = discover(AgentKind::ClaudeCode, &sub, None);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].name, "mine");
        }
        let _ = fs::remove_dir_all(&outer);
    }

    #[test]
    fn filter_matches_name_and_description_case_insensitive() {
        let mk = |n: &str, d: &str| Skill {
            name: n.into(),
            description: d.into(),
            origin: Origin::Global,
        };
        let skills = vec![
            mk("deploy", "ship it"),
            mk("review", "Check DEPLOY plan"),
            mk("x", "y"),
        ];
        let hit: Vec<&str> = filter(&skills, "DEP")
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(hit, vec!["deploy", "review"]);
        assert_eq!(filter(&skills, "").len(), 3);
        assert!(filter(&skills, "zzz").is_empty());
    }

    #[test]
    fn prefix_per_agent() {
        for agent in [
            AgentKind::Strata,
            AgentKind::ClaudeCode,
            AgentKind::Pi,
            AgentKind::Opencode,
        ] {
            assert_eq!(prefix(agent), Some('/'));
        }
        assert_eq!(prefix(AgentKind::Codex), Some('$'));
        assert_eq!(agent_from_id("claude-code"), Some(AgentKind::ClaudeCode));
        assert_eq!(agent_from_id("nope"), None);
    }

    #[test]
    fn strata_uses_the_claude_skill_source() {
        assert_eq!(skill_source(AgentKind::Strata), AgentKind::ClaudeCode);
        assert_eq!(skill_source(AgentKind::Codex), AgentKind::Codex);
    }

    #[test]
    fn cache_scans_off_thread_and_keeps_only_current_key() {
        let home = temp("home-cache");
        let cwd = temp("cwd-cache");
        write_skill(&home.join(".claude/skills"), "a", &fm("a", ""));
        let mut cache = SkillCache::with_home(Some(home.clone()));
        cache.request(AgentKind::ClaudeCode, &cwd);
        for _ in 0..200 {
            cache.poll();
            if cache.get(AgentKind::ClaudeCode, &cwd).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(cache.get(AgentKind::ClaudeCode, &cwd).unwrap().len(), 1);
        cache.request(AgentKind::Codex, &cwd);
        assert!(
            cache.get(AgentKind::ClaudeCode, &cwd).is_none(),
            "invalidated"
        );
        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&cwd);
    }
}
