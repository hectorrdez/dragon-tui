mod actions;
mod agent;
mod app;
mod art;
mod autoclear;
mod blocks;
mod chat_filter;
mod chat_polish;
mod commands;
mod completion;
mod config;
mod confirm;
mod context_meter;
mod dialog;
mod enrage;
mod enrage_viewer;
mod files;
mod harness;
mod icons;
mod input_box;
mod interact;
mod live;
mod markdown;
mod md_table;
mod models;
mod orchestrator;
mod panels;
mod patrol;
mod picker;
mod pipeline;
mod queue;
mod queue_panel;
mod roles;
mod session;
mod settings;
mod skills;
mod stitch;
mod text_input;
mod theme;
mod transition;
mod ui;
mod usage;
mod viewer;
mod wrap;

use std::io::{self, Stdout};
use std::time::Duration;

use app::App;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyEventKind,
};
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

/// Gives the terminal back before a panic message prints, so it lands on a
/// usable screen with paste and mouse modes off (feature 070).
fn restore_terminal_on_panic() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        default_hook(info);
    }));
}

fn main() -> io::Result<()> {
    restore_terminal_on_panic();
    let support = detect_image_support();
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run(&mut terminal, support);

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        DisableBracketedPaste,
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
                Event::Paste(text) => app.on_paste(&text),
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
