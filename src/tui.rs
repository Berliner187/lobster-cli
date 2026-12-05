//! Терминал: raw mode, альтернативный экран, главный цикл.

use crate::app::App;
use crate::config::Config;
use crate::systemd::Systemd;
use crossterm::{
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn restore_terminal() {
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), DisableBracketedPaste, LeaveAlternateScreen, crossterm::cursor::Show);
}

pub fn run(cfg: Config, path: PathBuf, sd: Arc<Systemd>) -> io::Result<()> {
    let splash = cfg.splash;
    let mut app = App::new(cfg, path, sd, splash);

    // при панике вернуть терминал в нормальное состояние
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        default_hook(info);
    }));

    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste, crossterm::cursor::Hide)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let res = event_loop(&mut terminal, &mut app);
    restore_terminal();
    res
}

fn event_loop(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> io::Result<()> {
    let mut last = Instant::now();
    loop {
        terminal.draw(|f| app.draw(f))?;
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(k) => app.on_key(k),
                Event::Paste(s) => app.on_paste(s),
                _ => {}
            }
        }
        let now = Instant::now();
        app.tick(now - last);
        last = now;
        if app.quit {
            return Ok(());
        }
    }
}
