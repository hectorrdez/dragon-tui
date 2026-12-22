//! Modo Enrage: when the working directory holds a dev harness, the main area
//! becomes the harness pipeline (top left), the orchestrator chat (below it,
//! left) and the viewer (right, full height, feature 042).
//!
//! Read-only: the harness is read through `harness::detect` and kept in sync
//! with `HarnessEvent`s from the watcher. Nothing here writes to the project.

use std::path::{Path, PathBuf};

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::agent::event::AgentEvent;
use crate::enrage_viewer::{self, Content, EnrageViewer};
use crate::harness::watcher::HarnessEvent;
use crate::harness::{self, HarnessState};
use crate::icons::{self, Icon};
use crate::interact::Interact;
use crate::panels::roles::{self, RolePanel};
use crate::pipeline::{self, PipelineView};
use crate::roles::pool::RolePool;
use crate::roles::{Role, RoleInstance};
use crate::theme;

/// Visible name of the harness mode. The only place it is defined.
pub const MODE_NAME: &str = "Enrage";

/// Everything the Enrage view shows. Tab cycles pipeline -> viewer ->
/// orchestrator. Role panels are not drawn; they keep the per-role selection
/// and events. `focus` 0 is the pipeline, `i` (1-based) is `role_panels[i - 1]`;
/// `viewer_focus` overrides it while the right-hand viewer has the focus.
pub struct EnrageState {
    dir: PathBuf,
    pub view: PipelineView,
    pub role_panels: Vec<RolePanel>,
    pub harness: HarnessState,
    /// Focus slot: 0 = pipeline, `i` = role panel `i - 1`.
    pub focus: usize,
    /// Bottom viewer (tabs of agents and files).
    pub viewer: EnrageViewer,
    /// True while the viewer has the focus.
    pub viewer_focus: bool,
}

impl EnrageState {
    /// Enrage state for the harness in `dir`, with no role instances.
    /// None when `dir/.claude/history.md` is missing.
    #[cfg(test)]
    pub fn load(dir: &Path) -> Option<Self> {
        Self::build(dir, &RolePool::new())
    }

    /// Enrage state for the harness in `dir`, with one role panel per role
    /// present in `pool` (in order of first appearance). None without a harness.
    pub fn build(dir: &Path, pool: &RolePool) -> Option<Self> {
        let harness = harness::detect(dir)?;
        let mut roles: Vec<Role> = Vec::new();
        for instance in pool.list() {
            if !roles.contains(&instance.role) {
                roles.push(instance.role);
            }
        }
        let role_panels = roles
            .into_iter()
            .map(|role| RolePanel::new(role, pool.list()))
            .collect();
        Some(Self {
            dir: dir.to_path_buf(),
            view: PipelineView::from_state(&harness),
            role_panels,
            harness,
            focus: 0,
            viewer: EnrageViewer::new(),
            viewer_focus: false,
        })
    }

    /// Root of the harness project this state was read from.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Id of the instance selected: the active agent tab while the viewer has
    /// the focus, else the one selected in the focused role panel.
    pub fn selected_instance_id(&self) -> Option<String> {
        if self.viewer_focus {
            return self.viewer.active_agent().map(String::from);
        }
        self.panel_selected_id()
    }

    fn panel_selected_id(&self) -> Option<String> {
        let panel = self.role_panels.get(self.focus.checked_sub(1)?)?;
        panel.selected_id().map(String::from)
    }

    /// Ids of every instance except the orchestrator (which has its own panel).
    fn agent_ids(&self) -> Vec<String> {
        self.role_panels
            .iter()
            .filter(|p| p.role != Role::Orquestador)
            .flat_map(|p| p.ids().into_iter().map(String::from))
            .collect()
    }

    /// Opens (or focuses) the viewer tab of instance `id`. False for the
    /// orchestrator (never duplicated) and unknown ids.
    pub fn open_instance(&mut self, id: &str) -> bool {
        if !self.agent_ids().iter().any(|i| i == id) {
            return false;
        }
        self.viewer.open_agent(id);
        true
    }

    /// Opens a file of the project in the viewer and focuses it.
    pub fn open_file(&mut self, raw: &str) -> Result<(), String> {
        self.viewer.open_file(&self.dir, raw)?;
        self.focus_viewer();
        Ok(())
    }

    /// Opens a block's output as a viewer tab and focuses it.
    pub fn open_text(&mut self, title: &str, text: &str) {
        self.viewer.open_text(title, text);
        self.focus_viewer();
    }

    /// Opens the markdown of the feature under the pipeline cursor in the
    /// viewer and focuses it. A feature file not written yet gives an empty tab.
    pub fn open_card_file(&mut self) -> Result<(), String> {
        let id = self
            .selected_card_id()
            .ok_or("sin tarjeta seleccionada en el pipeline")?;
        let rel = self
            .harness
            .features
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.file_rel())
            .ok_or("tarjeta desconocida")?;
        self.viewer.open_feature(&self.dir, &id, &rel);
        self.focus_viewer();
        Ok(())
    }

    /// Re-reads the viewer's feature tabs whose file changed. Called every frame.
    pub fn refresh_viewer(&mut self) {
        self.viewer.refresh_features();
    }

    pub fn focus_viewer(&mut self) {
        self.viewer_focus = true;
        self.focus = 0;
    }

    fn focus_pipeline(&mut self) {
        self.viewer_focus = false;
        self.focus = 0;
    }

    /// Compact "Role (n)" summary of the live instances, orchestrator excluded.
    pub fn role_summary(&self) -> String {
        self.role_panels
            .iter()
            .filter(|p| p.role != Role::Orquestador)
            .map(|p| format!("{} ({})", roles::label(p.role), p.ids().len()))
            .collect::<Vec<_>>()
            .join("  ")
    }

    /// Id of the pipeline card under the cursor, if any.
    pub fn selected_card_id(&self) -> Option<String> {
        let column = self.view.cursor.column;
        let row = *self.view.cursor.rows.get(column)?;
        self.view
            .columns
            .get(column)?
            .get(row)
            .map(|c| c.id.clone())
    }

    /// Focuses the panel of `role`. False when no panel holds that role.
    pub fn focus_role(&mut self, role: Role) -> bool {
        match self.role_panels.iter().position(|p| p.role == role) {
            Some(index) => {
                self.viewer_focus = false;
                self.focus = index + 1;
                true
            }
            None => false,
        }
    }

    /// Cycles (wrapping) the viewer tabs while it has the focus, the instance
    /// of the focused role panel otherwise; from the pipeline it walks every
    /// agent and opens its tab.
    pub fn cycle_instance(&mut self, forward: bool) {
        if self.viewer_focus {
            self.viewer.cycle(forward);
        } else if self.focus == 0 {
            self.cycle_agents(forward);
        } else if let Some(panel) = self
            .focus
            .checked_sub(1)
            .and_then(|i| self.role_panels.get_mut(i))
        {
            panel.cycle(forward);
        }
    }

    fn cycle_agents(&mut self, forward: bool) {
        let ids = self.agent_ids();
        if ids.is_empty() {
            return;
        }
        let current = self
            .viewer
            .active_agent()
            .and_then(|a| ids.iter().position(|i| i == a));
        let len = ids.len();
        let next = match (current, forward) {
            (Some(i), true) => (i + 1) % len,
            (Some(i), false) => (i + len - 1) % len,
            (None, true) => 0,
            (None, false) => len - 1,
        };
        self.viewer.open_agent(&ids[next]);
    }

    /// Routes one agent event to the panel holding `instance_id`.
    pub fn apply_instance_event(&mut self, instance_id: &str, event: &AgentEvent) {
        for panel in &mut self.role_panels {
            panel.apply(instance_id, event);
        }
    }

    /// Makes the panels match `pool`: new instances and roles appear, closed
    /// ones go away. Recorded events and the selection are kept.
    pub fn sync_pool(&mut self, pool: &RolePool) {
        let selected = self.panel_selected_id();
        for instance in pool.list() {
            if !self.role_panels.iter().any(|p| p.role == instance.role) {
                self.role_panels.push(RolePanel::new(instance.role, &[]));
            }
            if let Some(panel) = self
                .role_panels
                .iter_mut()
                .find(|p| p.role == instance.role)
            {
                panel.add_instance(&instance.id);
            }
        }
        for panel in &mut self.role_panels {
            let stale: Vec<String> = panel
                .ids()
                .into_iter()
                .filter(|id| pool.get(id).is_none())
                .map(String::from)
                .collect();
            for id in stale {
                panel.remove_instance(&id);
            }
        }
        self.role_panels.retain(|p| !p.ids().is_empty());
        self.viewer.retain_agents(|id| pool.get(id).is_some());
        if self.viewer_focus {
            return;
        }
        self.focus = match &selected {
            Some(id) => self
                .role_panels
                .iter()
                .position(|p| p.ids().contains(&id.as_str()))
                .map_or(0, |i| i + 1),
            None => self.focus.min(self.role_panels.len()),
        };
    }

    /// Left click at (`col`, `row`) inside the Enrage main area `area`:
    /// on a pipeline column selects it; on a card selects the card and opens
    /// its markdown in the viewer. Elsewhere in the pipeline it focuses the
    /// pipeline. In the viewer it focuses the viewer and, on a viewer tab,
    /// selects it. Returns true when something was hit.
    pub fn click(&mut self, area: Rect, col: u16, row: u16) -> bool {
        let [_, pipeline_area, _, viewer_area] = areas(area);
        let point = ratatui::layout::Position::new(col, row);
        if pipeline_area.contains(point) {
            self.focus_pipeline();
            if let Some(hit) = pipeline::hit(pipeline_area, &self.view, col, row) {
                match hit.card {
                    Some(card) => {
                        self.view.select_card(hit.column, card);
                        let _ = self.open_card_file();
                    }
                    None => self.view.select_column(hit.column),
                }
            }
            return true;
        }
        if viewer_area.contains(point) {
            self.focus_viewer();
            // Tabs row sits inside the border and the one-cell padding.
            if row == viewer_area.y + 1 && col >= viewer_area.x + 2 {
                self.viewer.select_tab_at(col - viewer_area.x - 2);
            }
            return true;
        }
        false
    }

    /// Mouse wheel at (`col`, `row`) over a column of the pipeline in the Enrage
    /// main area `area`: scrolls that column by one notch (`lines` as cards, at
    /// least one) without changing focus or selection. False when the point is
    /// not on a pipeline column.
    pub fn wheel_pipeline(
        &mut self,
        area: Rect,
        col: u16,
        row: u16,
        up: bool,
        lines: usize,
    ) -> bool {
        let [_, pipeline_area, _, _] = areas(area);
        let Some(hit) = pipeline::hit(pipeline_area, &self.view, col, row) else {
            return false;
        };
        let cards = (lines / usize::from(pipeline::CARD_HEIGHT)).max(1) as isize;
        let delta = if up { -cards } else { cards };
        let visible = pipeline::visible_rows(pipeline_area);
        self.view.scroll_by(hit.column, delta, visible);
        true
    }

    /// Mouse wheel at (`col`, `row`) over the Enrage main area `area` (same
    /// geometry as `click`). A file tab under the cursor scrolls in place, with
    /// no change of focus or selection. An agent tab is shown by the session
    /// view, so its id is returned for the caller to scroll the session. Nothing
    /// is returned for points outside the viewer.
    pub fn wheel(
        &mut self,
        area: Rect,
        col: u16,
        row: u16,
        up: bool,
        lines: usize,
    ) -> Option<String> {
        let [_, _, _, viewer_area] = areas(area);
        if !viewer_area.contains(ratatui::layout::Position::new(col, row)) {
            return None;
        }
        match self
            .viewer
            .tabs
            .get_mut(self.viewer.active)
            .map(|t| &mut t.content)?
        {
            Content::File(doc) if up => doc.scroll_up(lines),
            Content::File(doc) => doc.scroll_down(lines),
            Content::Agent(id) => return Some(id.clone()),
        }
        None
    }

    /// Moves the focus pipeline -> viewer -> orchestrator -> pipeline (or the
    /// reverse). Without an orchestrator panel the cycle has two slots.
    pub fn cycle_focus(&mut self, forward: bool) {
        let orch = self
            .role_panels
            .iter()
            .position(|p| p.role == Role::Orquestador);
        let slots = if orch.is_some() { 3 } else { 2 };
        let current = if self.viewer_focus {
            1
        } else if orch.is_some_and(|i| self.focus == i + 1) {
            2
        } else {
            0
        };
        let next = if forward {
            (current + 1) % slots
        } else {
            (current + slots - 1) % slots
        };
        match (next, orch) {
            (1, _) => self.focus_viewer(),
            (2, Some(i)) => {
                self.viewer_focus = false;
                self.focus = i + 1;
            }
            _ => self.focus_pipeline(),
        }
    }

    /// Routes a key to the focused slot: the viewer, the pipeline or a role
    /// panel. Returns a notice when the key failed (e.g. a file did not open).
    pub fn handle_key(&mut self, code: KeyCode) -> Option<String> {
        if self.viewer_focus {
            self.viewer.handle_key(code);
        } else if self.focus == 0 {
            if matches!(code, KeyCode::Char('v') | KeyCode::Enter) {
                return self.open_card_file().err();
            }
            self.view.on_key(code);
        } else if let Some(panel) = self.role_panels.get_mut(self.focus - 1) {
            panel.handle_key(code);
        }
        None
    }

    /// Applies one watcher event and rebuilds the pipeline from the result.
    /// State changes are applied in memory; additions and handoff changes
    /// re-read the harness from disk.
    pub fn apply_harness_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::FeatureStateChanged { id, to, .. } => {
                if let Some(feature) = self.harness.features.iter_mut().find(|f| &f.id == id) {
                    feature.state = *to;
                }
            }
            HarnessEvent::FeatureAdded { .. } | HarnessEvent::HandoffChanged { .. } => {
                if let Some(fresh) = harness::detect(&self.dir) {
                    self.harness = fresh;
                }
            }
        }
        self.rebuild_view();
    }

    /// Rebuilds the pipeline from `harness`, keeping the cursor and scroll where
    /// they were (clamped to the new column lengths).
    fn rebuild_view(&mut self) {
        let mut view = PipelineView::from_state(&self.harness);
        view.keep_cursor_from(&self.view);
        self.view = view;
    }
}

/// Key hints shown in the status bar while Enrage is active.
pub fn key_hints() -> String {
    format!(
        " Tab foco   flechas mover   v ver tarjeta   Enter abrir agente   [ ] agentes   Ctrl+O abrir ruta   o orquestador   Esc o E salir de {MODE_NAME}   q salir"
    )
}

/// Draws the Enrage view into the main area `area`: header and pipeline on the
/// left, viewer on the right. The orchestrator panel is drawn by the caller
/// (`ui.rs`) in the rect `areas` gives it.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    state: &EnrageState,
    interact: &Interact,
    usage: crate::usage::UsageLookup,
) {
    let [header, pipeline_area, _, viewer_area] = areas(area);

    let mut spans = vec![
        Span::styled(
            format!(" {} ", icons::g(Icon::Enrage)),
            Style::new().fg(theme::ACCENT),
        ),
        Span::styled(
            MODE_NAME,
            Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
        ),
    ];
    let summary = state.role_summary();
    spans.push(Span::styled(
        if summary.is_empty() {
            "  sin roles activos".to_string()
        } else {
            format!("  {summary}")
        },
        theme::dim(),
    ));
    let refining = state
        .viewer
        .active_feature()
        .and_then(|id| refining_label(interact.pool.list(), id));
    if let Some(label) = refining {
        spans.push(Span::styled(
            format!("  {label}"),
            Style::new().fg(theme::ACCENT),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), header);

    pipeline::render(frame, pipeline_area, &state.view);
    enrage_viewer::render(
        frame,
        viewer_area,
        &state.viewer,
        interact,
        state.viewer_focus,
        state.dir(),
        usage,
    );
}

/// Header label while feature `feature` is being refined: "Refinando:
/// agente/modelo" of the refiner session assigned to it. None when no
/// refiner instance holds the feature.
pub fn refining_label(instances: &[RoleInstance], feature: &str) -> Option<String> {
    let refiner = instances
        .iter()
        .find(|i| i.role == Role::Refinador && i.feature.as_deref() == Some(feature))?;
    Some(format!("Refinando: {}", refiner_who(refiner)))
}

fn refiner_who(instance: &RoleInstance) -> String {
    if instance.model.is_empty() {
        instance.agent_kind.clone()
    } else {
        format!("{}/{}", instance.agent_kind, instance.model)
    }
}

/// Rectangles of the Enrage view inside the main area: header, pipeline and
/// orchestrator panel stacked in the left column, viewer at the right (full height).
pub(crate) fn areas(main: Rect) -> [Rect; 4] {
    let (left, viewer) = crate::interact::split_main(main);
    let [header, pipeline, orchestrator] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Percentage(50),
        Constraint::Min(0),
    ])
    .areas(left);
    [header, pipeline, orchestrator, viewer]
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// Temp project dir holding `.claude/history.md`, removed on drop.
    pub(crate) struct FakeHarness(PathBuf);

    impl FakeHarness {
        pub(crate) fn new(tag: &str, history: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "dragon-tui-enrage-{tag}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join(".claude")).unwrap();
            fs::write(dir.join(".claude").join("history.md"), history).unwrap();
            Self(dir)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }

        pub(crate) fn write_history(&self, history: &str) {
            fs::write(self.0.join(".claude").join("history.md"), history).unwrap();
        }
    }

    impl Drop for FakeHarness {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) const HISTORY: &str = "id|slug|state|role|commit|commit_url\n\
        001|scaffold|ENDED|backend|abc123|\n\
        002|event-model|IN_PROCESS|backend||\n\
        003|layout|PENDING|frontend||\n";
}

#[cfg(test)]
mod tests {
    use super::test_support::{FakeHarness, HISTORY};
    use super::*;
    use crate::harness::FeatureState;
    use crate::roles::pool::RolePool;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn pool_with_roles() -> RolePool {
        let mut pool = RolePool::new();
        pool.spawn(Role::Programador, "claude", "haiku").unwrap();
        pool.spawn(Role::Programador, "claude", "haiku").unwrap();
        pool.spawn(Role::Tester, "claude", "haiku").unwrap();
        pool
    }

    fn rendered(state: &EnrageState, width: u16, height: u16) -> String {
        rendered_with(state, &quiet_interact(), width, height)
    }

    fn quiet_interact() -> Interact {
        struct NoFactory;
        impl crate::roles::pool::AdapterFactory for NoFactory {
            fn make(&self, _: &str, _: &str) -> Box<dyn crate::agent::adapter::AgentAdapter> {
                unreachable!("no instance is launched in these tests")
            }
        }
        Interact::new(std::sync::Arc::new(NoFactory))
    }

    fn rendered_with(state: &EnrageState, it: &Interact, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), state, it, &crate::usage::no_usage))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn load_is_none_without_history() {
        let dir =
            std::env::temp_dir().join(format!("dragon-tui-enrage-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(EnrageState::load(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_builds_pipeline_from_harness() {
        let fx = FakeHarness::new("load", HISTORY);
        let state = EnrageState::load(fx.path()).expect("harness present");
        assert_eq!(state.harness.features.len(), 3);
        assert!(state.role_panels.is_empty());
        assert_eq!(state.view.columns[3].len(), 1, "ENDED in Desplegar");
        assert_eq!(state.view.columns[1].len(), 1, "IN_PROCESS in Implementar");
        assert_eq!(state.view.columns[0].len(), 1, "PENDING in Refinar");
    }

    #[test]
    fn role_panels_one_per_role_in_pool() {
        let fx = FakeHarness::new("roles", HISTORY);
        let state = EnrageState::build(fx.path(), &pool_with_roles()).expect("harness");
        let roles: Vec<Role> = state.role_panels.iter().map(|p| p.role).collect();
        assert_eq!(roles, [Role::Programador, Role::Tester]);
        assert_eq!(
            state.role_panels[0].ids(),
            ["programador-1", "programador-2"]
        );
        assert_eq!(state.role_panels[1].ids(), ["tester-1"]);
    }

    #[test]
    fn state_change_event_moves_card_between_columns() {
        let fx = FakeHarness::new("change", HISTORY);
        let mut state = EnrageState::load(fx.path()).expect("harness");
        state.apply_harness_event(&HarnessEvent::FeatureStateChanged {
            id: "002".into(),
            from: FeatureState::InProcess,
            to: FeatureState::Testing,
        });
        assert!(state.view.columns[1].is_empty());
        assert_eq!(state.view.columns[2][0].id, "002");
        assert_eq!(state.harness.features[1].state, FeatureState::Testing);
    }

    #[test]
    fn added_feature_event_rereads_harness() {
        let fx = FakeHarness::new("added", HISTORY);
        let mut state = EnrageState::load(fx.path()).expect("harness");
        fx.write_history(&format!("{HISTORY}004|new-thing|PENDING|backend||\n"));
        state.apply_harness_event(&HarnessEvent::FeatureAdded { id: "004".into() });
        assert_eq!(state.view.columns[0].len(), 2);
        assert_eq!(state.view.columns[0][1].id, "004");
    }

    #[test]
    fn rebuild_keeps_cursor_column() {
        let fx = FakeHarness::new("cursor", HISTORY);
        let mut state = EnrageState::load(fx.path()).expect("harness");
        state.handle_key(KeyCode::Right);
        assert_eq!(state.view.cursor.column, 1);
        state.apply_harness_event(&HarnessEvent::FeatureStateChanged {
            id: "001".into(),
            from: FeatureState::Ended,
            to: FeatureState::Ended,
        });
        assert_eq!(state.view.cursor.column, 1);
    }

    #[test]
    fn render_shows_mode_name_columns_and_role_panels() {
        let fx = FakeHarness::new("render", HISTORY);
        let state = EnrageState::build(fx.path(), &pool_with_roles()).expect("harness");
        let text = rendered(&state, 120, 30);
        assert!(text.contains(MODE_NAME), "mode name missing");
        for title in ["Refinar", "Implementar", "Testear", "Desplegar"] {
            assert!(text.contains(title), "missing column {title}");
        }
        assert!(text.contains("Programador (2)"), "{text}");
        assert!(text.contains("Tester (1)"), "{text}");
    }

    #[test]
    fn render_without_roles_says_so() {
        let fx = FakeHarness::new("no-roles", HISTORY);
        let state = EnrageState::load(fx.path()).expect("harness");
        assert!(rendered(&state, 120, 30).contains("sin roles activos"));
    }

    #[test]
    fn focus_cycles_pipeline_viewer_orchestrator() {
        let fx = FakeHarness::new("focus", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_orchestrator()).expect("harness");
        let orch = state
            .role_panels
            .iter()
            .position(|p| p.role == Role::Orquestador)
            .unwrap()
            + 1;
        let mut seen = Vec::new();
        for _ in 0..4 {
            state.cycle_focus(true);
            seen.push((state.viewer_focus, state.focus));
        }
        assert_eq!(seen, [(true, 0), (false, orch), (false, 0), (true, 0)]);
        state.cycle_focus(false);
        assert_eq!((state.viewer_focus, state.focus), (false, 0), "backward");
        state.cycle_focus(false);
        assert_eq!((state.viewer_focus, state.focus), (false, orch));
    }

    #[test]
    fn focus_without_orchestrator_toggles_pipeline_and_viewer() {
        let fx = FakeHarness::new("focus2", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_roles()).expect("harness");
        state.cycle_focus(true);
        assert!(state.viewer_focus);
        state.cycle_focus(true);
        assert!(!state.viewer_focus && state.focus == 0);
    }

    #[test]
    fn keys_route_to_pipeline_or_viewer() {
        let fx = FakeHarness::new("route", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_roles()).expect("harness");
        state.handle_key(KeyCode::Right);
        assert_eq!(state.view.cursor.column, 1, "pipeline moves");

        state.open_instance("programador-1");
        state.open_instance("tester-1");
        state.focus_viewer();
        state.handle_key(KeyCode::Right);
        assert_eq!(state.view.cursor.column, 1, "pipeline untouched");
        state.cycle_instance(true);
        assert_eq!(
            state.selected_instance_id().as_deref(),
            Some("programador-1")
        );
        state.handle_key(KeyCode::Char('w'));
        assert_eq!(state.viewer.tabs.len(), 1);
        assert_eq!(state.selected_instance_id().as_deref(), Some("tester-1"));
    }

    #[test]
    fn cycling_from_pipeline_opens_agent_tabs_without_orchestrator() {
        let fx = FakeHarness::new("cycle-agents", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_orchestrator()).expect("harness");
        state.cycle_instance(true);
        assert_eq!(state.viewer.active_agent(), Some("programador-1"));
        state.cycle_instance(true);
        state.cycle_instance(true);
        assert_eq!(state.viewer.active_agent(), Some("tester-1"));
        state.cycle_instance(true);
        assert_eq!(state.viewer.active_agent(), Some("programador-1"), "wraps");
        assert!(
            !state.open_instance("orquestador-1"),
            "orchestrator not duplicated"
        );
        assert!(!state.open_instance("nope-9"));
        assert_eq!(state.viewer.tabs.len(), 3);
    }

    #[test]
    fn v_on_card_opens_feature_file_and_reports_missing() {
        let fx = FakeHarness::new("vkey", HISTORY);
        let dir = fx.path().join(".claude").join("features");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("001_scaffold.md"), "# Scaffold\ntexto").unwrap();
        let mut state = EnrageState::load(fx.path()).expect("harness");
        // Cursor starts on the first non-empty column; move to the card of 001 (Desplegar).
        state.view.select_column(3);
        assert_eq!(state.selected_card_id().as_deref(), Some("001"));
        assert!(state.handle_key(KeyCode::Char('v')).is_none());
        assert!(state.viewer_focus);
        assert_eq!(state.viewer.tabs[0].title, "001_scaffold.md");
        // 002 has no feature file in the fake harness: an empty tab with a note.
        state.focus_pipeline();
        state.view.select_column(1);
        assert!(state.handle_key(KeyCode::Char('v')).is_none());
        assert_eq!(state.viewer.active_feature(), Some("002"));
        let Content::File(doc) = &state.viewer.tabs[1].content else {
            panic!("feature tab expected");
        };
        assert!(doc.note.as_deref().unwrap().contains("aun no existe"));
    }

    #[test]
    fn enter_on_card_opens_its_feature_file_like_v() {
        let fx = FakeHarness::new("enterkey", HISTORY);
        let mut state = EnrageState::load(fx.path()).expect("harness");
        state.view.select_column(3);
        assert!(state.handle_key(KeyCode::Enter).is_none());
        assert!(state.viewer_focus);
        assert_eq!(state.viewer.active_feature(), Some("001"));
    }

    #[test]
    fn clicking_a_card_selects_it_and_opens_its_feature_file() {
        use crate::pipeline::column_areas;
        let fx = FakeHarness::new("clickcard", HISTORY);
        let mut state = EnrageState::load(fx.path()).expect("harness");
        let area = Rect::new(0, 0, 120, 40);
        let [_, pipeline_area, _, _] = areas(area);
        // Column 3 (Desplegar) holds feature 001; its first card sits below the header.
        let column = column_areas(pipeline_area)[3];
        let (x, y) = (column.x + 2, column.y + 3);
        assert!(state.click(area, x, y));
        assert_eq!(state.viewer.active_feature(), Some("001"));
        assert!(state.viewer_focus);
    }

    #[test]
    fn refining_label_names_the_refiner_assigned_to_the_feature() {
        let inst = |role, id: &str, agent: &str, model: &str, feature: Option<&str>| RoleInstance {
            id: id.into(),
            role,
            agent_kind: agent.into(),
            model: model.into(),
            launch: None,
            feature: feature.map(String::from),
        };
        let list = vec![
            inst(
                Role::Programador,
                "programador-1",
                "claude-code",
                "haiku",
                Some("002"),
            ),
            inst(
                Role::Refinador,
                "refinador-1",
                "codex",
                "terra",
                Some("003"),
            ),
        ];
        assert_eq!(
            refining_label(&list, "003").as_deref(),
            Some("Refinando: codex/terra")
        );
        // A programador on the feature is not a refiner; unassigned features have none.
        assert_eq!(refining_label(&list, "002"), None);
        assert_eq!(refining_label(&list, "004"), None);
        let bare = vec![inst(
            Role::Refinador,
            "refinador-2",
            "claude",
            "",
            Some("009"),
        )];
        assert_eq!(
            refining_label(&bare, "009").as_deref(),
            Some("Refinando: claude")
        );
    }

    #[test]
    fn open_file_rejects_paths_outside_project() {
        let fx = FakeHarness::new("outside", HISTORY);
        let mut state = EnrageState::load(fx.path()).expect("harness");
        assert!(state.open_file("../../etc/passwd").is_err());
        assert!(state.open_file(".claude/history.md").is_ok());
        assert!(state.viewer_focus);
    }

    fn pool_with_orchestrator() -> RolePool {
        let mut pool = pool_with_roles();
        pool.spawn(Role::Orquestador, "claude", "sonnet").unwrap();
        pool
    }

    #[test]
    fn header_summarises_roles_without_orchestrator_and_roles_are_not_panels() {
        let fx = FakeHarness::new("orch-row", HISTORY);
        let state = EnrageState::build(fx.path(), &pool_with_orchestrator()).expect("harness");
        let text = rendered(&state, 120, 30);
        assert!(!text.contains("Orquestador (1)"), "{text}");
        assert!(text.contains("Programador (2)"), "{text}");
        assert!(text.contains("Tester (1)"), "{text}");
        assert!(text.contains("Visor"), "{text}");
    }

    #[test]
    fn orchestrator_only_pool_has_no_roles_summary_and_empty_viewer() {
        let fx = FakeHarness::new("orch-only", HISTORY);
        let mut pool = RolePool::new();
        pool.spawn(Role::Orquestador, "claude", "sonnet").unwrap();
        let state = EnrageState::build(fx.path(), &pool).expect("harness");
        let text = rendered(&state, 120, 30);
        assert!(text.contains("sin roles activos"));
        assert!(text.contains("Sin elementos"));
    }

    #[test]
    fn viewer_renders_file_tab_with_line_numbers_and_agent_tab() {
        let fx = FakeHarness::new("render-tabs", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_roles()).expect("harness");
        state.open_file(".claude/history.md").unwrap();
        let text = rendered(&state, 120, 40);
        assert!(text.contains("history.md"), "{text}");
        assert!(text.contains("scaffold|ENDED"), "{text}");

        let mut it = quiet_interact();
        it.chats.insert(
            "tester-1".into(),
            vec![crate::interact::ChatLine {
                user: false,
                system: false,
                text: "hola desde tester".into(),
                peer: None,
                block: None,
            }],
        );
        state.open_instance("tester-1");
        let text = rendered_with(&state, &it, 120, 40);
        assert!(text.contains("tester-1"), "{text}");
        assert!(text.contains("hola desde tester"), "{text}");
        assert!(text.contains("history.md"), "file tab stays listed: {text}");
    }

    #[test]
    fn sync_pool_drops_tabs_of_closed_instances() {
        let fx = FakeHarness::new("sync-tabs", HISTORY);
        let mut pool = pool_with_roles();
        let mut state = EnrageState::build(fx.path(), &pool).expect("harness");
        state.open_instance("tester-1");
        state.open_instance("programador-1");
        state.focus_viewer();
        let mut smaller = RolePool::new();
        smaller.spawn(Role::Programador, "claude", "haiku").unwrap();
        pool = smaller;
        state.sync_pool(&pool);
        assert_eq!(state.viewer.tabs.len(), 1);
        assert_eq!(state.viewer.active_agent(), Some("programador-1"));
        assert!(state.viewer_focus, "viewer keeps the focus");
    }

    #[test]
    fn focus_role_still_selects_hidden_orchestrator() {
        let fx = FakeHarness::new("orch-focus", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_orchestrator()).expect("harness");
        state.focus_viewer();
        assert!(state.focus_role(Role::Orquestador));
        assert!(!state.viewer_focus);
        assert_eq!(
            state.selected_instance_id().as_deref(),
            Some("orquestador-1")
        );
        state.cycle_focus(true);
        assert_eq!(state.focus, 0, "Tab goes on to the pipeline");
    }
}
