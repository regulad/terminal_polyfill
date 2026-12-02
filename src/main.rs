//! terminal_polyfill: runs a command (a shell by default) on a pseudo-terminal
//! of its own and passes everything through to the real one, except the
//! escape sequences that terminal lacks, which it carries out itself: OSC 52
//! clipboard writes and OSC 777 notifications. Its configuration file can turn
//! either off (src/config.rs).
//!
//! Usage: `terminal_polyfill [program [args...]]`. With no program it runs
//! `$SHELL`, or `%COMSPEC%` on Windows. The program sees `TERM_POLYFILL=1`, so
//! a shell's startup can tell it is already wrapped.

mod actions;
mod config;
mod osc;

use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

/// The pseudo-terminal's master end, shared with the thread that follows
/// window size changes. On Windows it is taken and dropped once the program
/// exits (see `run`).
type SharedMaster = Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>;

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
    let config = config::load();
    let mut args = std::env::args_os().skip(1);
    let program = args.next().unwrap_or_else(default_program);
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
    let master: SharedMaster = Arc::new(Mutex::new(Some(pair.master)));

    let _raw = RawMode::enable()?;
    follow_resizes(Arc::clone(&master))?;

    // The program's exit status. On Windows, ConPTY keeps its output open
    // after the program exits, until the pseudo-console is closed, which
    // portable-pty does when the master end is dropped: so the master goes
    // as soon as the program does, and the output loop below sees its end.
    let waiter = {
        let master = Arc::clone(&master);
        std::thread::spawn(move || {
            let status = child.wait();
            if cfg!(windows)
                && let Ok(mut master) = master.lock()
            {
                master.take();
            }
            status
        })
    };

    // Keystrokes in, unchanged.
    let console_stdin = cfg!(windows) && std::io::stdin().is_terminal();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buffer = [0u8; 8192];
        loop {
            let bytes = match stdin.read(&mut buffer) {
                // Rust's console stdin on Windows drops a Ctrl+Z that ends a
                // read, DOS's end-of-file key, so a lone Ctrl+Z reads as
                // nothing. A console has no real end, so this is that key:
                // pass it on. (One at the end of a longer read is lost.)
                Ok(0) if console_stdin => &[0x1a][..],
                Ok(0) | Err(_) => break,
                Ok(n) => &buffer[..n],
            };
            if writer.write_all(bytes).and_then(|()| writer.flush()).is_err() {
                break;
            }
        }
    });

    // Output out, less what the polyfill carries out.
    let actions = actions::spawn_worker();
    let mut scanner = osc::Scanner::new(move |payload: &[u8]| actions::claims(payload, &config));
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

    let status = waiter
        .join()
        .map_err(|_| anyhow::anyhow!("the thread waiting for the program panicked"))?
        .context("waiting for the program")?;
    Ok(i32::try_from(status.exit_code()).unwrap_or(1))
}

/// The program to run when none is named: the user's shell.
fn default_program() -> OsString {
    if cfg!(windows) {
        std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into())
    } else {
        std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into())
    }
}

fn terminal_size() -> PtySize {
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
}

/// Resizes the pseudo-terminal to the real terminal's size, unless the master
/// end is already gone. Returns whether it still was there.
fn resize(master: &SharedMaster) -> bool {
    let Ok(master) = master.lock() else { return false };
    let Some(master) = master.as_ref() else { return false };
    if let Err(e) = master.resize(terminal_size()) {
        actions::warn(&format!("resizing the pseudo-terminal failed: {e}"));
    }
    true
}

/// Passes the real terminal's size on to the pseudo-terminal whenever it
/// changes, as SIGWINCH reports.
#[cfg(unix)]
fn follow_resizes(master: SharedMaster) -> anyhow::Result<()> {
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGWINCH])
        .context("listening for window size changes")?;
    std::thread::spawn(move || {
        for _ in signals.forever() {
            if !resize(&master) {
                break;
            }
        }
    });
    Ok(())
}

/// Passes the real terminal's size on to the pseudo-terminal whenever it
/// changes. Windows has no SIGWINCH, and a console reports a resize only as
/// an input record, which the pass-through of keystrokes never sees, so the
/// size is polled.
#[cfg(windows)]
fn follow_resizes(master: SharedMaster) -> anyhow::Result<()> {
    const POLL: std::time::Duration = std::time::Duration::from_millis(200);
    std::thread::spawn(move || {
        let mut last = crossterm::terminal::size().ok();
        loop {
            std::thread::sleep(POLL);
            let now = crossterm::terminal::size().ok();
            if now != last {
                last = now;
                if !resize(&master) {
                    break;
                }
            }
        }
    });
    Ok(())
}

/// The real terminal in raw mode for as long as this lives, so keystrokes and
/// output pass through unprocessed and the program's own pseudo-terminal does
/// the line editing and signal keys. Nothing to do when stdin isn't a
/// terminal.
struct RawMode {
    raw: bool,
    /// On Windows, the console's input and output modes from before, put back
    /// once raw mode is off (fields drop after `drop`).
    #[cfg(windows)]
    _saved: (Option<console::SavedMode>, Option<console::SavedMode>),
}

impl RawMode {
    fn enable() -> anyhow::Result<Self> {
        if !std::io::stdin().is_terminal() {
            return Ok(Self {
                raw: false,
                #[cfg(windows)]
                _saved: (None, None),
            });
        }
        #[cfg(windows)]
        let saved = (console::SavedMode::of(console::Stream::Input), console::SavedMode::of(console::Stream::Output));
        crossterm::terminal::enable_raw_mode().context("putting the terminal in raw mode")?;
        #[cfg(windows)]
        {
            // Keys as VT sequences, which is what the pseudo-terminal
            // expects, and the pseudo-terminal's VT output carried out, with
            // a line feed that only feeds a line, as in a VT terminal.
            if let Some(input) = &saved.0 {
                input.add(console::VT_INPUT).context("asking the console for VT input")?;
            }
            if let Some(output) = &saved.1 {
                output.add(console::VT_OUTPUT).context("asking the console for VT output")?;
            }
        }
        Ok(Self {
            raw: true,
            #[cfg(windows)]
            _saved: saved,
        })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        if self.raw {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

/// The Windows console's modes, which crossterm's raw mode leaves as they
/// are beyond line input, echo and processed input.
#[cfg(windows)]
mod console {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, DISABLE_NEWLINE_AUTO_RETURN, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
    };

    pub const VT_INPUT: CONSOLE_MODE = ENABLE_VIRTUAL_TERMINAL_INPUT;
    pub const VT_OUTPUT: CONSOLE_MODE = ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN;

    pub enum Stream {
        Input,
        Output,
    }

    /// A console handle's mode as it was, put back when this is dropped.
    pub struct SavedMode {
        handle: HANDLE,
        mode: CONSOLE_MODE,
    }

    impl SavedMode {
        /// The standard stream's mode, or `None` when it isn't a console.
        pub fn of(stream: Stream) -> Option<Self> {
            let which = match stream {
                Stream::Input => STD_INPUT_HANDLE,
                Stream::Output => STD_OUTPUT_HANDLE,
            };
            // SAFETY: GetStdHandle takes no pointers, and GetConsoleMode
            // writes one CONSOLE_MODE through a pointer to a local.
            unsafe {
                let handle = GetStdHandle(which);
                let mut mode: CONSOLE_MODE = 0;
                (GetConsoleMode(handle, &mut mode) != 0).then_some(Self { handle, mode })
            }
        }

        /// Turns `flags` on, on top of the handle's current mode.
        pub fn add(&self, flags: CONSOLE_MODE) -> std::io::Result<()> {
            // SAFETY: as in `of`, on a handle `of` found to be a console.
            unsafe {
                let mut mode: CONSOLE_MODE = 0;
                if GetConsoleMode(self.handle, &mut mode) == 0 || SetConsoleMode(self.handle, mode | flags) == 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        }
    }

    impl Drop for SavedMode {
        fn drop(&mut self) {
            // SAFETY: SetConsoleMode takes the handle and a value.
            unsafe {
                SetConsoleMode(self.handle, self.mode);
            }
        }
    }
}
