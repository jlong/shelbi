//! The clipboard of whatever shows this TUI.
//!
//! The TUI has no clipboard of its own: the terminal it runs in does, possibly
//! a machine or two away. Copying to it is an OSC 52, which reaches the
//! terminal wherever it is, and on a Mac also `pbcopy`, when that is the Mac in
//! front of the user. Reading from it is the user's paste
//! ([`shelbi_app::clipboard`]).
//!
//! An OSC 52 is never acknowledged, so what is known of the terminal from its
//! environment is all there is to warn the user with ([`Outer::of`]).

use std::io::{self, Write};

use shelbi_app::clipboard::CopyResult;

/// What the terminal does with a copy, as far as its environment tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outer {
    /// It takes one, or nothing says otherwise.
    Takes,
    /// It may not, and what to do then.
    Doubtful(&'static str),
    /// It has no clipboard, and can't be pasted into.
    Without(&'static str),
}

const NO_CLIPBOARD: &str =
    "the terminal Shelbi runs in has no clipboard. Open Shelbi in a terminal app, or use the Shelbi app";
const TMUX: &str = "If it isn't there, tmux kept it: `tmux set -s set-clipboard on`";
const SCREEN: &str = "If it isn't there, GNU Screen kept it: run shelbi outside Screen";
const NO_OSC52: &str = "If it isn't there, your terminal doesn't take copies from programs (OSC 52)";

impl Outer {
    /// By the environment `var`. `native`: a copy also goes to this machine's
    /// own clipboard, which is the user's.
    fn of(var: impl Fn(&str) -> Option<String>, native: bool) -> Self {
        let set = |key: &str| var(key).is_some_and(|v| !v.is_empty());
        if matches!(var("TERM").as_deref(), Some("linux" | "dumb")) {
            Outer::Without(NO_CLIPBOARD)
        } else if native {
            Outer::Takes
        } else if set("TMUX") {
            Outer::Doubtful(TMUX)
        } else if set("STY") {
            Outer::Doubtful(SCREEN)
        } else if set("VTE_VERSION") || var("TERM_PROGRAM").as_deref() == Some("Apple_Terminal") {
            Outer::Doubtful(NO_OSC52)
        } else {
            Outer::Takes
        }
    }
}

/// The outer terminal's clipboard.
pub(crate) struct OuterClipboard {
    outer: Outer,
    /// A seam, so a test doesn't write to the real one.
    write: fn(&str),
}

impl OuterClipboard {
    pub fn detect() -> Self {
        Self { outer: Outer::of(|key| std::env::var(key).ok(), native_is_the_users()), write: copy_to_clipboard }
    }

    /// Put a program's `text` on it.
    pub fn copy(&self, text: &str) -> CopyResult {
        let note = match self.outer {
            Outer::Takes => None,
            Outer::Doubtful(note) => Some(note.to_string()),
            Outer::Without(why) => return Err(why.to_string()),
        };
        (self.write)(text);
        Ok(note)
    }

    /// Whether the user can paste from it, or why not.
    pub fn reads(&self) -> Result<(), String> {
        match self.outer {
            Outer::Without(why) => Err(why.to_string()),
            Outer::Takes | Outer::Doubtful(_) => Ok(()),
        }
    }

    /// One that takes copies through `write`.
    #[cfg(all(test, unix))]
    pub fn recording(write: fn(&str)) -> Self {
        Self { outer: Outer::Takes, write }
    }
}

/// Copy `text` to the clipboard: OSC 52, which works over SSH and through an
/// outer tmux/Screen when configured, and the native clipboard when it is the
/// user's.
pub(crate) fn copy_to_clipboard(text: &str) {
    let mut out = io::stdout();
    let _ = out.write_all(&super::terminal_view::osc52(text));
    let _ = out.flush();
    if native_is_the_users() {
        native_clipboard(text);
    }
}

/// Whether this machine's own clipboard can be written to, and is that of the
/// device in front of the user: not over SSH, where `pbcopy` would fill the
/// clipboard of a Mac somewhere else.
fn native_is_the_users() -> bool {
    cfg!(target_os = "macos") && !["SSH_CONNECTION", "SSH_TTY"].iter().any(|key| std::env::var_os(key).is_some())
}

#[cfg(target_os = "macos")]
fn native_clipboard(text: &str) {
    use std::process::{Command, Stdio};
    if let Ok(mut child) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

#[cfg(not(target_os = "macos"))]
fn native_clipboard(_text: &str) {
    // On Linux the OSC 52 path is the primary; a native fallback (wl-copy /
    // xclip) is deferred: it needs display-server detection.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(vars: &[(&str, &str)], native: bool) -> Outer {
        Outer::of(|key| vars.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string()), native)
    }

    #[test]
    fn a_terminal_that_may_not_take_a_copy_is_told_apart() {
        assert_eq!(of(&[("TERM", "xterm-kitty")], false), Outer::Takes);
        assert_eq!(of(&[("TERM", "linux")], false), Outer::Without(NO_CLIPBOARD));
        assert_eq!(of(&[("TERM", "tmux-256color"), ("TMUX", "/tmp/x")], false), Outer::Doubtful(TMUX));
        assert_eq!(of(&[("STY", "1.x")], false), Outer::Doubtful(SCREEN));
        assert_eq!(of(&[("VTE_VERSION", "7600")], false), Outer::Doubtful(NO_OSC52));
        assert_eq!(of(&[("TERM_PROGRAM", "Apple_Terminal")], false), Outer::Doubtful(NO_OSC52));
        assert_eq!(of(&[("TERM_PROGRAM", "Apple_Terminal")], true), Outer::Takes, "pbcopy has it");
    }

    #[test]
    fn a_terminal_without_a_clipboard_is_neither_written_nor_read() {
        let outer = OuterClipboard { outer: Outer::Without(NO_CLIPBOARD), write: |_| panic!("written") };
        assert_eq!(outer.copy("x"), Err(NO_CLIPBOARD.to_string()));
        assert_eq!(outer.reads(), Err(NO_CLIPBOARD.to_string()));
    }
}
