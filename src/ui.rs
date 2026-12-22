use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::app::{App, Focus, MenuField, Role};
use crate::art::ArtSize;
use crate::enrage::{self, MODE_NAME};
use crate::icons::{self, Icon};
use crate::input_box;
use crate::interact;
use crate::orchestrator;
use crate::panels::{agents, detail};
use crate::settings;
use crate::theme;

const TITLE_CONVERSATIONS: &str = "Conversaciones";
const TITLE_CHAT: &str = "Chat";

/// Key hints shown on the bottom bar (groups split by 3 spaces, key first).
const KEY_HINTS: &str = "Tab foco   Enter enviar   Ctrl+N nueva   F2 ajustes   q salir";
/// Key hints shown while the agent detail view is open.
/// Key hints with the conversations list focused.
const CONVERSATION_KEY_HINTS: &str =
    "Tab foco   Enter abrir   x cerrar   D eliminar   Ctrl+N nueva   q salir";
/// Key hints with the agents panel focused.
const AGENT_KEY_HINTS: &str =
    "Tab foco   Enter detalle   x cerrar   D eliminar   Ctrl+N nueva   q salir";
const DETAIL_KEY_HINTS: &str = "Esc volver   Enter expandir";

/// Shown in the chat panel while there are no conversations.
pub const WELCOME_HINT: &str = "Pulsa Ctrl+N para crear una nueva conversación";
const EMPTY_CONVERSATIONS: &str = "Sin conversaciones";

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    app.chat_hits.borrow_mut().clear();
    frame.render_widget(Block::new().style(Style::new().bg(theme::CANVAS_BG)), area);

    let ([left, center, right], status_bar) = layout(area);
    let columns = [left, center, right];
    // Usage bar per agent kind (feature 080); each view draws its own agents' bars.
    let usage = |kind: &str| app.usage_for(kind);
    // Settings and the agent detail view take the whole main area (all three columns).
    let main = Rect::new(left.x, left.y, right.right() - left.x, left.height);

    let hints: String = if let Some(settings) = &app.settings {
        settings::render(frame, main, settings);
        settings::KEY_HINTS.to_string()
    } else if let Some(agent) = app.open_detail_view() {
        detail::render(frame, main, agent, app.usage_for(&agent.agent).as_ref());
        DETAIL_KEY_HINTS.to_string()
    } else if let Some(enrage) = app.enrage.as_ref().filter(|_| app.enrage_active) {
        let selected = enrage.selected_instance_id();
        let orch_id = app.interact.orchestrator_id();
        enrage::render(frame, main, enrage, &app.interact, &usage);
        let [_, _, orch_area, _] = enrage::areas(main);
        let orch_focused = !enrage.viewer_focus && selected.is_some() && selected == orch_id
            || app.interact.bound_orchestrator()
                && app.interact.typing_target() == orch_id.as_deref();
        orchestrator::render_panel(
            frame,
            orch_area,
            &app.interact,
            orch_focused,
            enrage.dir(),
            &usage,
        );
        let thumbs = app.interact.thumb_draws.take();
        render_thumbs(frame, app, &thumbs);
        if let Some(prompt) = &app.interact.prompt {
            interact::render_prompt(frame, area, prompt);
        }
        if let Some(view) = app.menu_view(MenuField::Interact)
            && let Some(anchor) = app.enrage_menu_anchor(columns)
        {
            crate::skills::render(frame, anchor, &view);
        }
        if selected.is_some() || app.interact.captures_input() {
            interact::key_hints(&app.interact, selected.is_some())
        } else if enrage.viewer.prompting() {
            " Enter abrir   Esc cancelar".to_string()
        } else if enrage.viewer_focus {
            crate::enrage_viewer::KEY_HINTS.to_string()
        } else {
            enrage::key_hints()
        }
    } else {
        render_conversations(frame, left, app, app.focus == Focus::Conversations);
        render_chat(frame, center, app, app.focus == Focus::Chat);
        agents::render(
            frame,
            right,
            &app.agents,
            app.focus == Focus::Agents,
            &usage,
        );
        let base = match app.focus {
            Focus::Conversations => CONVERSATION_KEY_HINTS,
            Focus::Agents => AGENT_KEY_HINTS,
            Focus::Chat => KEY_HINTS,
        };
        if app.enrage.is_some() {
            format!("{base}   E {MODE_NAME}")
        } else {
            base.to_string()
        }
    };
    let hints = if app.confirm.is_some() {
        crate::confirm::KEY_HINTS.to_string()
    } else {
        queue_hints(app, hints)
    };
    render_status_bar(
        frame,
        status_bar,
        app.notice.as_deref(),
        &hints,
        app.agents.agents.len(),
        app.active_usage().as_ref(),
    );

    if let Some(dialog) = &app.dialog {
        crate::dialog::render(frame, area, dialog);
    }
    if let Some(confirm) = &app.confirm {
        crate::confirm::render(frame, area, confirm);
    }
    if let Some(picker) = app.active_picker() {
        crate::picker::render(frame, area, picker);
    }
    if let Some(prompt) = &app.save_prompt {
        crate::actions::render_save(frame, area, prompt);
    }
    if let Some(viewer) = &app.viewer {
        crate::viewer::render(frame, area, viewer);
    }
    if let Some(transition) = &app.transition {
        crate::transition::render_overlay(frame, area, transition);
    }
}

/// Splits the screen into the three panel columns and the bottom status bar.
pub fn layout(screen: Rect) -> ([Rect; 3], Rect) {
    let [main, status_bar] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(screen);

    // Column widths from DESIGN.md: conversations ~22%, chat ~53%, agents ~25%.
    let columns = Layout::horizontal([
        Constraint::Percentage(22),
        Constraint::Percentage(53),
        Constraint::Percentage(25),
    ])
    .areas(main);
    (columns, status_bar)
}

/// Adds the queue to the hints while a chat input is in use (feature 072):
/// "N en cola" and the keys, or the panel's own keys while it has the focus.
fn queue_hints(app: &App, hints: String) -> String {
    let in_chat = if app.enrage_active {
        app.interact.typing && app.interact.prompt.is_none()
    } else {
        app.focus == Focus::Chat
    };
    let count = app.queued_count();
    if !in_chat || count == 0 {
        return hints;
    }
    if app.queue_panel_focused() {
        return format!("{count} en cola  {}", crate::queue_panel::KEY_HINTS);
    }
    let manual = app.interact.chat_cfg.queue_send == crate::queue::QueueSend::Manual;
    let next = if manual {
        "   Alt+N enviar siguiente"
    } else {
        ""
    };
    format!("{hints}   {count} en cola   Alt+Q gestionar{next}   Esc recuperar ultimo")
}

/// Key-hint chips on the left (a notice, if any, comes first), app info on the right.
fn render_status_bar(
    frame: &mut Frame,
    area: Rect,
    notice: Option<&str>,
    hints: &str,
    agent_count: usize,
    usage: Option<&crate::usage::UsageSnapshot>,
) {
    frame.render_widget(Block::new().style(theme::status_bar_style()), area);

    let mut spans: Vec<Span<'static>> = Vec::new();
    if let Some(notice) = notice {
        spans.push(Span::styled(
            format!(" {} {notice} ", icons::g(Icon::Idle)),
            Style::new()
                .fg(theme::STATUS_IDLE)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled("|", Style::new().fg(theme::BORDER_UNFOCUSED)));
    }
    spans.extend(theme::hint_chips(hints));
    let left = Line::from(spans);

    let right = Line::styled(
        format!(
            "{} dragon-tui v{} {} {agent_count} agentes ",
            icons::g(Icon::Logo),
            env!("CARGO_PKG_VERSION"),
            icons::g(Icon::Dot),
        ),
        theme::dim(),
    );
    let right_width = right.width() as u16;
    let [_, right_area] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(right_width.min(area.width)),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(left.clone()), area);
    let left_w = left.width() as u16;
    let info_fits = left_w + right_width <= area.width;
    // Usage bar goes next to the app info; if it does not fit there, it replaces the info.
    let placed = usage.and_then(|u| {
        let candidates = [(info_fits, right_area.x), (true, area.right())];
        candidates.iter().find_map(|&(allowed, end)| {
            let free = Rect::new(
                area.x + left_w,
                area.y,
                end.saturating_sub(area.x + left_w + 1),
                area.height,
            );
            [crate::usage::BAR_WIDTH, 5, 0]
                .into_iter()
                .find(|&b| allowed && crate::usage::width(u, b) <= free.width)
                .map(|b| (u, free, b, end == right_area.x))
        })
    });
    let show_info = info_fits && placed.is_none_or(|(_, _, _, beside)| beside);
    if show_info {
        frame.render_widget(Paragraph::new(right), right_area);
    }
    if let Some((u, free, b, _)) = placed {
        crate::usage::render_bar_width(frame, free, u, b);
    }
}

/// True while the chat panel shows the first-run welcome card: no conversations,
/// nothing typed or shown, and no modal covering the main area.
pub fn show_welcome(app: &App) -> bool {
    app.conversations.is_empty()
        && app.active.is_none()
        && app.messages.is_empty()
        && app.dialog.is_none()
}

fn render_conversations(frame: &mut Frame, area: Rect, app: &App, focused: bool) {
    let mut lines: Vec<Line> = Vec::new();
    for (index, meta) in app.conversations.iter().enumerate() {
        let active = app.active.as_deref() == Some(meta.id.as_str());
        let selected = focused && index == app.conv_selected;
        let (bar, title_style, row_style) = if selected {
            (
                Span::styled(theme::selected_bar(), theme::selected_bar_style()),
                theme::selected_row_style(),
                Style::new().bg(theme::SURFACE_HIGH),
            )
        } else if active {
            (
                Span::raw(" "),
                Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
                Style::new(),
            )
        } else {
            (Span::raw(" "), Style::new().fg(theme::TEXT), Style::new())
        };
        let mut head = vec![
            bar,
            Span::styled(
                format!("{} ", icons::g(icons::agent_icon(&meta.agent))),
                Style::new().fg(theme::ACCENT),
            ),
            Span::styled(meta.title.clone(), title_style),
        ];
        if app.is_closed(&meta.id) {
            head.push(Span::styled(
                format!(" {}", icons::g(Icon::Power)),
                theme::dim(),
            ));
        } else if active {
            head.push(Span::styled(
                format!(" {}", icons::g(Icon::Running)),
                Style::new().fg(theme::STATUS_RUNNING),
            ));
        }
        let inner_width = usize::from(area.width.saturating_sub(4));
        let used = Line::from(head.clone()).width();
        if selected && inner_width > used + 1 {
            head.push(Span::raw(" ".repeat(inner_width - used - 1)));
            head.push(Span::styled(
                icons::g(Icon::Close),
                Style::new().fg(theme::STATUS_ERROR),
            ));
        }
        lines.push(Line::from(head).style(row_style));
        let subtitle = if meta.model.is_empty() {
            meta.agent.clone()
        } else {
            format!("{} {} {}", meta.agent, icons::g(Icon::Dot), meta.model)
        };
        lines.push(
            Line::from(Span::styled(format!("   {subtitle}"), theme::dim())).style(row_style),
        );
    }
    if lines.is_empty() {
        lines.push(Line::styled(EMPTY_CONVERSATIONS, theme::dim()));
    }
    let title = theme::panel_title_fit(
        Icon::Conversations,
        &[TITLE_CONVERSATIONS],
        Some(app.conversations.len()),
        focused,
        area.width,
    );
    frame.render_widget(
        Paragraph::new(lines).block(theme::panel_block(title, focused)),
        area,
    );
}

fn chat_title(app: &App, focused: bool) -> Line<'static> {
    let active = app
        .active
        .as_deref()
        .and_then(|id| app.conversations.iter().find(|c| c.id == id));
    match active {
        Some(meta) => theme::panel_title(
            icons::agent_icon(&meta.agent),
            &format!("{} - {}", meta.title, meta.agent),
            None,
            focused,
        ),
        None => theme::panel_title(Icon::Chat, TITLE_CHAT, None, focused),
    }
}

/// Messages area and input box (border included) of the chat column `area`.
/// Shared by `render_chat` and the mouse hit test (feature 050).
pub fn chat_split(app: &App, area: Rect) -> [Rect; 2] {
    let [messages, _, input] = chat_parts(app, area);
    [messages, input]
}

/// Queue panel of the chat column `area` (empty when hidden, feature 072).
pub fn chat_queue(app: &App, area: Rect) -> Rect {
    chat_parts(app, area)[1]
}

/// Messages, queue panel and input of the chat column `area`.
fn chat_parts(app: &App, area: Rect) -> [Rect; 3] {
    let inner = theme::panel_block(Line::default(), false).inner(area);
    // The input frame takes 2 columns, so its text is narrower.
    let cfg = &app.interact.chat_cfg;
    let input_rows = app.input.rows(input_box::text_width(inner.width)).len();
    let avail = input_box::queue_room(inner, cfg, input_rows);
    input_box::split(inner, cfg, input_rows, app.queue_rows(avail))
}

/// Text box of the chat input inside the chat column `area`.
pub fn chat_input_text(app: &App, area: Rect) -> Rect {
    let [_, input] = chat_split(app, area);
    input_box::text_area(&app.interact.chat_cfg, input)
}

/// Text of the narrator control on the chat title row (feature 084).
fn narrator_label(state: crate::config::Narrator) -> String {
    format!(" narrador {} ", state.label())
}

/// Spot of the narrator control on the top border of the chat `area`, left of
/// the corner. `None` when the label does not fit.
fn narrator_rect(area: Rect, label: &str) -> Option<Rect> {
    let width = u16::try_from(label.chars().count()).ok()?;
    if area.width < width + 4 {
        return None;
    }
    Some(Rect::new(area.right() - 2 - width, area.y, width, 1))
}

/// Narrator control of a Claude Code conversation, drawn on the chat title row
/// and kept as a click target (feature 084). Hidden for other agents.
fn render_narrator_control(frame: &mut Frame, area: Rect, app: &App) {
    let shown = app
        .active_agent()
        .is_some_and(crate::config::narrator_applies);
    let label = narrator_label(app.narrator);
    let rect = shown.then(|| narrator_rect(area, &label)).flatten();
    app.narrator_button.set(rect);
    if let Some(rect) = rect {
        let style = match app.narrator {
            crate::config::Narrator::On => Style::new().fg(theme::ACCENT),
            _ => theme::dim(),
        };
        frame.render_widget(Paragraph::new(Line::styled(label, style)), rect);
    }
}

fn render_chat(frame: &mut Frame, area: Rect, app: &App, focused: bool) {
    let block = theme::panel_block(chat_title(app, focused), focused);
    frame.render_widget(block, area);
    render_narrator_control(frame, area, app);

    let [messages_area, queue_area, input_area] = chat_parts(app, area);
    if queue_area.height > 0
        && let Some(id) = app.active.as_deref()
    {
        let ui = crate::queue_panel::QueueUi::default();
        crate::queue_panel::render(
            frame,
            queue_area,
            &app.queue_view(id),
            app.queue_uis.get(id).unwrap_or(&ui),
            app.interact.chat_cfg.queue_send,
        );
    }

    if show_welcome(app) {
        render_welcome(frame, messages_area, app);
    } else {
        render_messages(frame, messages_area, app);
    }
    render_input(frame, input_area, app, focused);
    if let Some(view) = app.menu_view(MenuField::Chat) {
        crate::skills::render(frame, input_area, &view);
    }
}

/// Lines of the welcome card's text. `tour` includes the F2 and Tab hints;
/// they are the first to go when the area is too short for the card.
fn welcome_text(app: &App, tour: bool) -> Vec<Line<'static>> {
    let key = |k: &str| {
        Span::styled(
            format!("{k:<7}"),
            Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
        )
    };
    let hint = |k: &str, label: &str| {
        Line::from(vec![
            Span::raw("            "),
            key(k),
            Span::styled(label.to_string(), theme::dim()),
        ])
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{} ", icons::g(Icon::Logo)),
                Style::new().fg(theme::ACCENT_SECONDARY),
            ),
            Span::styled(
                "DRAGON TUI",
                Style::new().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
            ),
        ])
        .alignment(Alignment::Center),
        Line::styled("orquestador de agentes de IA", theme::dim()).alignment(Alignment::Center),
        Line::default(),
        Line::from(vec![
            Span::styled(
                format!("{} ", icons::g(Icon::Prompt)),
                Style::new().fg(theme::ACCENT),
            ),
            Span::styled(
                WELCOME_HINT,
                Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD),
            ),
        ])
        .alignment(Alignment::Center),
        Line::default(),
    ];
    if tour {
        lines.push(hint("F2", "ajustes"));
        lines.push(hint("Tab", "cambiar foco"));
    }
    if app.enrage.is_some() {
        lines.push(hint("E", &format!("modo {MODE_NAME}")));
    }
    lines.push(hint("q", "salir"));
    lines
}

/// Centered first-run card: dragon title, the Ctrl+N call to action and key hints.
///
/// The biggest dragon that fits is shown above the text. When even the compact
/// dragon does not fit, the F2/Tab hints go first, then the title block; the
/// Ctrl+N call to action stays.
fn render_welcome(frame: &mut Frame, area: Rect, app: &App) {
    let mut lines = welcome_text(app, true);
    let area_height = usize::from(area.height);
    let art = match crate::art::pick(area.height, lines.len()) {
        ArtSize::Full => Some(crate::art::art_lines()),
        ArtSize::Small => Some(crate::art::small_art_lines()),
        ArtSize::None => None,
    };
    match art {
        Some(mut with_art) => {
            with_art.push(Line::default());
            with_art.extend(lines);
            lines = with_art;
        }
        None => {
            if lines.len() > area_height {
                lines = welcome_text(app, false);
            }
            if lines.len() > area_height {
                // Keep the prompt line (the Ctrl+N hint) and the rest below it.
                lines.drain(..3);
            }
        }
    }

    let card_height = (lines.len() as u16).min(area.height);
    let card = Rect::new(
        area.x,
        area.y + (area.height - card_height) / 2,
        area.width,
        card_height,
    );
    frame.render_widget(Paragraph::new(lines), card);
}

/// Label, icon and color that distinguish who wrote a message.
pub(crate) fn role_style(role: Role, agent: &str) -> (String, Color) {
    match role {
        Role::User => (format!("{} usuario", icons::g(Icon::Prompt)), theme::ACCENT),
        Role::Agent => (
            format!("{} {agent}", icons::g(icons::agent_icon(agent))),
            theme::STATUS_RUNNING,
        ),
        Role::System => (icons::g(Icon::Dot).to_string(), theme::TEXT_SECONDARY),
        // Peer rows draw their own compact header (blocks::Builder::peer_rows).
        Role::Peer => (String::new(), theme::TEXT_SECONDARY),
    }
}

fn render_messages(frame: &mut Frame, area: Rect, app: &App) {
    app.chat_view.set((area.width, area.height));
    let layout = app.chat_layout(area.width as usize);

    // Same scroll math as the Enrage chats (feature 067): offset from the
    // bottom, clamped so the oldest message can still be reached.
    let visible = area.height as usize;
    let from_bottom = (app.scroll as usize).min(layout.lines.len().saturating_sub(visible));
    let top = interact::chat_top(layout.lines.len(), visible, from_bottom);

    let mut hits = app.chat_hits.borrow_mut();
    for hit in &layout.hits {
        if hit.row >= top && hit.row < top + visible {
            hits.push(crate::app::ScreenHit {
                rect: Rect::new(
                    area.x + hit.x0,
                    area.y + (hit.row - top) as u16,
                    hit.x1
                        .saturating_sub(hit.x0)
                        .min(area.width.saturating_sub(hit.x0)),
                    1,
                ),
                target: hit.target.clone(),
            });
        }
    }
    drop(hits);

    let thumbs = interact::thumb_rects(&layout.thumbs, area, top);
    interact::render_chat(frame, area, layout.lines, from_bottom);
    render_thumbs(frame, app, &thumbs);
    interact::render_jump_button(frame, area, from_bottom);
    app.jump_button
        .set(interact::jump_button_rect(area, from_bottom));
}

/// Draws the Stitch thumbnails that fit entirely in the viewport. Loading is
/// requested here (once per reference) and runs off the UI thread.
fn render_thumbs(frame: &mut Frame, app: &App, thumbs: &[(Rect, crate::stitch::StitchRef)]) {
    let mut cache = app.thumbs.borrow_mut();
    for (rect, reference) in thumbs {
        cache.request(reference, app.thumb_source.clone());
        if let Some(thumb) = cache.get_mut(reference) {
            crate::stitch::render_thumbnail(frame, *rect, thumb, &app.image_support);
        }
    }
}

fn render_input(frame: &mut Frame, area: Rect, app: &App, focused: bool) {
    input_box::render(
        frame,
        area,
        &app.interact.chat_cfg,
        Some(&app.input),
        "Escribe una instrucción para el agente...",
        focused,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ChatMessage;
    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    const WIDTH: u16 = 100;
    const HEIGHT: u16 = 20;

    const LONG_TEXT: &str = "alfa bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango";

    fn render(app: &App) -> Buffer {
        render_wide(app, WIDTH)
    }

    fn render_wide(app: &App, width: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer.content().iter().map(|cell| cell.symbol()).collect()
    }

    /// Text of the center (Chat) panel, one string per screen row.
    fn chat_rows(buffer: &Buffer) -> Vec<String> {
        (0..HEIGHT)
            .map(|y| {
                (CENTER_START..RIGHT_START)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::from(code));
    }

    // Column starts from DESIGN.md: 22% and 75% (22 + 53) of the width.
    const CENTER_START: u16 = WIDTH * 22 / 100;
    const RIGHT_START: u16 = WIDTH * 75 / 100;

    // Top-left corner of each panel.
    const LEFT_CORNER: (u16, u16) = (0, 0);
    const CENTER_CORNER: (u16, u16) = (CENTER_START, 0);
    const RIGHT_CORNER: (u16, u16) = (RIGHT_START, 0);

    fn border_fg(buffer: &Buffer, (x, y): (u16, u16)) -> Color {
        buffer[(x, y)].fg
    }

    #[test]
    fn renders_three_panel_titles() {
        let text = buffer_text(&render(&App::new()));
        assert!(text.contains("Conversaciones"));
        assert!(text.contains("Chat"));
        assert!(text.contains("Agentes"));
    }

    #[test]
    fn renders_seeded_messages() {
        let text = buffer_text(&render(&App::seeded()));
        assert!(text.contains("revisa el adaptador de Codex"));
        assert!(text.contains("Listo: 2 tests nuevos en verde."));
    }

    struct NoImages;
    impl crate::stitch::ImageSource for NoImages {
        fn fetch(&self, _: &crate::stitch::StitchRef) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn stitch_ref_shows_link_and_placeholder_then_failure_fallback() {
        let id = "7b29f9118529466283748adc659fbfd4";
        let mut app = App::seeded();
        app.thumb_source = std::sync::Arc::new(NoImages);
        app.messages = vec![crate::app::ChatMessage::new(
            Role::Agent,
            format!("diseno https://stitch.withgoogle.com/screens/{id}"),
        )];
        let text = buffer_text(&render(&app));
        assert!(text.contains("Pantalla de Stitch"));
        assert!(text.contains("Cargando"));
        for _ in 0..200 {
            if app.thumbs.borrow_mut().poll() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = buffer_text(&render(&app));
        assert!(text.contains("Miniatura no disponible"));
    }

    #[test]
    fn message_without_stitch_ref_draws_no_thumbnail() {
        let app = App::seeded();
        let text = buffer_text(&render(&app));
        assert!(!text.contains("Cargando"));
        assert!(!text.contains("Stitch"));
    }

    #[test]
    fn focused_panel_has_accent_border_by_default() {
        let buffer = render(&App::new());
        assert_eq!(border_fg(&buffer, CENTER_CORNER), theme::ACCENT);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), theme::BORDER_UNFOCUSED);
        assert_eq!(border_fg(&buffer, RIGHT_CORNER), theme::BORDER_UNFOCUSED);
    }

    #[test]
    fn tab_moves_accent_border_to_next_panel() {
        let mut app = App::new();
        press(&mut app, KeyCode::Tab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, RIGHT_CORNER), theme::ACCENT);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), theme::BORDER_UNFOCUSED);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), theme::BORDER_UNFOCUSED);
    }

    #[test]
    fn backtab_moves_accent_border_to_previous_panel() {
        let mut app = App::new();
        press(&mut app, KeyCode::BackTab);
        let buffer = render(&app);
        assert_eq!(border_fg(&buffer, LEFT_CORNER), theme::ACCENT);
        assert_eq!(border_fg(&buffer, CENTER_CORNER), theme::BORDER_UNFOCUSED);
    }

    #[test]
    fn status_bar_renders_key_hints_on_last_row() {
        let buffer = render(&App::new());
        let last_row: String = (0..WIDTH)
            .map(|x| buffer[(x, HEIGHT - 1)].symbol())
            .collect();
        assert!(last_row.contains("Tab foco"), "row was {last_row:?}");
        assert!(last_row.contains("Enter enviar"), "row was {last_row:?}");
        assert!(last_row.contains("q salir"), "row was {last_row:?}");
    }

    #[test]
    fn typed_input_renders_in_input_box() {
        let mut app = App::new();
        app.input.set("uno\ndos");
        let text = buffer_text(&render(&app));
        assert!(text.contains("uno"));
        assert!(text.contains("dos"));
    }

    #[test]
    fn long_message_wraps_onto_multiple_rows() {
        let mut app = App::new();
        app.messages = vec![ChatMessage::new(Role::Agent, LONG_TEXT)];
        let rows = chat_rows(&render(&app));
        let first = rows.iter().position(|row| row.contains("alfa")).unwrap();
        let last = rows.iter().position(|row| row.contains("tango")).unwrap();
        assert!(
            last > first,
            "expected wrapping across rows, got {first} and {last}"
        );
    }

    #[test]
    fn enrage_replaces_columns_and_shows_mode_name() {
        let fx = crate::enrage::test_support::FakeHarness::new(
            "ui-render",
            crate::enrage::test_support::HISTORY,
        );
        let mut app = App::new();
        app.enrage = crate::enrage::EnrageState::load(fx.path());
        app.enrage_active = true;
        let text = buffer_text(&render(&app));
        assert!(text.contains(MODE_NAME));
        assert!(text.contains("Desplegar"));
        assert!(!text.contains("Conversaciones"), "main columns replaced");
    }

    #[test]
    fn status_bar_offers_enrage_only_with_harness() {
        let fx = crate::enrage::test_support::FakeHarness::new(
            "ui-hint",
            crate::enrage::test_support::HISTORY,
        );
        let last_row = |buffer: &Buffer| -> String {
            (0..WIDTH)
                .map(|x| buffer[(x, HEIGHT - 1)].symbol())
                .collect()
        };
        let plain = last_row(&render(&App::new()));
        assert!(!plain.contains(MODE_NAME), "row was {plain:?}");

        let mut app = App::new();
        app.enrage = crate::enrage::EnrageState::load(fx.path());
        let hinted = last_row(&render(&app));
        assert!(
            hinted.contains(&format!("E {MODE_NAME}")),
            "row was {hinted:?}"
        );
    }

    #[test]
    fn scroll_changes_visible_messages() {
        let mut app = App::new();
        app.messages = (0..30)
            .map(|i| ChatMessage::new(Role::User, format!("msg {i:02}")))
            .collect();

        let at_bottom = buffer_text(&render(&app));
        assert!(at_bottom.contains("msg 29"));

        press(&mut app, KeyCode::PageUp);
        let scrolled = buffer_text(&render(&app));
        assert!(!scrolled.contains("msg 29"));
        assert!(scrolled.contains("msg 26"));

        press(&mut app, KeyCode::PageDown);
        let back = buffer_text(&render(&app));
        assert!(back.contains("msg 29"));
    }

    fn conv(id: &str, title: &str, agent: &str) -> crate::session::store::SessionMeta {
        crate::session::store::SessionMeta {
            id: id.into(),
            title: title.into(),
            agent: agent.into(),
            model: "haiku".into(),
            cwd: ".".into(),
            created_at: 0,
        }
    }

    fn app_with_conversations() -> App {
        let mut app = App::new();
        app.conversations = vec![
            conv("1", "Principal", "claude-code"),
            conv("2", "Pruebas", "codex"),
        ];
        app
    }

    #[test]
    fn welcome_shows_ctrl_n_hint_when_no_conversations() {
        let text = buffer_text(&render(&App::new()));
        assert!(text.contains(WELCOME_HINT), "welcome card missing");
        assert!(text.contains("F2"));
        assert!(text.contains("cambiar foco"));
        assert!(text.contains(EMPTY_CONVERSATIONS));
        assert!(show_welcome(&App::new()));
    }

    fn render_height(app: &App, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().buffer().clone()
    }

    #[test]
    fn welcome_shows_full_art_when_tall_and_short_card_otherwise() {
        crate::icons::with_ascii(false, || {
            let tall = buffer_text(&render_height(&App::new(), 40));
            assert!(tall.contains('█'), "full art on tall screens");
            assert!(tall.contains("DRAGON TUI"));
            let short = buffer_text(&render_height(&App::new(), 20));
            assert!(!short.contains('█'), "short card has no full art");
            assert!(short.contains("DRAGON TUI"));
            assert!(!short.contains('♨') && !tall.contains('♨'));
        });
    }

    fn has_block_art(text: &str) -> bool {
        text.contains('▀') || text.contains('▄') || text.contains('█')
    }

    #[test]
    fn welcome_shows_small_art_on_normal_terminals() {
        crate::icons::with_ascii(false, || {
            let text = buffer_text(&render_height(&App::new(), 30));
            assert!(has_block_art(&text), "compact art on a 30-row terminal");
            assert!(text.contains(WELCOME_HINT));
            assert!(text.contains("DRAGON TUI"));
            assert!(text.contains("F2"), "hints stay when the compact art fits");
        });
    }

    #[test]
    fn welcome_keeps_ctrl_n_hint_on_very_short_areas() {
        crate::icons::with_ascii(false, || {
            let text = buffer_text(&render_height(&App::new(), 12));
            assert!(!text.contains('█'), "no art when the card is short");
            assert!(text.contains(WELCOME_HINT), "Ctrl+N hint always shows");
            assert!(!text.contains("cambiar foco"), "F2/Tab hints go first");
        });
    }

    #[test]
    fn welcome_drops_title_only_as_last_resort() {
        crate::icons::with_ascii(false, || {
            // The chat area is the terminal height minus 6 rows, so 9 rows
            // leaves 3, which fits only the prompt, a blank line and q.
            let text = buffer_text(&render_height(&App::new(), 9));
            assert!(text.contains(WELCOME_HINT), "Ctrl+N hint always shows");
            assert!(!text.contains("DRAGON TUI"), "title goes last");
        });
    }

    #[test]
    fn welcome_offers_enrage_only_with_harness() {
        let fx = crate::enrage::test_support::FakeHarness::new(
            "ui-welcome",
            crate::enrage::test_support::HISTORY,
        );
        let plain = buffer_text(&render(&App::new()));
        assert!(!plain.contains("modo Enrage"));
        let mut app = App::new();
        app.enrage = crate::enrage::EnrageState::load(fx.path());
        assert!(buffer_text(&render(&app)).contains("modo Enrage"));
    }

    #[test]
    fn welcome_hidden_with_conversations_or_active_chat() {
        let app = app_with_conversations();
        assert!(!show_welcome(&app));
        let text = buffer_text(&render(&app));
        assert!(!text.contains(WELCOME_HINT));
        assert!(!text.contains(EMPTY_CONVERSATIONS));

        let mut active = App::new();
        active.active = Some("x".into());
        assert!(!show_welcome(&active));
        assert!(!show_welcome(&App::seeded()), "seeded chat has messages");
    }

    #[test]
    fn welcome_hidden_while_dialog_or_settings_or_enrage_open() {
        let mut app = App::new();
        app.dialog = Some(crate::dialog::NewConversationDialog::new());
        assert!(!show_welcome(&app));
        assert!(!buffer_text(&render(&app)).contains(WELCOME_HINT));

        let mut app = App::new();
        app.settings = Some(crate::settings::SettingsScreen::open(
            std::env::temp_dir().join("dragon-ui-settings-none"),
        ));
        assert!(!buffer_text(&render(&app)).contains(WELCOME_HINT));

        let fx = crate::enrage::test_support::FakeHarness::new(
            "ui-welcome-enrage",
            crate::enrage::test_support::HISTORY,
        );
        let mut app = App::new();
        app.enrage = crate::enrage::EnrageState::load(fx.path());
        app.enrage_active = true;
        assert!(!buffer_text(&render(&app)).contains(WELCOME_HINT));
    }

    #[test]
    fn panel_titles_show_icons_and_counts() {
        let text = buffer_text(&render_wide(&app_with_conversations(), 160));
        assert!(text.contains("⌂ Conversaciones (2)"), "titles missing");
        assert!(text.contains("⚑ Agentes corriendo (0)"));
        let seeded = buffer_text(&render_wide(&App::seeded(), 160));
        assert!(seeded.contains("Agentes corriendo (3)"));
        // Narrow terminals shorten the title instead of cutting it.
        let narrow = buffer_text(&render(&App::seeded()));
        assert!(narrow.contains("⚑ Agentes corriendo "));
        assert!(!narrow.contains("(3)"));
    }

    #[test]
    fn conversation_rows_show_agent_icon_and_dim_subtitle() {
        let mut app = app_with_conversations();
        app.active = Some("1".into());
        app.focus = Focus::Conversations;
        let buffer = render(&app);
        let text = buffer_text(&buffer);
        assert!(text.contains("✦ Principal"), "claude icon + title");
        assert!(text.contains("⌬ Pruebas"), "codex icon + title");
        assert!(text.contains("claude-code"));
        assert!(text.contains("codex"));
        // Selected row (index 0, focused) carries the accent bar in column 2.
        assert_eq!(buffer[(2, 1)].symbol(), theme::SELECTED_BAR);
        // Subtitle is dim.
        assert_eq!(buffer[(5, 2)].fg, theme::TEXT_SECONDARY);
    }

    #[test]
    fn status_bar_shows_key_chips_and_app_info() {
        let buffer = render(&App::new());
        let last_row: String = (0..WIDTH)
            .map(|x| buffer[(x, HEIGHT - 1)].symbol())
            .collect();
        assert!(last_row.contains("Ctrl+N nueva"), "row was {last_row:?}");
        assert!(last_row.contains("F2 ajustes"), "row was {last_row:?}");
        assert!(last_row.contains("dragon-tui v"), "row was {last_row:?}");
        // The key itself is accent colored.
        let x = last_row.find("Ctrl+N").unwrap() as u16;
        assert_eq!(buffer[(x, HEIGHT - 1)].fg, theme::ACCENT);
    }

    #[test]
    fn messages_have_distinct_role_headers() {
        let text = buffer_text(&render(&App::seeded()));
        assert!(text.contains("› usuario"));
        assert!(text.contains("agente"));
    }

    #[test]
    fn ascii_mode_renders_no_icon_glyphs() {
        let mut app = App::seeded();
        app.conversations = vec![conv("1", "Principal", "claude-code")];
        app.focus = Focus::Conversations;
        let text = crate::icons::with_ascii(true, || buffer_text(&render(&app)));
        for icon in Icon::ALL {
            let glyph = icon.unicode();
            assert!(!text.contains(glyph), "{icon:?} leaked in ASCII mode");
        }
        assert!(text.contains("* RUNNING"));
        let welcome = crate::icons::with_ascii(true, || buffer_text(&render(&App::new())));
        for icon in Icon::ALL {
            assert!(!welcome.contains(icon.unicode()), "{icon:?} leaked");
        }
    }
    fn usage_app(agent: &str) -> App {
        use crate::usage::{UsageMonitor, UsageSnapshot, UsageWindow};
        let snap = UsageSnapshot {
            windows: vec![
                UsageWindow {
                    label: "5h".into(),
                    percent: 40.0,
                    resets_in: Some(std::time::Duration::from_secs(7800)),
                    cap_percent: None,
                },
                UsageWindow {
                    label: "7d".into(),
                    percent: 85.0,
                    resets_in: Some(std::time::Duration::from_secs(13 * 3600)),
                    cap_percent: None,
                },
            ],
            ..Default::default()
        };
        let mut app = App::new();
        app.usage_claude = UsageMonitor::fixed(Some(snap.clone()));
        app.usage_codex = UsageMonitor::fixed(Some(snap));
        app.conversations = vec![conv("1", "Principal", agent)];
        app.active = Some("1".into());
        app
    }

    fn last_row(app: &App) -> String {
        let buffer = render(app);
        (0..WIDTH)
            .map(|x| buffer[(x, HEIGHT - 1)].symbol())
            .collect()
    }

    #[test]
    fn narrator_control_sits_on_the_top_border_and_hides_when_narrow() {
        use crate::config::Narrator;
        let label = narrator_label(Narrator::Off);
        assert_eq!(label, " narrador apagado ");
        let area = Rect::new(0, 3, 60, 20);
        let rect = narrator_rect(area, &label).expect("fits");
        assert_eq!(rect.y, area.y, "title row");
        assert_eq!(rect.right(), area.right() - 2, "left of the corner");
        assert_eq!(narrator_rect(Rect::new(0, 0, 10, 5), &label), None);
    }

    #[test]
    fn usage_bar_only_for_subscription_agents() {
        for agent in ["claude-code", "codex"] {
            let row = last_row(&usage_app(agent));
            assert!(
                row.contains("40%") && row.contains("85%"),
                "{agent}: {row:?}"
            );
        }
        for agent in ["strata", "opencode", "pi"] {
            let row = last_row(&usage_app(agent));
            assert!(!row.contains("85%"), "{agent}: {row:?}");
        }
    }

    #[test]
    fn usage_bar_shows_old_data_marked_and_gemini_without_data_has_no_bar() {
        let mut app = usage_app("claude-code");
        let mut old = app.usage_claude.snapshot().unwrap();
        old.stale = true;
        app.usage_claude = crate::usage::UsageMonitor::fixed(Some(old.clone()));
        let row = last_row(&app);
        assert!(row.contains("85%") && row.contains("(viejo)"), "{row:?}");
        // Gemini is a subscription agent; it has a bar only if its monitor has data.
        let mut app = usage_app("gemini");
        assert!(!last_row(&app).contains('%'));
        app.usage_gemini = crate::usage::UsageMonitor::fixed(Some(old));
        let row = last_row(&app);
        assert!(row.contains("85%") && row.contains("(viejo)"), "{row:?}");
    }

    #[test]
    fn usage_bar_hidden_without_data_or_active_conversation() {
        let mut app = usage_app("claude-code");
        app.usage_claude = crate::usage::UsageMonitor::fixed(None);
        assert!(!last_row(&app).contains('%'));
        let mut app = usage_app("claude-code");
        app.active = None;
        assert!(!last_row(&app).contains("85%"));
    }

    #[test]
    fn chat_input_follows_style_and_maximum_from_the_config() {
        let mut app = App::seeded();
        let (columns, _) = layout(Rect::new(0, 0, WIDTH, HEIGHT));
        let height = |app: &App| chat_split(app, columns[1])[1].height;
        assert_eq!(height(&app), 3);
        app.input.set("a\nb\nc\nd\ne\nf\ng\nh");
        assert_eq!(height(&app), 7, "default 5 rows plus border");
        app.interact.chat_cfg.input_max_lines = 8;
        assert_eq!(height(&app), 10);
        app.interact.chat_cfg.input_style = crate::config::InputStyle::Line;
        assert_eq!(height(&app), 1);
        let text = buffer_text(&render(&app));
        assert!(!text.contains("Mensaje"), "line style has no titled box");
    }
}
