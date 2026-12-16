//! "Paneles por rol": one panel per role, grouping every instance of that role.
//! Each instance keeps its own event log; the panel shows a role-specific
//! projection of the selected instance's log.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use serde_json::Value;

use crate::agent::event::AgentEvent;
use crate::icons::{self, Icon};
use crate::roles::{Role, RoleInstance};
use crate::theme::{self, Status};

/// Lines kept in the feed shown by Orquestador and Refinador.
pub const FEED_LINES: usize = 50;

/// Tool names that edit or write a file (matched case-insensitively).
const EDIT_TOOLS: [&str; 5] = ["edit", "write", "multiedit", "apply_patch", "notebookedit"];

/// Words that, next to a deploy keyword, mark the PRE or PRO environment.
const DEPLOY_WORDS: [&str; 4] = ["deploy", "dokploy", "despliegue", "desplegar"];

/// Human label of a role, as shown in the panel title.
pub fn label(role: Role) -> &'static str {
    match role {
        Role::Orquestador => "Orquestador",
        Role::Refinador => "Refinador",
        Role::Programador => "Programador",
        Role::Tester => "Tester",
        Role::Desplegador => "Desplegador",
    }
}

#[derive(Debug, Clone, PartialEq)]
struct InstanceLog {
    id: String,
    events: Vec<AgentEvent>,
}

/// All instances of one role, with the selected instance and its scroll offset.
#[derive(Debug, Clone, PartialEq)]
pub struct RolePanel {
    pub role: Role,
    instances: Vec<InstanceLog>,
    selected: usize,
    scroll: u16,
}

impl RolePanel {
    /// Panel for `role`, taking the instances of that role from `instances`
    /// in their given order. Instances of other roles are ignored.
    pub fn new(role: Role, instances: &[RoleInstance]) -> Self {
        let instances = instances
            .iter()
            .filter(|i| i.role == role)
            .map(|i| InstanceLog {
                id: i.id.clone(),
                events: Vec::new(),
            })
            .collect();
        Self {
            role,
            instances,
            selected: 0,
            scroll: 0,
        }
    }

    /// Ids of the instances in this panel, in display order.
    pub fn ids(&self) -> Vec<&str> {
        self.instances.iter().map(|i| i.id.as_str()).collect()
    }

    /// Id of the selected instance, or None when the role has no instances.
    pub fn selected_id(&self) -> Option<&str> {
        self.instances.get(self.selected).map(|i| i.id.as_str())
    }

    /// Events recorded for `instance_id`, or None when it is not in this panel.
    pub fn events(&self, instance_id: &str) -> Option<&[AgentEvent]> {
        self.instances
            .iter()
            .find(|i| i.id == instance_id)
            .map(|i| i.events.as_slice())
    }

    /// Appends `event` to the log of `instance_id`. Unknown ids are ignored.
    pub fn apply(&mut self, instance_id: &str, event: &AgentEvent) {
        if let Some(log) = self.instances.iter_mut().find(|i| i.id == instance_id) {
            log.events.push(event.clone());
        }
    }

    /// Adds an empty log for `id` unless it is already there.
    pub fn add_instance(&mut self, id: &str) {
        if !self.instances.iter().any(|i| i.id == id) {
            self.instances.push(InstanceLog {
                id: id.to_string(),
                events: Vec::new(),
            });
        }
    }

    /// Drops the instance `id`, keeping the selection in range.
    pub fn remove_instance(&mut self, id: &str) {
        self.instances.retain(|i| i.id != id);
        self.selected = self.selected.min(self.instances.len().saturating_sub(1));
        self.scroll = 0;
    }

    /// Moves the selection one step, wrapping around the instances.
    pub fn cycle(&mut self, forward: bool) {
        let len = self.instances.len();
        if len < 2 {
            return;
        }
        self.selected = if forward {
            (self.selected + 1) % len
        } else {
            (self.selected + len - 1) % len
        };
        self.scroll = 0;
    }

    /// Selects the tab under column offset `x` (0 = first column of the tabs row).
    /// Returns true when a tab was hit.
    pub fn select_tab_at(&mut self, x: u16) -> bool {
        let mut start = 0usize;
        for (index, instance) in self.instances.iter().enumerate() {
            let width = instance.id.chars().count() + 2;
            if (x as usize) >= start && (x as usize) < start + width {
                if self.selected != index {
                    self.selected = index;
                    self.scroll = 0;
                }
                return true;
            }
            start += width + 1;
        }
        false
    }

    /// Selects the previous (-1) or next (+1) instance, clamped to the list.
    fn switch(&mut self, step: isize) {
        if self.instances.is_empty() {
            return;
        }
        let last = self.instances.len() - 1;
        let next = self.selected.saturating_add_signed(step).min(last);
        if next != self.selected {
            self.selected = next;
            self.scroll = 0;
        }
    }

    /// Handles Left/Right, `[`/`]` (switch instance) and Up/Down (scroll).
    /// Returns true when the key was consumed.
    pub fn handle_key(&mut self, code: KeyCode) -> bool {
        match code {
            KeyCode::Left | KeyCode::Char('[') => self.switch(-1),
            KeyCode::Right | KeyCode::Char(']') => self.switch(1),
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => {
                let max = body_lines(self).len().saturating_sub(1);
                self.scroll = self.scroll.saturating_add(1).min(max as u16);
            }
            _ => return false,
        }
        true
    }

    fn selected_events(&self) -> &[AgentEvent] {
        self.instances
            .get(self.selected)
            .map(|i| i.events.as_slice())
            .unwrap_or(&[])
    }
}

/// Files touched by edit/write tool calls, in first-touch order, with the
/// number of calls per file. Calls without a `file_path` or `path` are skipped.
pub fn programador_files(events: &[AgentEvent]) -> Vec<(String, usize)> {
    let mut files: Vec<(String, usize)> = Vec::new();
    for event in events {
        let AgentEvent::ToolCall { name, args, .. } = event else {
            continue;
        };
        if !EDIT_TOOLS.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        let Some(path) = args
            .get("file_path")
            .or_else(|| args.get("path"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        match files.iter_mut().find(|(p, _)| p == path) {
            Some((_, count)) => *count += 1,
            None => files.push((path.to_string(), 1)),
        }
    }
    files
}

/// Gate result of `test.cjs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Pass,
    Fail,
}

/// Quality/test activity seen by a tester instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TesterView {
    pub sonar: usize,
    pub jenkins: usize,
    pub bruno: usize,
    /// Result of the last `test.cjs` run, if any.
    pub gate: Option<Gate>,
}

/// Counts SonarQube, Jenkins and Bruno calls, and reads the `test.cjs` gate.
/// A gate run is a ToolCall whose command mentions `test.cjs`; its result
/// is `Fail` when `is_error` is set and `Pass` otherwise.
pub fn tester_view(events: &[AgentEvent]) -> TesterView {
    let mut view = TesterView::default();
    let mut gate_calls: Vec<&str> = Vec::new();
    for event in events {
        match event {
            AgentEvent::ToolCall { id, name, args } => {
                let tool = name.to_ascii_lowercase();
                let command = command_of(args).to_ascii_lowercase();
                if tool.contains("sonar") {
                    view.sonar += 1;
                }
                if tool.contains("jenkins") {
                    view.jenkins += 1;
                }
                if tool.contains("bruno") || command.contains("bru run") {
                    view.bruno += 1;
                }
                if command.contains("test.cjs") {
                    gate_calls.push(id.as_str());
                }
            }
            AgentEvent::ToolResult { id, is_error, .. } if gate_calls.contains(&id.as_str()) => {
                view.gate = Some(if *is_error { Gate::Fail } else { Gate::Pass });
            }
            _ => {}
        }
    }
    view
}

/// Deployment environment named in the recent activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployEnv {
    Pre,
    Pro,
}

/// Dokploy activity seen by a desplegador instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeployerView {
    /// One entry per Dokploy call: the command, or the tool name when there is none.
    pub dokploy_calls: Vec<String>,
    /// Latest PRE/PRO mention next to a deploy keyword.
    pub env: Option<DeployEnv>,
}

/// Lists Dokploy calls and tracks the latest PRE/PRO mention in tool
/// arguments, tool results and text. A mention counts only when the same
/// text also names a deploy (`deploy`, `dokploy`, `despliegue`, `desplegar`).
pub fn deployer_view(events: &[AgentEvent]) -> DeployerView {
    let mut view = DeployerView::default();
    for event in events {
        match event {
            AgentEvent::ToolCall { name, args, .. } => {
                let command = command_of(args);
                if contains_ci(name, "dokploy") || contains_ci(command, "dokploy") {
                    view.dokploy_calls.push(if command.is_empty() {
                        name.clone()
                    } else {
                        command.to_string()
                    });
                }
                view.env = detect_env(&format!("{name} {args}")).or(view.env);
            }
            AgentEvent::ToolResult { output, .. } => {
                view.env = detect_env(output).or(view.env);
            }
            AgentEvent::Text(text) => {
                view.env = detect_env(text).or(view.env);
            }
            _ => {}
        }
    }
    view
}

/// Most recent Text and ToolCall events as plain lines, oldest first,
/// at most `limit` of them.
pub fn recent_feed(events: &[AgentEvent], limit: usize) -> Vec<String> {
    let lines: Vec<String> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Text(text) => Some(text.replace('\n', " ")),
            AgentEvent::ToolCall { name, args, .. } => Some(format!("{name} {args}")),
            _ => None,
        })
        .collect();
    lines[lines.len().saturating_sub(limit)..].to_vec()
}

fn command_of(args: &Value) -> &str {
    args.get("command").and_then(Value::as_str).unwrap_or("")
}

fn contains_ci(text: &str, needle: &str) -> bool {
    text.to_ascii_lowercase().contains(needle)
}

fn detect_env(text: &str) -> Option<DeployEnv> {
    let lower = text.to_ascii_lowercase();
    if !DEPLOY_WORDS.iter().any(|w| lower.contains(w)) {
        return None;
    }
    let words: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    if words.iter().any(|w| *w == "pro" || *w == "prod") {
        Some(DeployEnv::Pro)
    } else if words.contains(&"pre") {
        Some(DeployEnv::Pre)
    } else {
        None
    }
}

fn tabs_line(panel: &RolePanel) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (index, instance) in panel.instances.iter().enumerate() {
        let style = if index == panel.selected {
            theme::selected_row_style()
        } else {
            Style::new().fg(theme::TEXT_SECONDARY)
        };
        let mark = if panel.role == Role::Orquestador {
            "* "
        } else {
            ""
        };
        spans.push(Span::styled(format!(" {mark}{} ", instance.id), style));
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

fn plain(text: String) -> Line<'static> {
    Line::styled(text, Style::new().fg(theme::TEXT))
}

fn muted(text: String) -> Line<'static> {
    Line::styled(text, Style::new().fg(theme::TEXT_SECONDARY))
}

fn heading(text: String) -> Line<'static> {
    Line::styled(
        text,
        Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
    )
}

/// Projection of the selected instance for the panel's role.
fn body_lines(panel: &RolePanel) -> Vec<Line<'static>> {
    if panel.instances.is_empty() {
        return vec![muted(" sin instancias".into())];
    }
    let events = panel.selected_events();
    match panel.role {
        Role::Programador => {
            let files = programador_files(events);
            let mut lines = vec![heading(format!("Archivos tocados ({})", files.len()))];
            if files.is_empty() {
                lines.push(muted(" sin ediciones".into()));
            }
            for (path, count) in files {
                lines.push(plain(format!(" {count:>3}  {path}")));
            }
            lines
        }
        Role::Tester => {
            let view = tester_view(events);
            let mut lines = vec![plain(format!(
                "Sonar {}  Jenkins {}  Bruno {}",
                view.sonar, view.jenkins, view.bruno
            ))];
            let gate = match view.gate {
                Some(Gate::Pass) => Span::styled(
                    format!("{} PASS", icons::g(Icon::Ok)),
                    theme::status_style(Status::Running),
                ),
                Some(Gate::Fail) => Span::styled(
                    format!("{} FAIL", icons::g(Icon::Error)),
                    theme::status_style(Status::Error),
                ),
                None => Span::styled("sin ejecutar", Style::new().fg(theme::TEXT_SECONDARY)),
            };
            lines.push(Line::from(vec![
                Span::styled("Gate test.cjs: ", Style::new().fg(theme::TEXT)),
                gate,
            ]));
            lines
        }
        Role::Desplegador => {
            let view = deployer_view(events);
            let env = match view.env {
                Some(DeployEnv::Pre) => "PRE",
                Some(DeployEnv::Pro) => "PRO",
                None => "-",
            };
            let mut lines = vec![plain(format!("Entorno: {env}"))];
            lines.push(heading(format!("Dokploy ({})", view.dokploy_calls.len())));
            for call in view.dokploy_calls {
                lines.push(plain(format!(" {call}")));
            }
            lines
        }
        Role::Orquestador | Role::Refinador => recent_feed(events, FEED_LINES)
            .into_iter()
            .map(plain)
            .collect(),
    }
}

/// Icon shown in a role panel's title.
fn role_icon(role: Role) -> Icon {
    match role {
        Role::Orquestador => Icon::Orchestrator,
        Role::Refinador => Icon::Refiner,
        Role::Programador => Icon::Developer,
        Role::Tester => Icon::Tester,
        Role::Desplegador => Icon::Deployer,
    }
}

pub fn render(frame: &mut Frame, area: Rect, panel: &RolePanel, focused: bool) {
    let title = theme::panel_title(
        role_icon(panel.role),
        label(panel.role),
        Some(panel.instances.len()),
        focused,
    );
    let block = theme::panel_block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [tabs_area, body_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    frame.render_widget(Paragraph::new(tabs_line(panel)), tabs_area);
    frame.render_widget(
        Paragraph::new(body_lines(panel))
            .wrap(Wrap { trim: false })
            .scroll((panel.scroll, 0)),
        body_area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    fn instance(id: &str, role: Role) -> RoleInstance {
        RoleInstance {
            id: id.into(),
            role,
            agent_kind: "claude".into(),
            model: "haiku".into(),
            launch: None,
            feature: None,
            session_id: None,
        }
    }

    fn call(id: &str, name: &str, args: Value) -> AgentEvent {
        AgentEvent::ToolCall {
            id: id.into(),
            name: name.into(),
            args,
        }
    }

    fn result(id: &str, output: &str, is_error: bool) -> AgentEvent {
        AgentEvent::ToolResult {
            id: id.into(),
            output: output.into(),
            is_error,
        }
    }

    fn text(s: &str) -> AgentEvent {
        AgentEvent::Text(s.into())
    }

    fn rendered(panel: &RolePanel, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), panel, true))
            .unwrap();
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn programador_lists_edited_files_deduped_with_counts() {
        let events = vec![
            call("1", "Edit", json!({"file_path": "src/a.rs"})),
            call("2", "Read", json!({"file_path": "src/ignored.rs"})),
            call("3", "Write", json!({"path": "src/b.rs"})),
            call("4", "Edit", json!({"file_path": "src/a.rs"})),
            call("5", "MultiEdit", json!({"file_path": "src/a.rs"})),
            call("6", "NotebookEdit", json!({"notebook_path": "x.ipynb"})),
            call("7", "apply_patch", json!({})),
        ];
        assert_eq!(
            programador_files(&events),
            vec![("src/a.rs".to_string(), 3), ("src/b.rs".to_string(), 1)]
        );
    }

    #[test]
    fn tester_counts_tools_and_reads_gate() {
        let events = vec![
            call(
                "1",
                "mcp__sonarqube__search_sonar_issues_in_projects",
                json!({}),
            ),
            call("2", "mcp__jenkins__build", json!({})),
            call(
                "3",
                "Bash",
                json!({"command": "npx bru run tests --env pre"}),
            ),
            call("4", "mcp__bruno__run", json!({})),
            call(
                "5",
                "Bash",
                json!({"command": "node .claude/scripts/test.cjs"}),
            ),
            result("5", "boom", true),
            call(
                "6",
                "Bash",
                json!({"command": "node .claude/scripts/test.cjs"}),
            ),
            result("6", "ok", false),
        ];
        assert_eq!(
            tester_view(&events),
            TesterView {
                sonar: 1,
                jenkins: 1,
                bruno: 2,
                gate: Some(Gate::Pass),
            }
        );
    }

    #[test]
    fn tester_gate_fails_on_error_result() {
        let events = vec![
            call(
                "9",
                "Bash",
                json!({"command": "node .claude/scripts/test.cjs"}),
            ),
            result("9", "1 failed", true),
        ];
        assert_eq!(tester_view(&events).gate, Some(Gate::Fail));
    }

    #[test]
    fn deployer_lists_dokploy_and_tracks_env() {
        let events = vec![
            text("Vamos a desplegar en PRE"),
            call("1", "Bash", json!({"command": "curl dokploy/api/deploy"})),
            result("1", "queued", false),
            call("2", "mcp__dokploy__deploy", json!({"env": "pro"})),
            result("2", "deployed", false),
        ];
        let view = deployer_view(&events);
        assert_eq!(view.dokploy_calls.len(), 2);
        assert_eq!(view.dokploy_calls[0], "curl dokploy/api/deploy");
        assert_eq!(view.dokploy_calls[1], "mcp__dokploy__deploy");
        assert_eq!(view.env, Some(DeployEnv::Pro));
    }

    #[test]
    fn deployer_env_needs_deploy_keyword() {
        assert_eq!(detect_env("el entorno es pre"), None);
        assert_eq!(detect_env("deploy a PRE"), Some(DeployEnv::Pre));
    }

    #[test]
    fn feed_keeps_last_text_and_tool_calls() {
        let events = vec![
            text("uno"),
            result("0", "ignored", false),
            call("1", "Read", json!({"file_path": "a"})),
            text("dos\ntres"),
        ];
        let feed = recent_feed(&events, 2);
        assert_eq!(feed.len(), 2);
        assert!(feed[0].starts_with("Read "));
        assert_eq!(feed[1], "dos tres");
        assert_eq!(recent_feed(&events, 10).len(), 3);
    }

    #[test]
    fn panel_groups_only_its_role_and_applies_per_instance() {
        let instances = vec![
            instance("programador-1", Role::Programador),
            instance("tester-1", Role::Tester),
            instance("programador-2", Role::Programador),
        ];
        let mut panel = RolePanel::new(Role::Programador, &instances);
        assert_eq!(panel.ids(), ["programador-1", "programador-2"]);
        assert_eq!(panel.selected_id(), Some("programador-1"));

        let edit = call("1", "Edit", json!({"file_path": "src/one.rs"}));
        panel.apply("programador-1", &edit);
        panel.apply("tester-1", &edit);
        assert_eq!(panel.events("programador-1").unwrap().len(), 1);
        assert!(panel.events("programador-2").unwrap().is_empty());
        assert!(panel.events("tester-1").is_none());
    }

    #[test]
    fn instance_switching_clamps_and_changes_projection() {
        let instances = vec![
            instance("programador-1", Role::Programador),
            instance("programador-2", Role::Programador),
        ];
        let mut panel = RolePanel::new(Role::Programador, &instances);
        panel.apply(
            "programador-2",
            &call("1", "Write", json!({"file_path": "only_in_two.rs"})),
        );

        assert!(panel.handle_key(KeyCode::Right));
        assert_eq!(panel.selected_id(), Some("programador-2"));
        assert!(panel.handle_key(KeyCode::Right));
        assert_eq!(panel.selected_id(), Some("programador-2"));
        assert!(panel.handle_key(KeyCode::Char('[')));
        assert_eq!(panel.selected_id(), Some("programador-1"));
        assert!(panel.handle_key(KeyCode::Char('[')));
        assert_eq!(panel.selected_id(), Some("programador-1"));
        assert!(panel.handle_key(KeyCode::Char(']')));
        assert_eq!(panel.selected_id(), Some("programador-2"));
        assert!(!panel.handle_key(KeyCode::Char('x')));

        let shown = rendered(&panel, 60, 8);
        assert!(shown.contains("only_in_two.rs"), "{shown}");
    }

    #[test]
    fn render_shows_title_with_instance_count_and_gate() {
        let instances = vec![
            instance("tester-1", Role::Tester),
            instance("tester-2", Role::Tester),
        ];
        let mut panel = RolePanel::new(Role::Tester, &instances);
        panel.apply(
            "tester-1",
            &call(
                "1",
                "Bash",
                json!({"command": "node .claude/scripts/test.cjs"}),
            ),
        );
        panel.apply("tester-1", &result("1", "ok", false));

        let shown = rendered(&panel, 70, 8);
        assert!(shown.contains("Tester (2)"), "{shown}");
        assert!(shown.contains("tester-1"), "{shown}");
        assert!(shown.contains("PASS"), "{shown}");
    }

    #[test]
    fn render_without_instances_says_so() {
        let panel = RolePanel::new(Role::Desplegador, &[]);
        let shown = rendered(&panel, 50, 5);
        assert!(shown.contains("Desplegador (0)"), "{shown}");
        assert!(shown.contains("sin instancias"), "{shown}");
    }
}
