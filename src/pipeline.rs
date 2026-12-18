//! Harness pipeline view: features as cards in four stage columns
//! (Refinar, Implementar, Testear, Desplegar).
//!
//! Read-only: `PipelineView` is built from a `HarnessState` and never writes to
//! the project. Shown by the Enrage mode (`enrage.rs`).

use std::cell::Cell;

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
pub(crate) const CARD_HEIGHT: u16 = 4;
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

/// Selected column and, per column, the selected card row and the first card
/// shown (`scroll`). The scroll is its own state: the wheel moves it without
/// moving the selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cursor {
    pub column: usize,
    pub rows: [usize; STAGE_COUNT],
    pub scroll: [usize; STAGE_COUNT],
}

/// The four columns of cards plus the current selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PipelineView {
    pub columns: [Vec<Card>; STAGE_COUNT],
    pub cursor: Cursor,
    /// Card rows that fit per column, recorded by the last `render` (0 before it).
    visible: Cell<[usize; STAGE_COUNT]>,
}

/// Smallest scroll that keeps `selected` inside the `visible` rows, never past
/// the last full page (`len - visible`).
pub fn clamp_scroll(offset: usize, selected: usize, visible: usize, len: usize) -> usize {
    if visible == 0 {
        return 0;
    }
    let max = len.saturating_sub(visible);
    let mut offset = offset.min(max);
    if selected < offset {
        offset = selected;
    } else if selected >= offset + visible {
        offset = selected + 1 - visible;
    }
    offset.min(max)
}

/// Largest scroll that still shows a full page: `len - visible`, or 0 when no
/// row is shown.
fn max_offset(len: usize, visible: usize) -> usize {
    if visible == 0 {
        0
    } else {
        len.saturating_sub(visible)
    }
}

/// Card rows that fit in the body of a column drawn in `area` (the pipeline area).
pub(crate) fn visible_rows(area: Rect) -> usize {
    let (_, body) = column_parts(column_areas(area)[0]);
    (body.height / CARD_HEIGHT) as usize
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
            visible: Cell::new([0; STAGE_COUNT]),
        }
    }

    /// Card rows that fit in `column` at the last render.
    pub fn visible(&self, column: usize) -> usize {
        self.visible.get()[column]
    }

    /// Carries the cursor (rows, scroll) and the last drawn height of `previous`
    /// into this view, clamped to the new columns. Used when the cards are rebuilt.
    /// Only a selection that really moved (its card went away) is brought into
    /// view, and only in the focused column; other scrolls (the wheel) are kept.
    pub fn keep_cursor_from(&mut self, previous: &PipelineView) {
        self.visible.set(previous.visible.get());
        let focused = previous.cursor.column.min(STAGE_COUNT - 1);
        self.cursor.column = focused;
        for column in 0..STAGE_COUNT {
            let len = self.columns[column].len();
            let visible = self.visible(column);
            let kept = previous.cursor.rows[column];
            let row = kept.min(len.saturating_sub(1));
            self.cursor.rows[column] = row;
            let scroll = previous.cursor.scroll[column];
            self.cursor.scroll[column] = if column == focused && row != kept {
                clamp_scroll(scroll, row, visible, len)
            } else {
                scroll.min(max_offset(len, visible))
            };
        }
    }

    /// Moves the column selection, keeping the row index valid for the new
    /// column. The scroll of every column is left as it is (the wheel state).
    pub fn select_column(&mut self, column: usize) {
        self.cursor.column = column.min(STAGE_COUNT - 1);
        let column = self.cursor.column;
        let len = self.columns[column].len();
        self.cursor.rows[column] = self.cursor.rows[column].min(len.saturating_sub(1));
    }

    /// Selects card `row` of `column` (a click on a card) and scrolls just
    /// enough to keep it visible.
    pub fn select_card(&mut self, column: usize, row: usize) {
        self.select_column(column);
        let row = row.min(self.columns[column].len().saturating_sub(1));
        self.move_row(column, row);
    }

    /// Selects `row` in `column` and scrolls just enough to keep it visible.
    fn move_row(&mut self, column: usize, row: usize) {
        let len = self.columns[column].len();
        self.cursor.rows[column] = row;
        self.cursor.scroll[column] =
            clamp_scroll(self.cursor.scroll[column], row, self.visible(column), len);
    }

    /// Wheel or other scroll of `column` by `delta` cards, with `visible` rows on
    /// screen. Moves only the view: the selection and the focus stay. Starts from
    /// the offset that is drawn (so a stale stored offset cannot hide a wheel
    /// step) and stops at the first card and at the last full page.
    pub fn scroll_by(&mut self, column: usize, delta: isize, visible: usize) {
        let max = max_offset(self.columns[column].len(), visible);
        let base = self.cursor.scroll[column].min(max);
        let next = (base as isize + delta).clamp(0, max as isize);
        self.cursor.scroll[column] = next as usize;
    }

    /// Keys: arrows move within and between columns; PageUp/PageDown move by a
    /// page (the visible rows), Home/End to the first and last card. Every move
    /// clamps at the edges.
    pub fn on_key(&mut self, code: KeyCode) {
        let column = self.cursor.column;
        let row = self.cursor.rows[column];
        let last = self.columns[column].len().saturating_sub(1);
        let page = self.visible(column).max(1);
        match code {
            KeyCode::Left => self.select_column(column.saturating_sub(1)),
            KeyCode::Right => self.select_column(column + 1),
            KeyCode::Up => self.move_row(column, row.saturating_sub(1)),
            KeyCode::Down => self.move_row(column, (row + 1).min(last)),
            KeyCode::PageUp => self.move_row(column, row.saturating_sub(page)),
            KeyCode::PageDown => self.move_row(column, (row + page).min(last)),
            KeyCode::Home => self.move_row(column, 0),
            KeyCode::End => self.move_row(column, last),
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

/// Scroll in effect for `column` with `visible` rows: the stored one, never
/// past the last full page. Shared by `render` and `hit`.
fn effective_offset(view: &PipelineView, column: usize, visible: usize) -> usize {
    view.cursor.scroll[column].min(max_offset(view.columns[column].len(), visible))
}

/// Cards drawn in `body` for a column of `len` cards, starting at card `offset`:
/// the index of each card and its rectangle.
fn card_slots(body: Rect, len: usize, offset: usize) -> Vec<(usize, Rect)> {
    let visible = (body.height / CARD_HEIGHT) as usize;
    if visible == 0 {
        return Vec::new();
    }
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
    let visible = (body.height / CARD_HEIGHT) as usize;
    let offset = effective_offset(view, column, visible);
    let card = card_slots(body, view.columns[column].len(), offset)
        .into_iter()
        .find(|(_, rect)| rect.contains(point))
        .map(|(index, _)| index);
    Some(PipelineHit { column, card })
}

/// Draws the four columns into `area`.
pub fn render(frame: &mut Frame, area: Rect, view: &PipelineView) {
    let areas = column_areas(area);
    let mut visible = [0; STAGE_COUNT];
    for stage in Stage::ALL {
        let index = stage.index();
        let (_, body) = column_parts(areas[index]);
        visible[index] = (body.height / CARD_HEIGHT) as usize;
        render_column(
            frame,
            areas[index],
            stage,
            &view.columns[index],
            view.cursor.column == index,
            view.cursor.rows[index],
            effective_offset(view, index, visible[index]),
        );
    }
    view.visible.set(visible);
}

fn render_column(
    frame: &mut Frame,
    area: Rect,
    stage: Stage,
    cards: &[Card],
    focused: bool,
    selected: usize,
    offset: usize,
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

    for (index, rect) in card_slots(body, count, offset) {
        render_card(frame, rect, &cards[index], focused && index == selected);
    }
}

/// `id slug` on one row. When it does not fit, the id (long in workspace mode:
/// `frontend-testing:004`) is ellipsized first so the slug stays visible.
fn card_head(id: &str, slug: &str, width: u16) -> String {
    let width = usize::from(width);
    let slug_len = slug.chars().count();
    let id_len = id.chars().count();
    if id_len + 1 + slug_len <= width {
        return format!("{id} {slug}");
    }
    // Keep at least 4 columns for the id; the slug gets the rest.
    let id_room = width.saturating_sub(slug_len + 1).max(4).min(id_len);
    let shown: String = if id_room < id_len {
        let mut cut: String = id.chars().take(id_room.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        id.to_string()
    };
    format!("{shown} {slug}")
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
        Line::styled(card_head(&card.id, &card.slug, inner.width), head_style),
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
            repo: String::new(),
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
    fn long_workspace_id_is_ellipsized_and_keeps_the_slug_in_a_narrow_card() {
        let card = Card {
            id: "frontend-testing:004".into(),
            slug: "login-flow".into(),
            role: "backend".into(),
            state: FeatureState::Pending,
            commit: None,
        };
        let mut terminal = Terminal::new(TestBackend::new(22, 4)).unwrap();
        terminal
            .draw(|frame| render_card(frame, frame.area(), &card, false))
            .unwrap();
        let row: String = (1..21)
            .map(|x| terminal.backend().buffer()[(x, 1)].symbol().to_string())
            .collect();
        assert!(row.contains("login-flow"), "{row}");
        assert!(row.contains('…'), "{row}");
        assert_eq!(card_head("001", "x", 30), "001 x");
        assert_eq!(
            card_head("frontend-testing:004", "a", 80),
            "frontend-testing:004 a"
        );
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

    /// Ten pending cards in the first column.
    fn ten_pending() -> PipelineView {
        let features = (0..10)
            .map(|i| feature(&format!("{i:03}"), "slug", FeatureState::Pending))
            .collect();
        PipelineView::from_state(&state_with(features))
    }

    /// The view as if the last render had fit `rows` cards per column.
    fn with_visible(view: &PipelineView, rows: usize) -> PipelineView {
        let view = view.clone();
        view.visible.set([rows; STAGE_COUNT]);
        view
    }

    #[test]
    fn clamp_scroll_keeps_selection_visible_within_bounds() {
        assert_eq!(clamp_scroll(0, 5, 3, 10), 3);
        assert_eq!(clamp_scroll(5, 1, 3, 10), 1);
        assert_eq!(clamp_scroll(9, 9, 3, 10), 7);
        assert_eq!(clamp_scroll(4, 4, 3, 2), 0, "fewer cards than rows");
        assert_eq!(clamp_scroll(4, 0, 0, 10), 0, "no rows shown");
    }

    #[test]
    fn scroll_by_moves_the_view_and_stops_at_both_ends() {
        let mut view = ten_pending();
        view.scroll_by(0, 2, 3);
        assert_eq!(view.cursor.scroll[0], 2);
        assert_eq!(view.cursor.rows[0], 0, "wheel does not move the selection");
        view.scroll_by(0, 100, 3);
        assert_eq!(view.cursor.scroll[0], 7, "stops at len - visible");
        view.scroll_by(0, -100, 3);
        assert_eq!(view.cursor.scroll[0], 0, "stops at the first card");
        view.scroll_by(0, -1, 3);
        assert_eq!(view.cursor.scroll[0], 0);
    }

    #[test]
    fn page_and_home_end_keys_move_the_selection_by_pages() {
        let mut view = with_visible(&ten_pending(), 3);
        view.on_key(KeyCode::PageDown);
        assert_eq!((view.cursor.rows[0], view.cursor.scroll[0]), (3, 1));
        view.on_key(KeyCode::PageDown);
        view.on_key(KeyCode::PageDown);
        assert_eq!((view.cursor.rows[0], view.cursor.scroll[0]), (9, 7));
        view.on_key(KeyCode::PageDown);
        assert_eq!(view.cursor.rows[0], 9, "clamps at the last card");
        view.on_key(KeyCode::PageUp);
        assert_eq!((view.cursor.rows[0], view.cursor.scroll[0]), (6, 6));
        view.on_key(KeyCode::Home);
        assert_eq!((view.cursor.rows[0], view.cursor.scroll[0]), (0, 0));
        view.on_key(KeyCode::End);
        assert_eq!((view.cursor.rows[0], view.cursor.scroll[0]), (9, 7));
    }

    #[test]
    fn selection_outside_the_view_scrolls_it_and_inside_does_not() {
        let mut view = with_visible(&ten_pending(), 3);
        for _ in 0..3 {
            view.on_key(KeyCode::Down);
        }
        assert_eq!((view.cursor.rows[0], view.cursor.scroll[0]), (3, 1));
        for _ in 0..3 {
            view.on_key(KeyCode::Up);
        }
        assert_eq!((view.cursor.rows[0], view.cursor.scroll[0]), (0, 0));
        view.on_key(KeyCode::End);
        view.on_key(KeyCode::Up);
        assert_eq!(
            (view.cursor.rows[0], view.cursor.scroll[0]),
            (8, 7),
            "moving inside the view keeps the scroll"
        );
    }

    #[test]
    fn select_column_keeps_the_wheel_scroll_of_each_column() {
        let mut view = ten_pending();
        view.visible.set([3; STAGE_COUNT]);
        view.scroll_by(0, 2, 3);
        view.select_column(1);
        view.select_column(0);
        assert_eq!(
            view.cursor.scroll[0], 2,
            "switching columns does not reset the wheel"
        );
    }

    #[test]
    fn select_card_on_a_scrolled_column_does_not_jump_the_view() {
        let mut view = ten_pending();
        view.visible.set([3; STAGE_COUNT]);
        view.scroll_by(0, 3, 3);
        assert_eq!(view.cursor.scroll[0], 3);
        view.select_card(0, 4);
        assert_eq!(view.cursor.rows[0], 4);
        assert_eq!(
            view.cursor.scroll[0], 3,
            "clicked card was already on screen"
        );
    }

    #[test]
    fn rebuild_keeps_wheel_scroll_but_follows_a_moved_selection() {
        let mut previous = ten_pending();
        previous.visible.set([3; STAGE_COUNT]);
        previous.scroll_by(0, 4, 3);
        let mut next = ten_pending();
        next.keep_cursor_from(&previous);
        assert_eq!(next.cursor.scroll[0], 4, "selection unchanged: wheel kept");

        // The selected card is gone: the new selection must be on screen.
        let features = (0..3)
            .map(|i| feature(&format!("{i:03}"), "slug", FeatureState::Pending))
            .collect();
        let mut shorter = PipelineView::from_state(&state_with(features));
        shorter.visible.set([3; STAGE_COUNT]);
        previous.cursor.rows[0] = 9;
        shorter.keep_cursor_from(&previous);
        assert_eq!(shorter.cursor.rows[0], 2);
        assert_eq!(shorter.cursor.scroll[0], 0, "3 cards fit in 3 rows");
    }

    #[test]
    fn scroll_by_starts_from_the_drawn_offset_and_never_scrolls_without_rows() {
        let mut view = ten_pending();
        view.visible.set([3; STAGE_COUNT]);
        view.cursor.scroll[0] = 20; // stale: drawn as 7 (len - visible)
        view.scroll_by(0, -1, 3);
        assert_eq!(
            view.cursor.scroll[0], 6,
            "one step up from the drawn offset"
        );
        view.scroll_by(0, 100, 0);
        assert_eq!(view.cursor.scroll[0], 0, "no rows shown: nothing to scroll");
    }

    #[test]
    fn hit_finds_the_card_drawn_after_scrolling() {
        let mut view = ten_pending();
        let area = Rect::new(0, 0, WIDTH, HEIGHT);
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &view))
            .unwrap();
        let rows = view.visible(0);
        assert!(rows > 0 && rows < 10, "the column must scroll");

        view.scroll_by(0, 2, rows);
        terminal
            .draw(|frame| render(frame, frame.area(), &view))
            .unwrap();
        let text = render_text(&view);
        assert!(text.contains("002 slug"), "scrolled card is drawn");
        assert!(!text.contains("000 slug"), "first card scrolled away");

        let (_, body) = column_parts(column_areas(area)[0]);
        let hit = hit(area, &view, body.x + 1, body.y + 1).unwrap();
        assert_eq!(
            hit,
            PipelineHit {
                column: 0,
                card: Some(2)
            }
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
