mod app;
mod ui;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use dbstride::config;
use ratatui::{Terminal, backend::CrosstermBackend};
use std::{
    cell::Cell,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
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

struct ScreenOutput<'a> {
    stdout: io::Stdout,
    suspended: &'a Cell<bool>,
}

impl Write for ScreenOutput<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.suspended.get() {
            Ok(buf.len())
        } else {
            self.stdout.write(buf)
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.suspended.get() {
            Ok(())
        } else {
            self.stdout.flush()
        }
    }
}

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
    let interrupted = interrupt_flag()?;
    let default_panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        Screen::restore();
        default_panic(info);
    }));
    let screen = Screen::enter().context("open terminal")?;
    let suspended = Cell::new(false);
    let mut terminal = Terminal::new(CrosstermBackend::new(ScreenOutput {
        stdout: io::stdout(),
        suspended: &suspended,
    }))?;
    let input = terminal_input()?;
    let mut app = app::App::new(profiles, path, cli.connection)?;
    let result = run_terminal(&mut app, &mut terminal, input, &interrupted).or_else(|error| {
        if terminal_hung_up().unwrap_or(false) {
            Ok(())
        } else {
            Err(error)
        }
    });
    // Screen restores the cursor itself. Ratatui logs failed cursor writes to stderr during drop.
    suspended.set(true);
    drop(terminal);
    drop(screen);
    app.shutdown();
    result
}

fn run_terminal(
    app: &mut app::App,
    terminal: &mut Terminal<CrosstermBackend<ScreenOutput<'_>>>,
    input: mpsc::Receiver<io::Result<Event>>,
    interrupted: &AtomicBool,
) -> Result<()> {
    let mut redraw = true;
    while !app.exit && !interrupted.load(Ordering::Relaxed) && !terminal_hung_up()? {
        if app.poll() || redraw {
            terminal.draw(|frame| ui::draw(frame, app))?;
            redraw = false;
        }
        match input.recv_timeout(Duration::from_millis(40)) {
            Ok(event) => {
                app.on_event(event?);
                redraw = true;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn terminal_input() -> io::Result<mpsc::Receiver<io::Result<Event>>> {
    let (tx, rx) = mpsc::sync_channel(64);
    // A terminal reader stalled on EOF must never keep the UI or shutdown waiting.
    std::thread::Builder::new()
        .name("dbstride-terminal-input".into())
        .spawn(move || {
            loop {
                let event = event::read();
                let failed = event.is_err();
                if tx.send(event).is_err() || failed {
                    break;
                }
            }
        })?;
    Ok(rx)
}

#[cfg(unix)]
fn terminal_hung_up() -> io::Result<bool> {
    let mut fds = [libc::STDIN_FILENO, libc::STDOUT_FILENO].map(|fd| libc::pollfd {
        fd,
        events: 0,
        revents: 0,
    });
    // poll reports hangup and descriptor errors even when no readiness events are requested.
    // SAFETY: fds is a valid array for the call and the zero timeout makes the check nonblocking.
    if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 0) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(fds
        .iter()
        .any(|fd| fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0))
}

#[cfg(not(unix))]
fn terminal_hung_up() -> io::Result<bool> {
    Ok(false)
}

fn interrupt_flag() -> Result<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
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
