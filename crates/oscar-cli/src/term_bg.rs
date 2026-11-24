//! `theme = auto`: the light theme on a light terminal, the Oscar theme on
//! a dark one. The terminal's background is read from `COLORFGBG` when the
//! terminal sets it, else asked with an OSC 11 query on the terminal
//! (answered at once by the terminals that support it; the others say
//! nothing and the dark theme stays). Asked once per process, only when
//! both standard input and output are a terminal.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// How long the terminal has to answer (one that answers is read as soon as
/// it does; over a slow link the answer takes a round trip).
const WAIT: Duration = Duration::from_millis(400);

/// The theme `auto` stands for here.
pub fn auto_theme() -> oscar_tui::ThemeName {
    match light_background() {
        Some(true) => oscar_tui::ThemeName::Light,
        _ => oscar_tui::ThemeName::Oscar,
    }
}

/// Whether the terminal's background is light, when it can be told.
pub fn light_background() -> Option<bool> {
    static FOUND: OnceLock<Option<bool>> = OnceLock::new();
    *FOUND.get_or_init(|| {
        if let Ok(value) = std::env::var("COLORFGBG")
            && let Some(light) = oscar_tui::colorfgbg_is_light(&value)
        {
            return Some(light);
        }
        query().and_then(|answer| oscar_tui::background_is_light(&answer))
    })
}

/// Ask the terminal for its background colour (OSC 11) and read the answer
/// for a moment, in raw mode, without blocking.
fn query() -> Option<String> {
    use std::io::{IsTerminal, Read, Write};
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return None;
    }
    if std::env::var("TERM").is_ok_and(|t| t == "dumb") {
        return None;
    }
    let mut tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    rustix::io::ioctl_fionbio(&tty, true).ok()?;
    use oscar_tui::ratatui::crossterm::terminal;
    let was_raw = terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw {
        terminal::enable_raw_mode().ok()?;
    }
    let mut answer = Vec::new();
    if tty
        .write_all(b"\x1b]11;?\x07")
        .and_then(|_| tty.flush())
        .is_ok()
    {
        let deadline = Instant::now() + WAIT;
        let mut buf = [0u8; 256];
        while Instant::now() < deadline {
            match tty.read(&mut buf) {
                Ok(0) => std::thread::sleep(Duration::from_millis(5)),
                Ok(n) => {
                    answer.extend_from_slice(&buf[..n]);
                    // BEL or ST ends the answer.
                    if answer.contains(&0x07) || answer.windows(2).any(|w| w == b"\x1b\\") {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(_) => break,
            }
        }
    }
    if !was_raw {
        let _ = terminal::disable_raw_mode();
    }
    (!answer.is_empty()).then(|| String::from_utf8_lossy(&answer).into_owned())
}
