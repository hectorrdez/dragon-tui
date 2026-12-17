//! Harness pipeline view: features as cards in four stage columns
//! (Refinar, Implementar, Testear, Desplegar).
//!
//! Read-only: `PipelineView` is built from a `HarnessState` and never writes to
//! the project. Shown by the Enrage mode (`enrage.rs`).

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};

use crate::harness::{FeatureInfo, FeatureState, HarnessState, KanbanConfig};
use crate::icons::Icon;
use crate::theme::{self, Status};

const STAGE_COUNT: usize = 4;
/// Rows per card: 2 text lines plus the top and bottom border.
const CARD_HEIGHT: u16 = 4;
/// Commit hashes are shown shortened to this many characters.
const SHORT_COMMIT: usize = 7;

/// Pipeline stage a feature sits in. Columns are shown in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Refinar,
    Implementar,
    Testear,
    Desplegar,
}

impl Stage {
    pub const ALL: [Stage; STAGE_COUNT] = [
        Stage::Refinar,
        Stage::Implementar,
        Stage::Testear,
        Stage::Desplegar,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Stage::Refinar => "Refinar",
            Stage::Implementar => "Implementar",
            Stage::Testear => "Testear",
            Stage::Desplegar => "Desplegar",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Stage::Refinar => Icon::StageRefine,
            Stage::Implementar => Icon::StageImplement,
            Stage::Testear => Icon::StageTest,
            Stage::Desplegar => Icon::StageDeploy,
        }
    }

    /// Column position, 0..4.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Column of a board stage key from `kanban.json` (`stages` keys): idea and
/// ready -> Refinar, doing -> Implementar, testing -> Testear, pre, review, pro
/// and done -> Desplegar. Unknown keys return `None`.
pub fn board_column(key: &str) -> Option<Stage> {
    match key {
        "idea" | "ready" => Some(Stage::Refinar),
        "doing" => Some(Stage::Implementar),
        "testing" => Some(Stage::Testear),
        "pre" | "review" | "pro" | "done" => Some(Stage::Desplegar),
        _ => None,
    }
}

/// Column of a feature from its `history.md` state and, optionally, the column
/// of its board stage (see `board_column`). This is the whole rule table:
///
/// - `PENDING` -> Refinar and `ENDED` -> Desplegar always; `history.md` wins.
/// - `IN_PROCESS` -> Implementar and `TESTING` -> Testear, but a board stage
///   that is one of those two columns refines them (the card moved on the
///   board before the history was rewritten). A board stage in any other
///   column contradicts the history and is ignored.
/// - `Other` (state the harness does not define) -> `None`, left off the board.
///
/// `board` = `None` gives the history-only mapping.
pub fn column_for(state: FeatureState, board: Option<Stage>) -> Option<Stage> {
    match state {
        FeatureState::Pending => Some(Stage::Refinar),
        FeatureState::Ended => Some(Stage::Desplegar),
        FeatureState::InProcess => refine(Stage::Implementar, board),
        FeatureState::Testing => refine(Stage::Testear, board),
        FeatureState::Other => None,
    }
}

/// Board column when it is one of the two columns history can name, else the
/// history column.
fn refine(history: Stage, board: Option<Stage>) -> Option<Stage> {
    match board {
        Some(Stage::Implementar) | Some(Stage::Testear) => board,
        _ => Some(history),
    }
}

/// Maps a feature to its pipeline stage.
///
/// Without a board (`kanban` is `None`) this is the history-only mapping of
/// `column_for`. With a board, the card's `board_stage` is looked up in
/// `kanban.stages` (unknown keys are ignored) and fed to `column_for`.
pub fn stage_of(feature: &FeatureInfo, kanban: Option<&KanbanConfig>) -> Option<Stage> {
    let board = kanban.and_then(|config| {
        let key = feature.board_stage.as_deref()?;
        config
            .stages
            .contains_key(key)
            .then(|| board_column(key))
            .flatten()
    });
    column_for(feature.state, board)
}

/// One feature shown as a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: String,
    pub slug: String,
    pub role: String,
    pub state: FeatureState,
    pub commit: Option<String>,
}

/// Selected column and, per column, the selected card row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cursor {
    pub column: usize,
    pub rows: [usize; STAGE_COUNT],
}

/// The four columns of cards plus the current selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PipelineView {
    pub columns: [Vec<Card>; STAGE_COUNT],
    pub cursor: Cursor,
}

impl PipelineView {
    /// Groups the harness features into stage columns, keeping `history.md` order.
    pub fn from_state(state: &HarnessState) -> Self {
        let mut columns: [Vec<Card>; STAGE_COUNT] = Default::default();
        for feature in &state.features {
            if let Some(stage) = stage_of(feature, state.kanban.as_ref()) {
                columns[stage.index()].push(Card {
                    id: feature.id.clone(),
                    slug: feature.slug.clone(),
                    role: feature.role.clone(),
                    state: feature.state,
                    commit: feature.commit.clone(),
                });
            }
        }
        Self {
            columns,
            cursor: Cursor::default(),
        }
    }

    /// Moves the column selection, keeping the row valid for the new column.
    pub fn select_column(&mut self, column: usize) {
        self.cursor.column = column.min(STAGE_COUNT - 1);
        let len = self.columns[self.cursor.column].len();
        let row = &mut self.cursor.rows[self.cursor.column];
        *row = (*row).min(len.saturating_sub(1));
    }

    /// Arrow-key navigation. Every move clamps at the edges.
    pub fn on_key(&mut self, code: KeyCode) {
        let column = self.cursor.column;
        match code {
            KeyCode::Left => self.select_column(column.saturating_sub(1)),
            KeyCode::Right => self.select_column(column + 1),
            KeyCode::Up => {
                let row = &mut self.cursor.rows[column];
                *row = row.saturating_sub(1);
            }
            KeyCode::Down => {
                let last = self.columns[column].len().saturating_sub(1);
                let row = &mut self.cursor.rows[column];
                *row = (*row + 1).min(last);
            }
            _ => {}
        }
    }
}

/// Color of a card's border, by the feature's history state.
fn state_color(state: FeatureState) -> Color {
    match state {
        FeatureState::InProcess => theme::ACCENT,
        FeatureState::Testing => Status::Idle.color(),
        FeatureState::Ended => Status::Running.color(),
        FeatureState::Pending | FeatureState::Other => theme::TEXT_SECONDARY,
    }
}

/// Rectangles of the four columns in `area`. Shared by `render` and by the
/// mouse hit test (`hit`), so a click lands on the cell that is drawn.
pub(crate) fn column_areas(area: Rect) -> [Rect; STAGE_COUNT] {
    Layout::horizontal([Constraint::Ratio(1, STAGE_COUNT as u32); STAGE_COUNT]).areas(area)
}

/// Header line and card body of a column drawn in `area`.
fn column_parts(area: Rect) -> (Rect, Rect) {
    let inner = theme::panel_block(Line::default(), false).inner(area);
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
    (header, body)
}

/// Cards drawn in `body` for a column of `len` cards with row `selected`
/// selected: the index of each card and its rectangle. The column scrolls just
/// enough to keep the selected card on screen.
fn card_slots(body: Rect, len: usize, selected: usize) -> Vec<(usize, Rect)> {
    let visible = (body.height / CARD_HEIGHT) as usize;
    if visible == 0 {
        return Vec::new();
    }
    let offset = (selected + 1).saturating_sub(visible);
    (offset..len)
        .take(visible)
        .enumerate()
        .map(|(slot, index)| {
            let rect = Rect::new(
                body.x,
                body.y + slot as u16 * CARD_HEIGHT,
                body.width,
                CARD_HEIGHT,
            );
            (index, rect)
        })
        .collect()
}

/// What a click on the pipeline hit: a column, and the card row when the click
/// was on a card (not on the empty space or the header of its column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelineHit {
    pub column: usize,
    pub card: Option<usize>,
}

/// Column and card at screen cell (`x`, `y`) of the pipeline drawn in `area`.
/// None when the cell is outside the four columns.
pub fn hit(area: Rect, view: &PipelineView, x: u16, y: u16) -> Option<PipelineHit> {
    let point = ratatui::layout::Position::new(x, y);
    let columns = column_areas(area);
    let column = columns.iter().position(|rect| rect.contains(point))?;
    let (_, body) = column_parts(columns[column]);
    let card = card_slots(body, view.columns[column].len(), view.cursor.rows[column])
        .into_iter()
        .find(|(_, rect)| rect.contains(point))
        .map(|(index, _)| index);
    Some(PipelineHit { column, card })
}

/// Draws the four columns into `area`.
pub fn render(frame: &mut Frame, area: Rect, view: &PipelineView) {
    let areas = column_areas(area);
    for stage in Stage::ALL {
        let index = stage.index();
        render_column(
            frame,
            areas[index],
            stage,
            &view.columns[index],
            view.cursor.column == index,
            view.cursor.rows[index],
        );
    }
}

fn render_column(
    frame: &mut Frame,
    area: Rect,
    stage: Stage,
    cards: &[Card],
    focused: bool,
    selected: usize,
) {
    let title = theme::panel_title(stage.icon(), stage.title(), Some(cards.len()), focused);
    frame.render_widget(theme::panel_block(title, focused), area);

    let (header, body) = column_parts(area);
    let count = cards.len();
    let noun = if count == 1 { "feature" } else { "features" };
    frame.render_widget(
        Paragraph::new(format!("{count} {noun}")).style(theme::dim()),
        header,
    );

    for (index, rect) in card_slots(body, count, selected) {
        render_card(frame, rect, &cards[index], focused && index == selected);
    }
}

fn render_card(frame: &mut Frame, area: Rect, card: &Card, selected: bool) {
    let block = Block::bordered()
        .border_style(Style::new().fg(state_color(card.state)))
        .style(Style::new().bg(theme::PANEL_BG));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let commit = card
        .commit
        .as_deref()
        .map(|hash| hash.chars().take(SHORT_COMMIT).collect::<String>())
        .unwrap_or_else(|| "-".to_string());
    let (head_style, meta_style) = if selected {
        (theme::selected_row_style(), theme::selected_row_style())
    } else {
        (
            Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
            Style::new().fg(theme::TEXT_SECONDARY),
        )
    };
    let lines = vec![
        Line::styled(format!("{} {}", card.id, card.slug), head_style),
        Line::styled(format!("{} {}", card.role, commit), meta_style),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 20;

    fn feature(id: &str, slug: &str, state: FeatureState) -> FeatureInfo {
        FeatureInfo {
            id: id.into(),
            slug: slug.into(),
            state,
            role: "backend".into(),
            commit: None,
            title: None,
            board_stage: None,
        }
    }

    /// Kanban config whose `stages` are the real board keys of this repo.
    fn board() -> KanbanConfig {
        let keys = [
            "idea", "ready", "doing", "testing", "pre", "review", "pro", "done",
        ];
        KanbanConfig {
            stages: keys
                .iter()
                .map(|k| (k.to_string(), Default::default()))
                .collect(),
            ..Default::default()
        }
    }

    fn on_board(mut f: FeatureInfo, key: &str) -> FeatureInfo {
        f.board_stage = Some(key.into());
        f
    }

    #[test]
    fn board_column_maps_every_stage_key() {
        let cases = [
            ("idea", Some(Stage::Refinar)),
            ("ready", Some(Stage::Refinar)),
            ("doing", Some(Stage::Implementar)),
            ("testing", Some(Stage::Testear)),
            ("pre", Some(Stage::Desplegar)),
            ("review", Some(Stage::Desplegar)),
            ("pro", Some(Stage::Desplegar)),
            ("done", Some(Stage::Desplegar)),
            ("nope", None),
        ];
        for (key, expected) in cases {
            assert_eq!(board_column(key), expected, "key {key}");
        }
    }

    #[test]
    fn column_for_history_only_without_board() {
        assert_eq!(
            column_for(FeatureState::Pending, None),
            Some(Stage::Refinar)
        );
        assert_eq!(
            column_for(FeatureState::InProcess, None),
            Some(Stage::Implementar)
        );
        assert_eq!(
            column_for(FeatureState::Testing, None),
            Some(Stage::Testear)
        );
        assert_eq!(
            column_for(FeatureState::Ended, None),
            Some(Stage::Desplegar)
        );
        assert_eq!(column_for(FeatureState::Other, None), None);
    }

    #[test]
    fn column_for_board_refines_only_in_process_and_testing() {
        // Board moved an in-process or testing card to a column history can name.
        assert_eq!(
            column_for(FeatureState::InProcess, Some(Stage::Testear)),
            Some(Stage::Testear)
        );
        assert_eq!(
            column_for(FeatureState::Testing, Some(Stage::Implementar)),
            Some(Stage::Implementar)
        );
        // Contradicting board stages are ignored: history wins.
        assert_eq!(
            column_for(FeatureState::InProcess, Some(Stage::Desplegar)),
            Some(Stage::Implementar)
        );
        assert_eq!(
            column_for(FeatureState::Testing, Some(Stage::Refinar)),
            Some(Stage::Testear)
        );
        // PENDING and ENDED are authoritative.
        assert_eq!(
            column_for(FeatureState::Pending, Some(Stage::Implementar)),
            Some(Stage::Refinar)
        );
        assert_eq!(
            column_for(FeatureState::Ended, Some(Stage::Testear)),
            Some(Stage::Desplegar)
        );
        // Unknown history state stays off the board even with a board stage.
        assert_eq!(column_for(FeatureState::Other, Some(Stage::Testear)), None);
    }

    #[test]
    fn stage_of_without_kanban_ignores_board_stage() {
        let f = on_board(feature("001", "a", FeatureState::InProcess), "testing");
        assert_eq!(stage_of(&f, None), Some(Stage::Implementar));
    }

    #[test]
    fn stage_of_with_kanban_uses_board_stage_when_consistent() {
        let kanban = board();
        let testing = on_board(feature("001", "a", FeatureState::InProcess), "testing");
        assert_eq!(stage_of(&testing, Some(&kanban)), Some(Stage::Testear));

        let contradicting = on_board(feature("002", "b", FeatureState::Ended), "doing");
        assert_eq!(
            stage_of(&contradicting, Some(&kanban)),
            Some(Stage::Desplegar)
        );

        let no_card_stage = feature("003", "c", FeatureState::Testing);
        assert_eq!(
            stage_of(&no_card_stage, Some(&kanban)),
            Some(Stage::Testear)
        );
    }

    #[test]
    fn stage_of_with_kanban_ignores_keys_not_in_board() {
        let kanban = KanbanConfig {
            stages: [("doing".to_string(), Default::default())].into(),
            ..Default::default()
        };
        let f = on_board(feature("001", "a", FeatureState::InProcess), "testing");
        assert_eq!(stage_of(&f, Some(&kanban)), Some(Stage::Implementar));
    }

    #[test]
    fn view_with_kanban_places_card_by_board_stage() {
        let state = HarnessState {
            features: vec![on_board(
                feature("002", "event-model", FeatureState::InProcess),
                "testing",
            )],
            kanban: Some(board()),
            handoff: None,
        };
        let view = PipelineView::from_state(&state);
        assert!(ids(&view, Stage::Implementar.index()).is_empty());
        assert_eq!(ids(&view, Stage::Testear.index()), ["002"]);
    }

    fn state_with(features: Vec<FeatureInfo>) -> HarnessState {
        HarnessState {
            features,
            kanban: None,
            handoff: None,
        }
    }

    fn ids(view: &PipelineView, column: usize) -> Vec<&str> {
        view.columns[column].iter().map(|c| c.id.as_str()).collect()
    }

    fn render_text(view: &PipelineView) -> String {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), view))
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
    fn stage_of_maps_each_history_state() {
        let kanban = KanbanConfig::default();
        let cases = [
            (FeatureState::Pending, Some(Stage::Refinar)),
            (FeatureState::InProcess, Some(Stage::Implementar)),
            (FeatureState::Testing, Some(Stage::Testear)),
            (FeatureState::Ended, Some(Stage::Desplegar)),
            (FeatureState::Other, None),
        ];
        for (state, expected) in cases {
            let f = feature("001", "a", state);
            assert_eq!(stage_of(&f, None), expected, "state {state:?}");
            assert_eq!(stage_of(&f, Some(&kanban)), expected, "state {state:?}");
        }
    }

    #[test]
    fn view_groups_features_into_their_columns() {
        let state = state_with(vec![
            feature("001", "scaffold", FeatureState::Ended),
            feature("002", "event-model", FeatureState::InProcess),
            feature("003", "session-store", FeatureState::Testing),
            feature("004", "layout", FeatureState::Pending),
            feature("005", "odd", FeatureState::Other),
            feature("006", "more", FeatureState::Pending),
        ]);
        let view = PipelineView::from_state(&state);

        assert_eq!(ids(&view, Stage::Refinar.index()), ["004", "006"]);
        assert_eq!(ids(&view, Stage::Implementar.index()), ["002"]);
        assert_eq!(ids(&view, Stage::Testear.index()), ["003"]);
        assert_eq!(ids(&view, Stage::Desplegar.index()), ["001"]);
        assert_eq!(view.columns.iter().map(Vec::len).sum::<usize>(), 5);
        assert_eq!(view.columns[0][0].slug, "layout");
        assert_eq!(view.columns[3][0].role, "backend");
    }

    #[test]
    fn feature_moves_column_when_its_state_changes() {
        let mut state = state_with(vec![feature("002", "event-model", FeatureState::InProcess)]);
        assert_eq!(
            ids(&PipelineView::from_state(&state), 1),
            ["002"],
            "starts in Implementar"
        );

        state.features[0].state = FeatureState::Testing;
        let view = PipelineView::from_state(&state);
        assert!(ids(&view, 1).is_empty());
        assert_eq!(ids(&view, 2), ["002"]);
    }

    #[test]
    fn render_shows_four_column_titles_and_card_id() {
        let view = PipelineView::from_state(&state_with(vec![feature(
            "002",
            "event-model",
            FeatureState::InProcess,
        )]));
        let text = render_text(&view);
        for title in ["Refinar", "Implementar", "Testear", "Desplegar"] {
            assert!(text.contains(title), "missing column {title}");
        }
        assert!(text.contains("002 event-model"));
    }

    #[test]
    fn column_selection_clamps_at_edges() {
        let mut view = PipelineView::from_state(&state_with(vec![]));
        view.on_key(KeyCode::Left);
        assert_eq!(view.cursor.column, 0);
        for _ in 0..10 {
            view.on_key(KeyCode::Right);
        }
        assert_eq!(view.cursor.column, STAGE_COUNT - 1);
        view.on_key(KeyCode::Left);
        assert_eq!(view.cursor.column, STAGE_COUNT - 2);
    }

    #[test]
    fn row_selection_clamps_within_column() {
        let state = state_with(vec![
            feature("001", "a", FeatureState::Pending),
            feature("002", "b", FeatureState::Pending),
        ]);
        let mut view = PipelineView::from_state(&state);
        view.on_key(KeyCode::Up);
        assert_eq!(view.cursor.rows[0], 0);
        for _ in 0..5 {
            view.on_key(KeyCode::Down);
        }
        assert_eq!(view.cursor.rows[0], 1);
        view.on_key(KeyCode::Up);
        assert_eq!(view.cursor.rows[0], 0);
    }

    #[test]
    fn down_in_empty_column_stays_at_zero() {
        let mut view = PipelineView::from_state(&state_with(vec![]));
        view.on_key(KeyCode::Down);
        assert_eq!(view.cursor.rows[0], 0);
    }

    #[test]
    fn moving_to_shorter_column_clamps_row() {
        let state = state_with(vec![
            feature("001", "a", FeatureState::Pending),
            feature("002", "b", FeatureState::Pending),
            feature("003", "c", FeatureState::Pending),
            feature("004", "d", FeatureState::InProcess),
        ]);
        let mut view = PipelineView::from_state(&state);
        view.on_key(KeyCode::Down);
        view.on_key(KeyCode::Down);
        assert_eq!(view.cursor.rows[0], 2);
        view.on_key(KeyCode::Right);
        assert_eq!(view.cursor.column, 1);
        assert_eq!(view.cursor.rows[1], 0);
    }

    #[test]
    fn long_column_scrolls_to_selected_card() {
        let features = (0..10)
            .map(|i| feature(&format!("{i:03}"), "slug", FeatureState::Pending))
            .collect();
        let mut view = PipelineView::from_state(&state_with(features));
        assert!(render_text(&view).contains("000 slug"));

        for _ in 0..9 {
            view.on_key(KeyCode::Down);
        }
        let text = render_text(&view);
        assert!(text.contains("009 slug"), "selected card must be visible");
        assert!(
            !text.contains("000 slug"),
            "top cards should have scrolled away"
        );
    }

    #[test]
    fn column_headers_show_stage_icon_and_count() {
        let view = PipelineView::from_state(&state_with(vec![
            feature("001", "a", FeatureState::Pending),
            feature("002", "b", FeatureState::Pending),
            feature("003", "c", FeatureState::Ended),
        ]));
        let text = render_text(&view);
        assert!(text.contains("◇ Refinar (2)"));
        assert!(text.contains("▣ Implementar (0)"));
        assert!(text.contains("◎ Testear (0)"));
        assert!(text.contains("➤ Desplegar (1)"));
    }
}
