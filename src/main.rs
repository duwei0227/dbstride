mod app;
mod ui;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use dbstride::config;
use ratatui::{Terminal, backend::CrosstermBackend};
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
    time::Duration,
};

#[derive(Parser)]
#[command(version, about = "Terminal database client for MySQL and Redis")]
struct Cli {
    /// TOML profile file used for reading and saving
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Select and connect to a saved profile on startup
    #[arg(short = 'n', long)]
    connection: Option<String>,
}

struct Screen;

impl Screen {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let screen = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(screen)
    }

    fn restore() {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        Self::restore();
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let path = match cli.config {
        Some(path) => path,
        None => config::default_path()?,
    };
    let profiles = config::load(&path)?;
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "DBStride needs an interactive terminal"
    );
    let mut app = app::App::new(profiles, path, cli.connection)?;
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        Screen::restore();
        default_panic(info);
    }));
    let _screen = Screen::enter().context("open terminal")?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let interrupted = interrupt_flag()?;
    let mut redraw = true;
    while !app.exit && !interrupted.load(std::sync::atomic::Ordering::Relaxed) {
        if app.poll() || redraw {
            terminal.draw(|frame| ui::draw(frame, &mut app))?;
            redraw = false;
        }
        if event::poll(Duration::from_millis(40))? {
            app.on_event(event::read()?);
            redraw = true;
        }
    }
    Ok(())
}

fn interrupt_flag() -> Result<std::sync::Arc<std::sync::atomic::AtomicBool>> {
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(unix)]
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, flag.clone())?;
    }
    Ok(flag)
}
