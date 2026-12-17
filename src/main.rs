#[allow(dead_code)]
mod actions;
#[allow(dead_code)]
mod agent;
mod app;
mod art;
mod blocks;
mod chat_filter;
mod config;
mod confirm;
mod dialog;
mod enrage;
mod enrage_viewer;
#[allow(dead_code)]
mod harness;
mod icons;
mod interact;
mod live;
mod models;
mod orchestrator;
#[allow(dead_code)]
mod panels;
mod picker;
#[allow(dead_code)]
mod pipeline;
#[allow(dead_code)]
mod roles;
#[allow(dead_code)]
mod session;
mod settings;
mod skills;
mod stitch;
mod text_input;
#[allow(dead_code)]
mod theme;
#[allow(dead_code)]
mod transition;
mod ui;
mod usage;
mod viewer;
mod wrap;

use std::io::{self, Stdout};
use std::time::Duration;

use app::App;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;

/// Terminal image support, decided once before raw mode and the alternate
/// screen. Querying the terminal can stall on hosts that never answer, so it
/// is opt-in: set `DRAGON_IMAGES=1`. Otherwise thumbnails use the text box.
fn detect_image_support() -> stitch::ImageSupport {
    if std::env::var("DRAGON_IMAGES").is_ok_and(|v| v == "1")
        && let Ok(picker) = ratatui_image::picker::Picker::from_query_stdio()
    {
        return stitch::ImageSupport::Native(picker);
    }
    stitch::ImageSupport::None
}

fn main() -> io::Result<()> {
    let support = detect_image_support();
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run(&mut terminal, support);

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;
    result
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    support: stitch::ImageSupport,
) -> io::Result<()> {
    let mut app = App::new();
    app.image_support = support;
    app.load_conversations();
    if let Ok(cwd) = std::env::current_dir() {
        app.attach_harness(&cwd);
    }
    loop {
        app.tick();
        app.poll_harness();
        terminal.draw(|frame| ui::draw(frame, &app))?;

        // While a transition runs, wake every tick to advance it.
        let timeout = if app.transition.is_some() {
            transition::TICK
        } else {
            Duration::from_millis(50)
        };
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => app.on_key(key),
                Event::Mouse(mouse) => {
                    let size = terminal.size()?;
                    app.on_mouse(mouse, Rect::new(0, 0, size.width, size.height));
                }
                _ => {}
            }
        } else {
            app.tick_lifecycle();
        }
        app.tick_transition();

        if app.should_quit {
            break;
        }
    }
    Ok(())
}
