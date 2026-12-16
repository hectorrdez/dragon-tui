//! Modo Enrage: when the working directory holds a dev harness, the main area
//! becomes the harness pipeline (top) and one panel per role (bottom).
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
use crate::harness::watcher::HarnessEvent;
use crate::harness::{self, HarnessState};
use crate::icons::{self, Icon};
use crate::panels::roles::{self, RolePanel};
use crate::pipeline::{self, PipelineView};
use crate::roles::Role;
use crate::roles::pool::RolePool;
use crate::theme;

/// Visible name of the harness mode. The only place it is defined.
pub const MODE_NAME: &str = "Enrage";

/// Everything the Enrage view shows. Focus slot 0 is the pipeline; slot `i`
/// (1-based) is `role_panels[i - 1]`. Tab and BackTab move between slots.
pub struct EnrageState {
    dir: PathBuf,
    pub view: PipelineView,
    pub role_panels: Vec<RolePanel>,
    pub harness: HarnessState,
    /// Focus slot: 0 = pipeline, `i` = role panel `i - 1`.
    pub focus: usize,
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
        })
    }

    /// Id of the instance selected in the focused role panel, if any.
    pub fn selected_instance_id(&self) -> Option<String> {
        let panel = self.role_panels.get(self.focus.checked_sub(1)?)?;
        panel.selected_id().map(String::from)
    }

    /// Indices of the role panels drawn in the bottom row. The orchestrator
    /// keeps its panel for selection and events, but its chat lives in the
    /// right column (feature 041), so it is not drawn here.
    fn row_indices(&self) -> Vec<usize> {
        self.role_panels
            .iter()
            .enumerate()
            .filter(|(_, p)| p.role != Role::Orquestador)
            .map(|(index, _)| index)
            .collect()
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
                self.focus = index + 1;
                true
            }
            None => false,
        }
    }

    /// Cycles (wrapping) the instance of the focused role panel.
    pub fn cycle_instance(&mut self, forward: bool) {
        if let Some(panel) = self
            .focus
            .checked_sub(1)
            .and_then(|i| self.role_panels.get_mut(i))
        {
            panel.cycle(forward);
        }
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
        let selected = self.selected_instance_id();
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
        self.focus = match &selected {
            Some(id) => self
                .role_panels
                .iter()
                .position(|p| p.ids().contains(&id.as_str()))
                .map_or(0, |i| i + 1),
            None => self.focus.min(self.role_panels.len()),
        };
    }

    /// Left click at (`col`, `row`) inside the Enrage view drawn in `area`:
    /// focuses the pipeline or the role panel under it and, on a tab, selects
    /// that instance. Returns true when something was hit.
    pub fn click(&mut self, area: Rect, col: u16, row: u16) -> bool {
        let [_, pipeline_area, roles_area] = areas(area);
        let point = ratatui::layout::Position::new(col, row);
        if pipeline_area.contains(point) {
            self.focus = 0;
            return true;
        }
        let shown = self.row_indices();
        for (rect, index) in role_rects(roles_area, shown.len()).into_iter().zip(shown) {
            if !rect.contains(point) {
                continue;
            }
            self.focus = index + 1;
            // Tabs row sits one cell inside the panel border.
            if row == rect.y + 1 && col > rect.x {
                self.role_panels[index].select_tab_at(col - rect.x - 1);
            }
            return true;
        }
        false
    }

    /// Moves the focus to the next (or previous) slot, wrapping around.
    /// Slots of the hidden orchestrator panel are skipped; `o` still reaches it.
    pub fn cycle_focus(&mut self, forward: bool) {
        let slots = self.role_panels.len() + 1;
        let mut next = self.focus;
        for _ in 0..slots {
            next = if forward {
                (next + 1) % slots
            } else {
                (next + slots - 1) % slots
            };
            if next == 0 || self.role_panels[next - 1].role != Role::Orquestador {
                break;
            }
        }
        self.focus = next;
    }

    /// Routes a key to the focused slot: the pipeline or the role panel.
    pub fn handle_key(&mut self, code: KeyCode) {
        if self.focus == 0 {
            self.view.on_key(code);
        } else if let Some(panel) = self.role_panels.get_mut(self.focus - 1) {
            panel.handle_key(code);
        }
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

    /// Rebuilds the pipeline from `harness`, keeping the cursor where it was
    /// (rows are clamped to the new column lengths).
    fn rebuild_view(&mut self) {
        let column = self.view.cursor.column;
        let rows = self.view.cursor.rows;
        let mut view = PipelineView::from_state(&self.harness);
        view.cursor.rows = rows;
        for (cards, row) in view.columns.iter().zip(view.cursor.rows.iter_mut()) {
            *row = (*row).min(cards.len().saturating_sub(1));
        }
        view.select_column(column);
        self.view = view;
    }
}

/// Key hints shown in the status bar while Enrage is active.
pub fn key_hints() -> String {
    format!(" Tab foco   flechas mover   o orquestador   Esc o E salir de {MODE_NAME}   q salir")
}

/// Draws the Enrage view into `area`: header, pipeline on top, role panels below.
pub fn render(frame: &mut Frame, area: Rect, state: &EnrageState) {
    let [header, pipeline_area, roles_area] = areas(area);

    let title = Line::from(vec![
        Span::styled(
            format!(" {} ", icons::g(Icon::Enrage)),
            Style::new().fg(theme::ACCENT),
        ),
        Span::styled(
            MODE_NAME,
            Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  pipeline y paneles por rol", theme::dim()),
    ]);
    frame.render_widget(Paragraph::new(title), header);

    pipeline::render(frame, pipeline_area, &state.view);
    render_role_row(frame, roles_area, state);
}

/// Header, pipeline and role-row rectangles of the Enrage view.
pub(crate) fn areas(area: Rect) -> [Rect; 3] {
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Percentage(50),
        Constraint::Min(0),
    ])
    .areas(area)
}

/// One rectangle per role panel inside the role row.
pub(crate) fn role_rects(area: Rect, count: usize) -> Vec<Rect> {
    if count == 0 {
        return Vec::new();
    }
    let columns: Vec<Constraint> = (0..count)
        .map(|_| Constraint::Ratio(1, count as u32))
        .collect();
    Layout::horizontal(columns).split(area).to_vec()
}

fn render_role_row(frame: &mut Frame, area: Rect, state: &EnrageState) {
    let shown = state.row_indices();
    if shown.is_empty() {
        let muted = Line::styled(" sin roles activos", Style::new().fg(theme::TEXT_SECONDARY));
        frame.render_widget(Paragraph::new(muted), area);
        return;
    }
    let rects = role_rects(area, shown.len());
    for (rect, index) in rects.into_iter().zip(shown) {
        roles::render(
            frame,
            rect,
            &state.role_panels[index],
            state.focus == index + 1,
        );
    }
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
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), state))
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
    fn focus_cycles_over_pipeline_and_role_panels() {
        let fx = FakeHarness::new("focus", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_roles()).expect("harness");
        assert_eq!(state.focus, 0);
        state.cycle_focus(true);
        assert_eq!(state.focus, 1);
        state.cycle_focus(true);
        assert_eq!(state.focus, 2);
        state.cycle_focus(true);
        assert_eq!(state.focus, 0, "wraps to pipeline");
        state.cycle_focus(false);
        assert_eq!(state.focus, 2, "backward wraps to last panel");
    }

    #[test]
    fn keys_route_to_focused_pipeline_or_role_panel() {
        let fx = FakeHarness::new("route", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_roles()).expect("harness");

        state.handle_key(KeyCode::Right);
        assert_eq!(state.view.cursor.column, 1, "pipeline moves");

        state.cycle_focus(true);
        state.handle_key(KeyCode::Right);
        assert_eq!(state.view.cursor.column, 1, "pipeline untouched");
        assert_eq!(state.role_panels[0].selected_id(), Some("programador-2"));
    }

    fn pool_with_orchestrator() -> RolePool {
        let mut pool = pool_with_roles();
        pool.spawn(Role::Orquestador, "claude", "sonnet").unwrap();
        pool
    }

    #[test]
    fn orchestrator_panel_is_not_drawn_in_bottom_row() {
        let fx = FakeHarness::new("orch-row", HISTORY);
        let state = EnrageState::build(fx.path(), &pool_with_orchestrator()).expect("harness");
        assert!(
            state
                .role_panels
                .iter()
                .any(|p| p.role == Role::Orquestador)
        );
        let text = rendered(&state, 120, 30);
        assert!(!text.contains("Orquestador (1)"), "{text}");
        assert!(text.contains("Programador (2)"), "{text}");
        assert!(text.contains("Tester (1)"), "{text}");
    }

    #[test]
    fn orchestrator_only_pool_shows_empty_bottom_row() {
        let fx = FakeHarness::new("orch-only", HISTORY);
        let mut pool = RolePool::new();
        pool.spawn(Role::Orquestador, "claude", "sonnet").unwrap();
        let state = EnrageState::build(fx.path(), &pool).expect("harness");
        assert!(rendered(&state, 120, 30).contains("sin roles activos"));
    }

    #[test]
    fn tab_cycle_skips_hidden_orchestrator_slot() {
        let fx = FakeHarness::new("orch-tab", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_orchestrator()).expect("harness");
        // Slots: 0 pipeline, 1 programador, 2 tester, 3 orquestador (hidden).
        let mut seen = Vec::new();
        for _ in 0..4 {
            state.cycle_focus(true);
            seen.push(state.focus);
        }
        assert_eq!(seen, [1, 2, 0, 1]);
        state.cycle_focus(false);
        assert_eq!(state.focus, 0, "backward also skips it");
    }

    #[test]
    fn focus_role_still_selects_hidden_orchestrator() {
        let fx = FakeHarness::new("orch-focus", HISTORY);
        let mut state = EnrageState::build(fx.path(), &pool_with_orchestrator()).expect("harness");
        assert!(state.focus_role(Role::Orquestador));
        assert_eq!(
            state.selected_instance_id().as_deref(),
            Some("orquestador-1")
        );
        state.cycle_focus(true);
        assert_eq!(
            state.focus, 0,
            "Tab leaves the hidden panel for the pipeline"
        );
    }
}
