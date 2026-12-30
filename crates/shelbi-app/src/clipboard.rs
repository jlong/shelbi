//! A pane's requests of this device's clipboard, shared by both clients.
//!
//! A program in a pane, on whatever machine it runs, can copy to the clipboard
//! of the device the pane is shown on, and ask to read it (`shelbi clipboard`,
//! or OSC 52 for a copy). Its session hands the request to the one client that
//! controls the pane ([`shelbi_proto::capability::CLIPBOARD_HOST`]), and the
//! rest is decided here:
//!
//! - Only the pane the user is in, in a window that has the focus, gets
//!   anything. Any other is refused, with a toast.
//! - A copy goes through, and a toast says so.
//! - A read waits for the user ([`PaneClipboard::asking`]). They allow it by
//!   pasting in the pane, the one gesture that already means "give this program
//!   my clipboard": typing goes to the program as ever and can't allow a read
//!   by accident. Esc denies it. The desktop app has buttons for both.
//!
//! In the TUI that paste is the outer terminal's own, so its permissions apply,
//! and a read works wherever pasting does.
//!
//! The client owns the clipboard and the connection; nothing here does I/O or
//! keeps what was copied.

use std::collections::VecDeque;

use shelbi_proto::{ClipboardOp, ClipboardOutcome, ClipboardReply, ClipboardRequest, Osc52Refusal};

use crate::toast::Toast;

/// What the prompt for a read says.
pub const READ_PROMPT: &str = "A program in this pane wants to read your clipboard.";

/// Writes a text to the clipboard: something the user should know about it, if
/// anything, or why it can't be done.
pub type CopyResult = Result<Option<String>, String>;

/// The clipboard requests of one pane's session.
#[derive(Debug, Default)]
pub struct PaneClipboard {
    /// Handed over by the session, not looked at yet.
    waiting: VecDeque<ClipboardRequest>,
    /// The read the user is being asked about.
    read: Option<u64>,
}

/// What came of a request.
#[derive(Debug, PartialEq, Eq)]
pub struct Decision {
    /// The answer, unless the user is being asked.
    pub reply: Option<ClipboardReply>,
    pub toast: Option<Toast>,
}

impl PaneClipboard {
    /// The session handed over `request`.
    pub fn requested(&mut self, request: ClipboardRequest) {
        self.waiting.push_back(request);
    }

    /// The session took request `id` back. `true` when the user was being asked
    /// about it, so the prompt goes.
    pub fn cancelled(&mut self, id: u64) -> bool {
        self.waiting.retain(|r| r.id != id);
        self.read.take_if(|read| *read == id).is_some()
    }

    /// Whether the user is being asked to allow a read.
    pub fn asking(&self) -> bool {
        self.read.is_some()
    }

    /// The user allowed the read: the answer, with the clipboard's `text`.
    /// `None` when they weren't being asked.
    pub fn allow(&mut self, text: &str) -> Option<ClipboardReply> {
        self.read.take().map(|id| ClipboardReply::read(id, text.to_string()))
    }

    /// The user denied the read.
    pub fn deny(&mut self) -> Option<ClipboardReply> {
        self.read.take().map(|id| ClipboardReply::new(id, ClipboardOutcome::Denied))
    }

    /// Settle the next request, if there is one. `in_front`: the user is in
    /// this pane, and its window has the focus. `copy` writes the clipboard;
    /// `reads` is why this client can't be pasted into, if it can't.
    pub fn next(
        &mut self,
        in_front: bool,
        copy: impl FnOnce(&str) -> CopyResult,
        reads: Result<(), String>,
    ) -> Option<Decision> {
        let ClipboardRequest { id, op } = self.waiting.pop_front()?;
        let end = |outcome| ClipboardReply::new(id, outcome);
        let settled = |reply, toast| Some(Decision { reply: Some(reply), toast });
        if !in_front {
            let toast = match op {
                ClipboardOp::Copy { .. } => Some("copy to"),
                ClipboardOp::Read => Some("read"),
                ClipboardOp::Refused { .. } | ClipboardOp::Unknown => None,
            }
            .map(|what| Toast::error(format!("A program in a pane you're not in tried to {what} your clipboard")));
            return settled(end(ClipboardOutcome::NotInFront), toast);
        }
        match op {
            ClipboardOp::Copy { text } => match copy(text.as_str()) {
                Ok(note) => {
                    let said = copied(text.as_str());
                    let toast = match &note {
                        Some(note) => Toast::error(format!("{said}. {note}")),
                        None => Toast::info(said),
                    };
                    settled(end(ClipboardOutcome::Done).with_note(note), Some(toast))
                }
                Err(why) => settled(
                    end(ClipboardOutcome::Unsupported).with_note(Some(why.clone())),
                    Some(Toast::error(format!("A program couldn't copy to your clipboard: {why}"))),
                ),
            },
            ClipboardOp::Read => match reads {
                Ok(()) => {
                    self.read = Some(id);
                    Some(Decision { reply: None, toast: None })
                }
                Err(why) => settled(end(ClipboardOutcome::Unsupported).with_note(Some(why)), None),
            },
            ClipboardOp::Refused { what } => {
                let toast = match what {
                    Osc52Refusal::Read => {
                        "A program tried to read your clipboard with OSC 52. `shelbi clipboard paste` can, once you allow it"
                    }
                    Osc52Refusal::TooLarge => "A program tried to copy more than 1 MB to your clipboard",
                    Osc52Refusal::Unknown => "A program's clipboard request was turned down",
                };
                settled(end(ClipboardOutcome::Done), Some(Toast::error(toast)))
            }
            ClipboardOp::Unknown => settled(end(ClipboardOutcome::Unsupported), None),
        }
    }
}

/// How much a program copied. Never what.
fn copied(text: &str) -> String {
    match text.chars().count() {
        1 => "A program copied 1 character to your clipboard".into(),
        n => format!("A program copied {n} characters to your clipboard"),
    }
}

/// Text a terminal pasted, as it was copied: terminals send a line break as a
/// carriage return, the key that types one.
pub fn from_terminal_paste(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_proto::ClipboardText;

    fn with(op: ClipboardOp) -> PaneClipboard {
        let mut pane = PaneClipboard::default();
        pane.requested(ClipboardRequest { id: 7, op });
        pane
    }

    fn copy_of(text: &str) -> ClipboardOp {
        ClipboardOp::Copy { text: ClipboardText::new(text) }
    }

    fn never(_: &str) -> CopyResult {
        panic!("the clipboard was written")
    }

    #[test]
    fn a_copy_from_the_pane_in_front_is_written_and_said_without_the_text() {
        let mut got = String::new();
        let decision = with(copy_of("sécret\n"))
            .next(
                true,
                |t| {
                    got = t.to_string();
                    Ok(None)
                },
                Ok(()),
            )
            .unwrap();
        assert_eq!(got, "sécret\n");
        assert_eq!(decision.reply, Some(ClipboardReply::new(7, ClipboardOutcome::Done)));
        assert_eq!(decision.toast.unwrap().text, "A program copied 7 characters to your clipboard");
    }

    #[test]
    fn a_pane_in_the_background_neither_writes_nor_asks() {
        for op in [copy_of("x"), ClipboardOp::Read] {
            let mut pane = with(op);
            let decision = pane.next(false, never, Ok(())).unwrap();
            assert_eq!(decision.reply, Some(ClipboardReply::new(7, ClipboardOutcome::NotInFront)));
            assert!(decision.toast.is_some());
            assert!(!pane.asking());
            assert_eq!(pane.allow("secret"), None, "a paste is only a paste");
        }
    }

    #[test]
    fn a_read_waits_for_the_user_and_is_answered_once() {
        let mut pane = with(ClipboardOp::Read);
        assert_eq!(pane.next(true, never, Ok(())), Some(Decision { reply: None, toast: None }));
        assert!(pane.asking());
        assert_eq!(pane.allow("a\nü"), Some(ClipboardReply::read(7, "a\nü".into())));
        assert_eq!((pane.allow("b"), pane.deny()), (None, None));

        let mut pane = with(ClipboardOp::Read);
        pane.next(true, never, Ok(()));
        assert_eq!(pane.deny(), Some(ClipboardReply::new(7, ClipboardOutcome::Denied)));
    }

    #[test]
    fn a_request_taken_back_is_gone_asked_about_or_not() {
        let mut pane = with(ClipboardOp::Read);
        assert!(!pane.cancelled(7), "nobody was asked yet");
        assert_eq!(pane.next(true, never, Ok(())), None);
        let mut pane = with(ClipboardOp::Read);
        pane.next(true, never, Ok(()));
        assert!(!pane.cancelled(8));
        assert!(pane.cancelled(7));
        assert_eq!(pane.allow("secret"), None);
    }

    #[test]
    fn what_the_terminal_cant_do_reaches_the_program() {
        let why = "no clipboard here".to_string();
        let copy = with(copy_of("x")).next(true, |_| Err(why.clone()), Ok(())).unwrap().reply.unwrap();
        let read = with(ClipboardOp::Read).next(true, never, Err(why)).unwrap().reply.unwrap();
        for reply in [copy, read] {
            assert_eq!((reply.outcome, reply.note.as_deref()), (ClipboardOutcome::Unsupported, Some("no clipboard here")));
        }
    }

    #[test]
    fn a_terminals_paste_gets_its_line_breaks_back() {
        assert_eq!(from_terminal_paste("a\rb\r\nc\nd"), "a\nb\nc\nd");
    }
}
