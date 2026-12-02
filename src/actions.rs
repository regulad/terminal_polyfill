//! What the polyfill does with the OSCs it claims, and the worker thread that
//! does it, off the output path so a slow clipboard or notification server
//! never holds up the terminal.

use std::sync::mpsc;

use base64::Engine as _;

use crate::config::Config;
use crate::osc;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// OSC 52: put this text on the clipboard.
    Copy(String),
    /// OSC 777;notify: show a desktop notification.
    Notify { title: String, body: String },
}

/// Whether the polyfill handles an OSC with this payload. Others go on to the
/// terminal, and so do the sequences the configuration turns off.
pub fn claims(payload: &[u8], config: &Config) -> bool {
    match osc::number(payload) {
        b"52" => config.osc52.enabled,
        // urxvt's notify extension. VTE builds that carried Fedora's patch
        // also used 777 for precmd and preexec, which aren't notifications.
        b"777" => config.osc777.enabled && payload.starts_with(b"777;notify;"),
        _ => false,
    }
}

/// The action for a claimed payload, or `None` for one that asks for
/// nothing: a clipboard read (`?`), or a copy that isn't valid base64.
pub fn parse(payload: &[u8]) -> Option<Action> {
    if let Some(rest) = payload.strip_prefix(b"777;notify;") {
        // The title runs to the next `;`; the body is everything after it,
        // semicolons and all.
        let (title, body) = match rest.iter().position(|&b| b == b';') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => (rest, &b""[..]),
        };
        return Some(Action::Notify {
            title: String::from_utf8_lossy(title).into_owned(),
            body: String::from_utf8_lossy(body).into_owned(),
        });
    }
    let rest = payload.strip_prefix(b"52;")?;
    // `52;<selections>;<data>`. The selection (clipboard, primary, ...) is
    // dropped: every copy goes to the clipboard, as osc52pty did.
    let data = match rest.iter().position(|&b| b == b';') {
        Some(i) => &rest[i + 1..],
        None => rest,
    };
    if data == b"?" {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    Some(Action::Copy(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Starts the worker and returns the channel that feeds it.
pub fn spawn_worker() -> mpsc::Sender<Action> {
    let (sender, receiver) = mpsc::channel::<Action>();
    std::thread::spawn(move || {
        set_notification_application();
        // Kept for the whole session: on X11 and Wayland the owner of a copy
        // serves it to whoever pastes, so the text lasts only as long as this.
        let mut clipboard: Option<arboard::Clipboard> = None;
        for action in receiver {
            match action {
                Action::Copy(text) => {
                    if clipboard.is_none() {
                        match arboard::Clipboard::new() {
                            Ok(c) => clipboard = Some(c),
                            Err(e) => {
                                warn(&format!("no clipboard to copy to: {e}"));
                                continue;
                            }
                        }
                    }
                    if let Some(c) = clipboard.as_mut()
                        && let Err(e) = c.set_text(text)
                    {
                        warn(&format!("copying to the clipboard failed: {e}"));
                    }
                }
                Action::Notify { title, body } => {
                    let mut notification = notify_rust::Notification::new();
                    notification.summary(&title).body(&body);
                    #[cfg(all(unix, not(target_os = "macos")))]
                    notification.appname(env!("CARGO_PKG_NAME"));
                    if let Err(e) = notification.show() {
                        warn(&format!("showing a notification failed: {e}"));
                    }
                }
            }
        }
    });
    sender
}

/// On macOS a notification is shown as some application's. Use the
/// terminal's own, so it carries the terminal's icon and a click on it opens
/// the terminal.
#[cfg(target_os = "macos")]
fn set_notification_application() {
    let bundle = match std::env::var("TERM_PROGRAM").as_deref() {
        Ok("Apple_Terminal") => "com.apple.Terminal",
        Ok("iTerm.app") => "com.googlecode.iterm2",
        _ => "com.apple.Terminal",
    };
    if let Err(e) = notify_rust::set_application(bundle) {
        warn(&format!("notifications can't be shown as {bundle}'s: {e}"));
    }
}

#[cfg(not(target_os = "macos"))]
fn set_notification_application() {}

/// A warning on stderr. The terminal is in raw mode, so the line ends in
/// CR LF.
pub fn warn(message: &str) {
    eprint!("{}: warning: {message}\r\n", env!("CARGO_PKG_NAME"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_copies_and_notifications_only() {
        let config = Config::default();
        assert!(claims(b"52;c;aGk=", &config));
        assert!(claims(b"777;notify;T;B", &config));
        assert!(!claims(b"777;precmd", &config));
        assert!(!claims(b"0;title", &config));
        assert!(!claims(b"5;1;rgb:00/00/00", &config));
    }

    #[test]
    fn a_sequence_turned_off_is_left_to_the_terminal() {
        let mut config = Config::default();
        config.osc52.enabled = false;
        assert!(!claims(b"52;c;aGk=", &config));
        assert!(claims(b"777;notify;T;B", &config));
        config.osc777.enabled = false;
        assert!(!claims(b"777;notify;T;B", &config));
    }

    #[test]
    fn a_copy() {
        assert_eq!(parse(b"52;c;aGVsbG8="), Some(Action::Copy("hello".into())));
        assert_eq!(parse(b"52;;aGk="), Some(Action::Copy("hi".into())));
    }

    #[test]
    fn a_clipboard_read_or_bad_base64_does_nothing() {
        assert_eq!(parse(b"52;c;?"), None);
        assert_eq!(parse(b"52;c;***"), None);
    }

    #[test]
    fn a_notification() {
        assert_eq!(
            parse(b"777;notify;Claude Code;Response ready"),
            Some(Action::Notify { title: "Claude Code".into(), body: "Response ready".into() })
        );
    }

    #[test]
    fn a_notification_body_keeps_its_semicolons() {
        assert_eq!(parse(b"777;notify;T;a;b"), Some(Action::Notify { title: "T".into(), body: "a;b".into() }));
        assert_eq!(parse(b"777;notify;T"), Some(Action::Notify { title: "T".into(), body: String::new() }));
    }
}
