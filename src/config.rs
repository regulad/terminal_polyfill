//! The configuration file, TOML. It turns off the handling of either
//! sequence, for a terminal that handles that one itself: Windows Terminal
//! handles OSC 52, for one, and OSC 777 from 1.26. A sequence turned off passes
//! through to the terminal unchanged, as any other escape sequence does.
//!
//! ```toml
//! [osc52]
//! enabled = false
//!
//! [osc777]
//! enabled = true
//! ```
//!
//! It is `terminal_polyfill/config.toml` in the configuration directory:
//! `$XDG_CONFIG_HOME` when that is set, on every platform, else `%APPDATA%` on
//! Windows and `~/.config` elsewhere. Without a file, both sequences are
//! handled. A file that can't be read or parsed is reported and otherwise
//! ignored, so the program still starts.

use std::path::PathBuf;

use serde::Deserialize;

use crate::actions;

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// OSC 52, a write to the clipboard.
    pub osc52: Sequence,
    /// OSC 777;notify, a desktop notification.
    pub osc777: Sequence,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sequence {
    /// Whether terminal_polyfill carries out the sequence itself.
    pub enabled: bool,
}

impl Default for Sequence {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// The configuration, or the defaults when there is no file or it is broken.
pub fn load() -> Config {
    let Some(path) = path() else { return Config::default() };
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text).unwrap_or_else(|e| {
            actions::warn(&format!("ignoring {}: {e}", path.display()));
            Config::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => {
            actions::warn(&format!("ignoring {}: {e}", path.display()));
            Config::default()
        }
    }
}

fn parse(text: &str) -> Result<Config, toml::de::Error> {
    toml::from_str(text)
}

fn path() -> Option<PathBuf> {
    Some(config_home()?.join(env!("CARGO_PKG_NAME")).join("config.toml"))
}

/// `$XDG_CONFIG_HOME`, else the platform's own directory for configuration.
/// An empty value counts as unset, as the XDG Base Directory specification
/// says.
fn config_home() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    set("XDG_CONFIG_HOME")
        .or_else(|| if cfg!(windows) { set("APPDATA") } else { std::env::home_dir().map(|home| home.join(".config")) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_file_handles_both() {
        assert_eq!(parse("").unwrap(), Config::default());
        assert!(Config::default().osc52.enabled && Config::default().osc777.enabled);
    }

    #[test]
    fn either_can_be_turned_off() {
        let config = parse("[osc52]\nenabled = false\n").unwrap();
        assert!(!config.osc52.enabled);
        assert!(config.osc777.enabled);
        let config = parse("[osc777]\nenabled = false\n").unwrap();
        assert!(config.osc52.enabled);
        assert!(!config.osc777.enabled);
    }

    #[test]
    fn an_unknown_key_is_an_error() {
        assert!(parse("[osc52]\nenable = false\n").is_err());
        assert!(parse("[osc8]\nenabled = false\n").is_err());
    }
}
