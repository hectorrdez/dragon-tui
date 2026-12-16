//! Enrage transition: a short fire/flame sweep drawn over the new layout.
//!
//! Tick-based. The caller advances it once per tick; nothing here reads the
//! real clock, so every state is reproducible in tests.

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::theme;

/// Wall-clock length of one tick. The main loop uses it as the poll timeout
/// while a transition runs.
pub const TICK: Duration = Duration::from_millis(50);
/// Ticks in one full sweep: 20 * 50 ms = about 1 s.
pub const TOTAL_TICKS: u16 = 20;
/// Width of the flame band, as a fraction of the whole sweep.
const FRONT_BAND: f32 = 0.25;
/// Max random offset of the front per cell, so its edge is ragged.
const JITTER: f32 = 0.1;
/// Flame glyphs, from the densest (at the front) to the faintest (far ahead).
const FLAME_CHARS: [char; 11] = ['█', '▇', '▆', '▓', '▅', '▒', '▄', '░', '▃', '▂', '▁'];

/// Whether the sweep is entering or leaving Enrage mode. `Exit` mirrors the
/// sweep so the flame starts from the opposite corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Enter,
    Exit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    pub tick: u16,
    pub total: u16,
    pub direction: Direction,
    pub skipped: bool,
    reduced_motion: bool,
}

impl Transition {
    /// New sweep at tick 0. With `reduced_motion` it is done from the start,
    /// so no intermediate frame is ever drawn.
    pub fn new(direction: Direction, reduced_motion: bool) -> Self {
        Self {
            tick: 0,
            total: TOTAL_TICKS,
            direction,
            skipped: false,
            reduced_motion,
        }
    }

    /// Moves the sweep one tick forward. Does nothing once done.
    pub fn advance(&mut self) {
        if self.tick < self.total {
            self.tick += 1;
        }
    }

    /// Finishes the sweep immediately (any key press).
    pub fn skip(&mut self) {
        self.skipped = true;
        self.tick = self.total;
    }

    pub fn is_done(&self) -> bool {
        self.reduced_motion || self.skipped || self.tick >= self.total
    }

    /// 0.0 at the start, 1.0 when done. Never decreases as ticks advance.
    pub fn progress(&self) -> f32 {
        if self.is_done() {
            return 1.0;
        }
        f32::from(self.tick) / f32::from(self.total)
    }
}

/// Glyph and color of the flame covering cell `(x, y)` in a `w` x `h` area, or
/// `None` when the cell is already revealed (behind the front) or nothing is
/// burning (`progress >= 1.0`).
///
/// The front rises from the bottom-left corner to the top-right one. `seed`
/// (the tick, usually) makes the flicker change between frames while staying
/// deterministic for a given input.
pub fn flame_cell(
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    progress: f32,
    seed: u32,
) -> Option<(char, Color)> {
    if w == 0 || h == 0 || x >= w || y >= h || progress >= 1.0 {
        return None;
    }
    let nx = normalized(x, w);
    let ny = normalized(h - 1 - y, h);
    // Tick at which the front reaches this cell, in 0..=1.
    let arrival = 0.5 * nx + 0.5 * ny;

    let hash = hash(x, y, seed);
    let noise = hash as f32 / u32::MAX as f32;
    let reach = arrival + (noise * 2.0 - 1.0) * JITTER;

    if reach < progress {
        return None;
    }
    // 0.0 right at the front, 1.0 at the far edge of the band.
    let distance = ((reach - progress) / FRONT_BAND).min(1.0);
    let flicker = (hash & 1) as usize;
    let index = ((distance * 10.0) as usize + flicker).min(FLAME_CHARS.len() - 1);
    let color = if distance < 0.5 {
        theme::ACCENT
    } else {
        theme::ACCENT_SECONDARY
    };
    Some((FLAME_CHARS[index], color))
}

/// Position of `value` within `0..span` mapped to `0.0..=1.0`.
fn normalized(value: u16, span: u16) -> f32 {
    if span <= 1 {
        return 0.0;
    }
    f32::from(value) / f32::from(span - 1)
}

/// Small integer hash (xorshift-multiply mix). Not cryptographic; it only needs
/// to look random across cells.
fn hash(x: u16, y: u16, seed: u32) -> u32 {
    let mut h = u32::from(x).wrapping_mul(0x9E37_79B1)
        ^ u32::from(y).wrapping_mul(0x85EB_CA77)
        ^ seed.wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    h
}

/// Paints the flame over `area` of the current frame. Cells behind the front
/// keep what was already drawn (the new layout); nothing is painted once the
/// transition is done.
pub fn render_overlay(frame: &mut Frame, area: Rect, transition: &Transition) {
    if transition.is_done() {
        return;
    }
    let progress = transition.progress();
    let seed = u32::from(transition.tick);
    let buffer = frame.buffer_mut();
    for row in 0..area.height {
        for col in 0..area.width {
            let (x, y) = match transition.direction {
                Direction::Enter => (col, row),
                Direction::Exit => (area.width - 1 - col, area.height - 1 - row),
            };
            if let Some((symbol, color)) = flame_cell(x, y, area.width, area.height, progress, seed)
            {
                let cell = &mut buffer[(area.x + col, area.y + row)];
                cell.set_char(symbol);
                cell.set_fg(color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::Paragraph;

    const W: u16 = 20;
    const H: u16 = 5;

    fn advance_n(transition: &mut Transition, ticks: u16) {
        for _ in 0..ticks {
            transition.advance();
        }
    }

    #[test]
    fn progress_is_monotonic() {
        let mut transition = Transition::new(Direction::Enter, false);
        let mut last = transition.progress();
        assert_eq!(last, 0.0);
        for _ in 0..TOTAL_TICKS + 3 {
            transition.advance();
            let now = transition.progress();
            assert!(now >= last, "progress went back: {last} -> {now}");
            last = now;
        }
        assert_eq!(last, 1.0);
    }

    #[test]
    fn done_after_total_ticks() {
        let mut transition = Transition::new(Direction::Enter, false);
        advance_n(&mut transition, TOTAL_TICKS - 1);
        assert!(!transition.is_done());
        transition.advance();
        assert!(transition.is_done());
        assert_eq!(transition.tick, TOTAL_TICKS, "advance stops at total");
    }

    #[test]
    fn skip_finishes_immediately() {
        let mut transition = Transition::new(Direction::Exit, false);
        transition.advance();
        transition.skip();
        assert!(transition.is_done());
        assert!(transition.skipped);
        assert_eq!(transition.progress(), 1.0);
    }

    #[test]
    fn reduced_motion_never_animates() {
        let transition = Transition::new(Direction::Enter, true);
        assert!(transition.is_done());
        assert_eq!(transition.progress(), 1.0);
    }

    #[test]
    fn flame_cell_is_deterministic() {
        // Top-left reaches the front last, so it is burning at 0.4.
        let first = flame_cell(0, 0, W, H, 0.4, 7);
        let second = flame_cell(0, 0, W, H, 0.4, 7);
        assert_eq!(first, second);
        assert!(first.is_some());
    }

    #[test]
    fn flame_cell_is_none_at_full_progress() {
        for y in 0..H {
            for x in 0..W {
                assert_eq!(flame_cell(x, y, W, H, 1.0, 0), None);
            }
        }
    }

    #[test]
    fn flame_cell_uses_theme_colors_and_block_glyphs() {
        let (symbol, color) = flame_cell(0, H - 1, W, H, 0.0, 1).expect("flame at start");
        assert!(FLAME_CHARS.contains(&symbol));
        assert!(color == theme::ACCENT || color == theme::ACCENT_SECONDARY);
    }

    #[test]
    fn front_moves_with_progress() {
        // Bottom-left is revealed first, top-right last.
        assert!(flame_cell(0, H - 1, W, H, 0.5, 0).is_none());
        assert!(flame_cell(W - 1, 0, W, H, 0.5, 0).is_some());

        // Flame only shrinks as progress grows: a cell burning at a later
        // progress was already burning earlier.
        for y in 0..H {
            for x in 0..W {
                if flame_cell(x, y, W, H, 0.8, 3).is_some() {
                    assert!(flame_cell(x, y, W, H, 0.2, 3).is_some());
                }
            }
        }
        let count = |p: f32| {
            (0..H)
                .flat_map(|y| (0..W).map(move |x| (x, y)))
                .filter(|&(x, y)| flame_cell(x, y, W, H, p, 3).is_some())
                .count()
        };
        assert!(count(0.2) > count(0.8));
    }

    #[test]
    fn overlay_paints_some_cells_mid_sweep() {
        let area = Rect::new(0, 0, W, H);
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        let mut transition = Transition::new(Direction::Enter, false);
        advance_n(&mut transition, TOTAL_TICKS / 2);

        let body = vec!["x".repeat(W as usize); H as usize].join("\n");
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new(body.as_str()), area);
                render_overlay(frame, area, &transition);
            })
            .unwrap();

        let buffer = terminal.backend().buffer().clone();
        let symbols: Vec<&str> = buffer.content().iter().map(|c| c.symbol()).collect();
        let painted = symbols.iter().filter(|s| **s != "x").count();
        let revealed = symbols.iter().filter(|s| **s == "x").count();
        assert!(painted > 0, "mid sweep must paint flame");
        assert!(revealed > 0, "mid sweep must leave revealed cells");
    }

    #[test]
    fn overlay_paints_nothing_when_done() {
        let area = Rect::new(0, 0, W, H);
        let mut terminal = Terminal::new(TestBackend::new(W, H)).unwrap();
        let mut transition = Transition::new(Direction::Exit, false);
        advance_n(&mut transition, TOTAL_TICKS);

        let body = vec!["x".repeat(W as usize); H as usize].join("\n");
        terminal
            .draw(|frame| {
                frame.render_widget(Paragraph::new(body.as_str()), area);
                render_overlay(frame, area, &transition);
            })
            .unwrap();

        let buffer = terminal.backend().buffer().clone();
        assert!(buffer.content().iter().all(|c| c.symbol() == "x"));
    }
}
