//! Keeps the first key after a resize on Windows from being thrown away.
//!
//! A resize puts a window-size record in the console's input queue, next to the
//! keys. A program from Git for Windows (`sh`, `bash`, `vim`, `less`) sometimes
//! loses the first key after one, about 1 resize in 30 when a restored TUI pane
//! is resized. The key reaches ConPTY and the program never reads it, whether
//! it is typed at once or 1.5 seconds later.
//!
//! The source of the MSYS2 runtime those programs share explains it. It reads
//! the queue from two threads. When its reader finds the size record it lets go
//! of the input lock to raise `SIGWINCH`, and the other thread can take the
//! record out in the meantime. The reader then drops "the size record" by
//! dropping one record from the front, which is now the next key; with nothing
//! queued it waits for one (`send_winch_maybe` and `discard_key_events` in
//! `winsup/cygwin/fhandler/console.cc`).
//!
//! So the session gives it something else to drop: input that follows a resize
//! goes out behind a [`SPACER`], a record programs ignore. It is written in one
//! piece with the input, since conhost takes resizes and typing from separate
//! pipes and a record sent by itself could land before the resize.
//!
//! The spacer is written in win32-input-mode, which a ConPTY that understands
//! it asks for as it starts (`ESC [ ?9001h`). An older one never asks,
//! and is never sent one.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Shift going up, as win32-input-mode writes it
/// (`ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`): one input record with no character.
/// Every console program already sees these from a real keyboard.
pub const SPACER: &[u8] = b"\x1b[16;42;0;0;0;1_";

/// What a ConPTY that reads win32-input-mode sends the terminal at startup.
const WIN32_INPUT_REQUEST: &[u8] = b"\x1b[?9001h";

/// How long after a resize every write still gets a spacer: conhost may not
/// have queued the size record yet, and it has to come before the spacer. The
/// first write after this gets one too, whenever it is.
const SETTLE: Duration = Duration::from_secs(1);

/// Decides which writes to the child go out behind a [`SPACER`].
#[derive(Default)]
pub struct ResizeSpacer {
    st: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The ConPTY asked for win32-input-mode, so it can read a spacer.
    understood: bool,
    /// When the last resize was, until a write has followed it by [`SETTLE`].
    resized: Option<Instant>,
}

impl ResizeSpacer {
    /// Look for the ConPTY's request for win32-input-mode in its output.
    pub fn output(&self, data: &[u8]) {
        let mut st = self.st.lock().unwrap();
        if !st.understood {
            st.understood = data
                .windows(WIN32_INPUT_REQUEST.len())
                .any(|w| w == WIN32_INPUT_REQUEST);
        }
    }

    /// A resize is coming, or has just been applied.
    pub fn resized(&self) {
        self.resized_at(Instant::now());
    }

    fn resized_at(&self, now: Instant) {
        self.st.lock().unwrap().resized = Some(now);
    }

    /// What to write ahead of the next input: a [`SPACER`] or nothing.
    pub fn before_input(&self) -> &'static [u8] {
        self.before_input_at(Instant::now())
    }

    fn before_input_at(&self, now: Instant) -> &'static [u8] {
        let mut st = self.st.lock().unwrap();
        let Some(resized) = st.resized.filter(|_| st.understood) else {
            return b"";
        };
        if now.duration_since(resized) >= SETTLE {
            st.resized = None;
        }
        SPACER
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked() -> ResizeSpacer {
        let s = ResizeSpacer::default();
        s.output(b"\x1b[1t\x1b[c\x1b[?1004h\x1b[?9001h");
        s
    }

    #[test]
    fn input_goes_out_as_typed_until_a_resize() {
        assert_eq!(asked().before_input(), b"");
    }

    #[test]
    fn every_write_gets_one_until_the_resize_has_settled_then_one_more() {
        let s = asked();
        let t = Instant::now();
        s.resized_at(t);
        assert_eq!(s.before_input_at(t), SPACER);
        assert_eq!(s.before_input_at(t + SETTLE / 2), SPACER);
        // The first key long after the resize is as much at risk.
        assert_eq!(s.before_input_at(t + SETTLE * 60), SPACER);
        assert_eq!(s.before_input_at(t + SETTLE * 60), b"");
        // And the next resize starts over.
        s.resized_at(t + SETTLE * 61);
        assert_eq!(s.before_input_at(t + SETTLE * 61), SPACER);
    }

    #[test]
    fn a_conpty_that_never_asked_is_sent_none() {
        let s = ResizeSpacer::default();
        s.output(b"\x1b[?25l\x1b[2J");
        s.resized();
        assert_eq!(s.before_input(), b"");
    }
}
