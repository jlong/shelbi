//! The clipboard of the device showing this pane, for the programs in it.
//!
//! The clipboard is on the client's side, possibly another machine, and a
//! session can have several clients. Two ways in:
//!
//! - **A clipboard request** ([`ClipboardRequest`]), which `shelbi clipboard
//!   copy` and `shelbi clipboard paste` send to the session's own socket. Only
//!   a process that runs in this pane may ask
//!   ([`crate::procinfo::runs_under`]).
//! - **OSC 52**, printed by any tool that knows it (vim, tmux, a script).
//!   [`Osc52Filter`] takes it out of the output, so what was copied is in no
//!   client's stream, replay, scrollback, `raw.log` or capture. It can copy but
//!   never read: a terminal answers a query by typing at the PTY, and by the
//!   time the user has decided, another program may be reading it.
//!
//! [`Desk`] passes a request on to exactly one client, the one that controls
//! the pane, and takes the reply to it from that client alone. Whether the user
//! is really in that pane, and whether they allow a read, is the client's to
//! decide: it is the side with a user in front of it.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_proto::{
    ClipboardCancel, ClipboardOp, ClipboardOutcome, ClipboardReply, ClipboardRequest, ClipboardText, ExtFrame,
    Osc52Refusal, MAX_CLIPBOARD_BYTES,
};

use crate::transport::{ClientChannel, ClientRegistry};

// ---- OSC 52 ----------------------------------------------------------------

/// What starts an OSC 52.
const START: &[u8] = b"\x1b]52;";

/// What stands in for one that was taken out. Its ESC ended whatever string or
/// sequence came before it, and must still.
const STAND_IN: &[u8] = b"\x1b\\";

/// The most of an OSC 52's body worth keeping: the largest text in base64, and
/// room for the clipboard's letters before it.
const MAX_BODY: usize = MAX_CLIPBOARD_BYTES.div_ceil(3) * 4 + 16;

const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;

/// An OSC 52 a program printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Osc52 {
    /// Copy this.
    Copy(ClipboardText),
    /// Read the clipboard named by these letters.
    Query(String),
    /// Copy something over [`MAX_CLIPBOARD_BYTES`].
    TooLarge,
}

#[derive(Default)]
enum At {
    /// Outside one, with this much of [`START`] just read (and held back).
    #[default]
    Text,
    /// In its body.
    Body,
    /// After the ESC that ended it, which a `\` completes to an ST.
    Ended,
}

/// Takes OSC 52 out of the output, across any split of the reads.
#[derive(Default)]
pub struct Osc52Filter {
    at: At,
    /// How much of [`START`] has been read.
    started: usize,
    body: Vec<u8>,
    /// The body went over [`MAX_BODY`]: the rest is dropped.
    over: bool,
}

impl Osc52Filter {
    /// `data` without its OSC 52s, which are added to `found`.
    pub fn push<'a>(&mut self, data: &'a [u8], found: &mut Vec<Osc52>) -> Cow<'a, [u8]> {
        // Most output has none: nothing begun, and no ESC in it.
        if matches!(self.at, At::Text) && self.started == 0 && !data.contains(&ESC) {
            return Cow::Borrowed(data);
        }
        let mut out = Vec::with_capacity(data.len() + START.len());
        for &b in data {
            match self.at {
                At::Text => self.text(b, &mut out),
                At::Body => match b {
                    BEL => self.end(At::Text, found, &mut out),
                    ESC => self.end(At::Ended, found, &mut out),
                    CAN | SUB => {
                        self.body = Vec::new();
                        self.over = false;
                        self.end(At::Text, found, &mut out);
                    }
                    // The parser ignores the other controls in a string.
                    0x00..=0x1f => {}
                    _ if self.over => {}
                    _ if self.body.len() >= MAX_BODY => {
                        self.over = true;
                        self.body = Vec::new();
                    }
                    _ => self.body.push(b),
                },
                At::Ended => {
                    self.at = At::Text;
                    if b != b'\\' {
                        // That ESC began something else.
                        self.started = 1;
                        self.text(b, &mut out);
                    }
                }
            }
        }
        Cow::Owned(out)
    }

    /// What is held back at the end of the output.
    pub fn flush(&mut self) -> &'static [u8] {
        &START[..std::mem::take(&mut self.started)]
    }

    fn text(&mut self, b: u8, out: &mut Vec<u8>) {
        if b == START[self.started] {
            self.started += 1;
            if self.started == START.len() {
                self.started = 0;
                self.over = false;
                self.at = At::Body;
            }
            return;
        }
        out.extend_from_slice(self.flush());
        if b == ESC {
            self.started = 1;
        } else {
            out.push(b);
        }
    }

    fn end(&mut self, next: At, found: &mut Vec<Osc52>, out: &mut Vec<u8>) {
        self.at = next;
        out.extend_from_slice(STAND_IN);
        let body = std::mem::take(&mut self.body);
        found.extend(if self.over { Some(Osc52::TooLarge) } else { parse(&body) });
    }
}

/// The body of an OSC 52: `<clipboards>;<base64 or ?>`. `None` for what isn't
/// acted on: another selection than the clipboard, text that isn't UTF-8, and
/// an empty or broken payload (xterm clears the clipboard for one, which no
/// program needs).
fn parse(body: &[u8]) -> Option<Osc52> {
    let split = body.iter().position(|b| *b == b';')?;
    let (names, payload) = (&body[..split], &body[split + 1..]);
    if payload == b"?" {
        // Echoed to the program, so nothing but a clipboard's letter.
        let known = names.iter().filter(|b| b"cpqs01234567".contains(b));
        return Some(Osc52::Query(known.map(|b| char::from(*b)).collect()));
    }
    // None named is xterm's default; `p` and `q` alone are X's other
    // selections.
    if !names.is_empty() && !names.contains(&b'c') && !names.contains(&b's') {
        return None;
    }
    let text = String::from_utf8(decode_base64(payload)?).ok().filter(|t| !t.is_empty())?;
    let text = ClipboardText::new(text);
    Some(if text.is_too_large() { Osc52::TooLarge } else { Osc52::Copy(text) })
}

/// The answer to an OSC 52 query: that the clipboard is empty. It gives nothing
/// away, and a program that waits for an answer (Neovim does, for seconds)
/// goes on at once.
pub fn empty_answer(names: &str) -> Vec<u8> {
    format!("\x1b]52;{names};\x1b\\").into_bytes()
}

/// Standard base64, padded or not.
fn decode_base64(text: &[u8]) -> Option<Vec<u8>> {
    let end = text.iter().rposition(|b| *b != b'=').map_or(0, |i| i + 1);
    let text = &text[..end];
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for group in text.chunks(4) {
        if group.len() == 1 {
            return None;
        }
        let mut n = 0u32;
        for i in 0..4 {
            let value = match group.get(i) {
                None => 0,
                Some(b @ b'A'..=b'Z') => b - b'A',
                Some(b @ b'a'..=b'z') => b - b'a' + 26,
                Some(b @ b'0'..=b'9') => b - b'0' + 52,
                Some(b'+') => 62,
                Some(b'/') => 63,
                Some(_) => return None,
            };
            n = (n << 6) | u32::from(value);
        }
        out.extend_from_slice(&n.to_be_bytes()[1..group.len()]);
    }
    Some(out)
}

// ---- requests --------------------------------------------------------------

/// The most requests one session has out at a time.
const MAX_PENDING: usize = 4;

/// How long an OSC 52, which nobody waits for, counts as out when its client
/// never answered (the frame was dropped with a lagging client's queue).
const UNANSWERED: Duration = Duration::from_secs(30);

/// A request a client has yet to answer.
struct Pending {
    /// The session's id for it.
    id: u64,
    /// The only client that may answer it.
    client: u64,
    /// Who asked, and their id for it. `None` for an OSC 52.
    from: Option<(Arc<ClientChannel>, u64)>,
    read: bool,
    sent: Instant,
}

impl Pending {
    fn answer(&self, reply: ClipboardReply) {
        if let Some((asker, id)) = &self.from {
            send(asker, ExtFrame::ClipboardReply(ClipboardReply { id: *id, ..reply }));
        }
    }

    fn end(&self, outcome: ClipboardOutcome) {
        self.answer(ClipboardReply::new(0, outcome));
    }
}

#[derive(Default)]
struct DeskState {
    last_id: u64,
    /// The attached client that last sent input.
    controller: Option<u64>,
    pending: Vec<Pending>,
}

/// Passes clipboard requests to the client that controls the pane, and its
/// replies back to who asked.
#[derive(Default)]
pub struct Desk(Mutex<DeskState>);

fn send(to: &ClientChannel, frame: ExtFrame) {
    if let Ok(bytes) = frame.encode() {
        to.enqueue_priority(&bytes);
    }
}

fn cancel(clients: &ClientRegistry, pending: &Pending) {
    if let Some(client) = clients.get(pending.client) {
        send(&client, ExtFrame::ClipboardCancel(ClipboardCancel { id: pending.id }));
    }
}

impl Desk {
    /// Attached client `id` sent input: it controls the pane now. A read still
    /// waiting on another client is taken back, since the user has left it.
    ///
    /// A connection that only types (a prompt handed to an agent) isn't
    /// attached, and never takes control from the user's.
    pub fn took_control(&self, clients: &ClientRegistry, id: u64) {
        let mut st = self.0.lock().unwrap();
        if st.controller.replace(id) == Some(id) {
            return;
        }
        st.pending.retain(|p| {
            let stays = !p.read || p.client == id;
            if !stays {
                cancel(clients, p);
                p.end(ClipboardOutcome::NotInFront);
            }
            stays
        });
    }

    /// Pass `op` on, for `from` (who asked and their id for it, or `None` for
    /// an OSC 52). `from` always hears back: here, or from [`Desk::answer`].
    pub fn ask(&self, clients: &ClientRegistry, from: Option<(Arc<ClientChannel>, u64)>, op: ClipboardOp) {
        let mut st = self.0.lock().unwrap();
        st.pending.retain(|p| p.from.is_some() || p.sent.elapsed() < UNANSWERED);
        let read = op == ClipboardOp::Read;
        let mut pending = Pending { id: st.last_id + 1, client: 0, from, read, sent: Instant::now() };
        match &op {
            ClipboardOp::Copy { text } if text.is_too_large() => return pending.end(ClipboardOutcome::TooLarge),
            ClipboardOp::Unknown => return pending.end(ClipboardOutcome::Unsupported),
            _ => {}
        }
        // The client that has control, or the only one there is while none has
        // typed yet.
        let client = match st.controller {
            Some(id) => clients.get(id),
            None => clients.only_attached(),
        };
        let Some(client) = client else {
            return pending.end(ClipboardOutcome::NoClient);
        };
        if !client.is_clipboard_host() {
            return pending.end(ClipboardOutcome::Unsupported);
        }
        if st.pending.len() >= MAX_PENDING || (read && st.pending.iter().any(|p| p.read)) {
            return pending.end(ClipboardOutcome::Busy);
        }
        st.last_id = pending.id;
        pending.client = client.id;
        send(&client, ExtFrame::ClipboardRequest(ClipboardRequest { id: pending.id, op }));
        st.pending.push(pending);
    }

    /// Client `from` answered a request. Ignored unless it is out, and `from`
    /// is the client it was sent to.
    pub fn answer(&self, from: u64, mut reply: ClipboardReply) {
        let mut st = self.0.lock().unwrap();
        let Some(at) = st.pending.iter().position(|p| p.id == reply.id && p.client == from) else {
            return;
        };
        let pending = st.pending.swap_remove(at);
        if !pending.read || reply.outcome != ClipboardOutcome::Done {
            reply.text = None;
        }
        if reply.text.as_ref().is_some_and(ClipboardText::is_too_large) {
            reply = ClipboardReply::new(reply.id, ClipboardOutcome::TooLarge);
        }
        pending.answer(reply);
    }

    /// Client `id` left (or stopped watching): what it was asked ends without
    /// an answer, and what it asked for is taken back.
    pub fn left(&self, clients: &ClientRegistry, id: u64) {
        let mut st = self.0.lock().unwrap();
        if st.controller == Some(id) {
            st.controller = None;
        }
        st.pending.retain(|p| {
            if p.client == id {
                p.end(ClipboardOutcome::NoClient);
                return false;
            }
            if p.from.as_ref().is_some_and(|(asker, _)| asker.id == id) {
                cancel(clients, p);
                return false;
            }
            true
        });
    }
}

/// What to tell the client about an OSC 52.
pub fn osc52_op(found: Osc52) -> ClipboardOp {
    match found {
        Osc52::Copy(text) => ClipboardOp::Copy { text },
        Osc52::Query(_) => ClipboardOp::Refused { what: Osc52Refusal::Read },
        Osc52::TooLarge => ClipboardOp::Refused { what: Osc52Refusal::TooLarge },
    }
}

#[cfg(test)]
#[path = "clipboard_tests.rs"]
mod tests;
