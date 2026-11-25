//! terminal_polyfill: runs a command (a shell by default) on a pseudo-terminal
//! of its own and passes everything through to the real one, except the
//! escape sequences that terminal lacks, which it carries out itself: OSC 52
//! clipboard writes and OSC 777 notifications.
//!
//! Usage: `terminal_polyfill [program [args...]]`. With no program it runs
//! `$SHELL`. The program sees `TERM_POLYFILL=1`, so a shell's startup can
//! tell it is already wrapped.

mod actions;
mod osc;

use std::io::{IsTerminal as _, Read as _, Write as _};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(e) => {
            eprint!("{}: error: {e:#}\r\n", env!("CARGO_PKG_NAME"));
            1
        }
    };
    std::process::exit(code);
}

fn run() -> anyhow::Result<i32> {
    let mut args = std::env::args_os().skip(1);
    let program = args.next().or_else(|| std::env::var_os("SHELL")).unwrap_or_else(|| "/bin/sh".into());
    let mut command = CommandBuilder::new(&program);
    command.args(args);
    command.cwd(std::env::current_dir().context("finding the working directory")?);
    command.env("TERM_POLYFILL", "1");

    let pair = native_pty_system().openpty(terminal_size()).context("opening a pseudo-terminal")?;
    let mut child =
        pair.slave.spawn_command(command).with_context(|| format!("starting {}", program.to_string_lossy()))?;
    // Only the child holds the other end from here on, so the reader sees
    // the end of output once the child and everything it started are gone.
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().context("reading the pseudo-terminal")?;
    let mut writer = pair.master.take_writer().context("writing to the pseudo-terminal")?;
    let master = Arc::new(Mutex::new(pair.master));

    let _raw = RawMode::enable()?;
    follow_resizes(Arc::clone(&master))?;

    // Keystrokes in, unchanged.
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buffer = [0u8; 8192];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if writer.write_all(&buffer[..n]).and_then(|()| writer.flush()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    // Output out, less what the polyfill carries out.
    let actions = actions::spawn_worker();
    let mut scanner = osc::Scanner::new(actions::claims);
    let mut stdout = std::io::stdout().lock();
    let mut buffer = [0u8; 8192];
    loop {
        let n = match reader.read(&mut buffer) {
            // Linux reports the other end's closing as EIO rather than EOF.
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut failed = None;
        scanner.feed(&buffer[..n], |event| match event {
            osc::Event::Output(bytes) => {
                if failed.is_none()
                    && let Err(e) = stdout.write_all(bytes)
                {
                    failed = Some(e);
                }
            }
            osc::Event::Osc(payload) => {
                if let Some(action) = actions::parse(&payload) {
                    // The worker outlives this loop, so sending can't fail.
                    let _ = actions.send(action);
                }
            }
        });
        if let Some(e) = failed.or_else(|| stdout.flush().err()) {
            return Err(e).context("writing to the terminal");
        }
    }

    let status = child.wait().context("waiting for the program")?;
    Ok(i32::try_from(status.exit_code()).unwrap_or(1))
}

fn terminal_size() -> PtySize {
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
}

/// Passes the real terminal's size on to the pseudo-terminal whenever it
/// changes.
#[cfg(unix)]
fn follow_resizes(master: Arc<Mutex<Box<dyn MasterPty + Send>>>) -> anyhow::Result<()> {
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGWINCH])
        .context("listening for window size changes")?;
    std::thread::spawn(move || {
        for _ in signals.forever() {
            if let Ok(master) = master.lock()
                && let Err(e) = master.resize(terminal_size())
            {
                actions::warn(&format!("resizing the pseudo-terminal failed: {e}"));
            }
        }
    });
    Ok(())
}

/// The real terminal in raw mode for as long as this lives, so keystrokes and
/// output pass through unprocessed and the program's own pseudo-terminal does
/// the line editing and signal keys. Nothing to do when stdin isn't a
/// terminal.
struct RawMode(bool);

impl RawMode {
    fn enable() -> anyhow::Result<Self> {
        if !std::io::stdin().is_terminal() {
            return Ok(Self(false));
        }
        crossterm::terminal::enable_raw_mode().context("putting the terminal in raw mode")?;
        Ok(Self(true))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if self.0 {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}
