//! Additive-capability frames — the **non-frozen** wire types.
//!
//! NOT FROZEN. Everything here is additive: a capability is announced in the
//! [`Hello`](crate::Hello) and used by a peer only when the other end advertised
//! it (see [`crate::capability`]). These frame kinds take type bytes at or above
//! [`FrameType::CAPABILITY_BASE`](crate::FrameType::CAPABILITY_BASE), so a
//! frozen-core-only peer treats them as [`ProtoError::UnknownFrameType`] and
//! never misreads one. The names, byte values, and payloads here may change in
//! lockstep with the client/daemon version; none of it is part of the
//! compatibility guarantee the frozen core gives.
//!
//! ## Framing
//!
//! Identical length-prefix shape to the frozen core
//! (`[len: u32 BE][type: u8][payload]`), so one [`decode_any`] can read either a
//! core [`Frame`](crate::Frame) or an [`ExtFrame`] off the same stream. Every
//! ext payload is JSON (none are high-volume), which keeps the module small and
//! the wire self-describing.

use serde::{Deserialize, Serialize};

use crate::clipboard::{ClipboardCancel, ClipboardReply, ClipboardRequest};
use crate::error::ProtoError;
use crate::frame::{Frame, FrameType};
use crate::message::ClientColors;

const LEN_PREFIX: usize = 4;

/// Type bytes for the additive frames. All at or above
/// [`FrameType::CAPABILITY_BASE`]; a frozen-core peer rejects them as unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExtType {
    /// [`Info`] request.
    Info = 0x80,
    /// [`InfoData`] reply.
    InfoData = 0x81,
    /// [`Paste`] — text with bracketed paste when the program enabled it.
    Paste = 0x82,
    /// [`SetMeta`] — update `meta.json`.
    SetMeta = 0x83,
    /// `detach` — explicit unsubscribe (no payload).
    Detach = 0x84,
    /// [`Resized`] — in-band resize marker riding the output stream (sequenced).
    Resized = 0x85,
    /// [`EventTitle`] — pushed: the title changed.
    EventTitle = 0x86,
    /// `event-bell` — pushed: the bell rang (no payload).
    EventBell = 0x87,
    /// [`EventResized`] — pushed, out-of-band: the size changed.
    EventResized = 0x88,
    /// [`Resync`] — backpressure recovery: a fresh snapshot and the sequence it
    /// resumes from.
    Resync = 0x89,
    /// `ping` — keepalive probe (no payload).
    Ping = 0x8a,
    /// `pong` — keepalive reply (no payload).
    Pong = 0x8b,
    /// [`Cwd`] request — the session's live working directory.
    Cwd = 0x8c,
    /// [`CwdData`] reply.
    CwdData = 0x8d,
    /// [`ClientColors`] — the client's default colors, now.
    Colors = 0x8e,
    /// [`EventForeground`] — pushed: another program is in the foreground.
    EventForeground = 0x8f,
    /// [`ClipboardRequest`] — a program's, or the session's on its behalf.
    ClipboardRequest = 0x90,
    /// [`ClipboardReply`] — the answer to one.
    ClipboardReply = 0x91,
    /// [`ClipboardCancel`] — the session takes one back.
    ClipboardCancel = 0x92,
    /// [`SizeClaim`] — the client claims the size, or gives it back.
    SizeClaim = 0x93,
}

impl ExtType {
    /// Map a wire byte to an ext type, or `None` if it is not one.
    pub fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            0x80 => Self::Info,
            0x81 => Self::InfoData,
            0x82 => Self::Paste,
            0x83 => Self::SetMeta,
            0x84 => Self::Detach,
            0x85 => Self::Resized,
            0x86 => Self::EventTitle,
            0x87 => Self::EventBell,
            0x88 => Self::EventResized,
            0x89 => Self::Resync,
            0x8a => Self::Ping,
            0x8b => Self::Pong,
            0x8c => Self::Cwd,
            0x8d => Self::CwdData,
            0x8e => Self::Colors,
            0x8f => Self::EventForeground,
            0x90 => Self::ClipboardRequest,
            0x91 => Self::ClipboardReply,
            0x92 => Self::ClipboardCancel,
            0x93 => Self::SizeClaim,
            _ => return None,
        })
    }
}

/// Request current session facts: title, size, mode flags, metadata, child
/// state. The reply is [`InfoData`]. Reserved for future fields; empty today.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Info {}

/// Reply to [`Info`]: everything a client needs to render chrome without reading
/// the output stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfoData {
    /// The window title the program last set, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Current PTY width in columns.
    pub cols: u16,
    /// Current PTY height in rows.
    pub rows: u16,
    /// Whether the program is on the alternate screen.
    pub alt_screen: bool,
    /// Whether bracketed paste is enabled.
    pub bracketed_paste: bool,
    /// Active Kitty keyboard-protocol flags (0 if none).
    pub kitty_flags: u8,
    /// The readable session name (`meta.json`).
    pub name: String,
    /// The task id this session serves, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The child command line.
    pub argv: Vec<String>,
    /// The child's working directory.
    pub cwd: String,
    /// Whether the child is still running (always true while a session serves;
    /// a client learns of exit from the [`Exited`](crate::Exited) event).
    pub child_running: bool,
    /// Whether the terminal's foreground process group is the child's own.
    /// For a shell that is sitting at its prompt it is, and while a command
    /// runs in front of it it isn't. `None` when the session can't tell (a
    /// ConPTY has no foreground group) or is older than this field: a client
    /// must not read that as "nothing runs".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_in_front: Option<bool>,
}

/// Deliver `text` as a paste. The session wraps it in bracketed-paste markers
/// when the program enabled that mode, and otherwise writes it raw; either way
/// it is written to the PTY whole, arbitrated against other input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paste {
    /// The text to paste.
    pub text: String,
}

/// Update a session's `meta.json`. A `None` field is left unchanged. Setting
/// `task` to `Some("")` clears the task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMeta {
    /// New readable name, or `None` to leave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New task id (`Some("")` clears it), or `None` to leave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// In-band resize marker: travels in the **same ordered stream** as
/// [`Output`](crate::Output), carrying its own sequence number, so every client
/// emulator reflows at exactly the same point in the byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resized {
    /// Monotonic sequence number, from the same counter as [`Output`](crate::Output).
    pub seq: u64,
    /// New width in columns.
    pub cols: u16,
    /// New height in rows.
    pub rows: u16,
}

/// Pushed event: the program set a new window title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTitle {
    /// The new title.
    pub title: String,
}

/// Pushed event (out-of-band): the session's size changed. The out-of-band form
/// of [`Resized`], for a client that watches size without reading output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventResized {
    /// New width in columns.
    pub cols: u16,
    /// New height in rows.
    pub rows: u16,
}

/// The program that leads the terminal's foreground process group, as the
/// machine the session runs on names it. Names only: no path, no arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundProgram {
    /// The name it was run by (`vi`), or its executable's when it was run by
    /// none that reads as one.
    pub name: String,
    /// Its executable file's own name when that is another (`vim`, for a `vi`
    /// that is a link to it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
}

/// Pushed event: the program the session's shell has in the foreground. Sent
/// to a client as it attaches, then whenever it changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventForeground {
    /// `None` while the session's own child is in front (a shell at its
    /// prompt), and when the session can't tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<ForegroundProgram>,
}

/// Attach replay / backpressure recovery. Sent on `attach` (the initial
/// replay) and when a client falls too far behind (its queued output is dropped
/// and it is refreshed). Carries a **regenerated escape-sequence byte stream**
/// that reconstructs the session's full emulator state — both screen buffers,
/// scrollback, saved cursors, scroll region, tab stops, charsets, every mode
/// including the kitty keyboard-protocol stack — plus the sequence number live
/// output resumes from. The client feeds `replay` into a fresh emulator and
/// continues from `seq`; the stream is self-contained (it begins with a full
/// reset), so a lagging client need not clear its emulator first.
///
/// Encoded as `[seq: u64 BE][replay bytes]` — **not** JSON — like
/// [`Output`](crate::Output), so a large replay (scrollback can be many KB)
/// does not pay JSON's byte-array blow-up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resync {
    /// The sequence number the next live [`Output`](crate::Output) will carry.
    pub seq: u64,
    /// The regenerated escape-sequence byte stream reconstructing full emulator
    /// state. Fed into a fresh emulator, it ends up identical to the session's.
    pub replay: Vec<u8>,
}

/// Request the session's live working directory. The reply is [`CwdData`].
/// Reserved for future fields; empty today.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cwd {}

/// Where a [`CwdData`] answer came from, freshest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CwdSource {
    /// The last OSC 7 (`file://host/path`) the program printed, naming this
    /// machine.
    Osc7,
    /// The cwd of the PTY's foreground process group (tmux's
    /// `pane_current_path` rule).
    Process,
    /// The directory the session was spawned in: nothing fresher was known.
    Spawn,
    /// A source added by a newer session than this client.
    #[serde(other)]
    Unknown,
}

/// Reply to [`Cwd`]: the session's best answer for where its program is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CwdData {
    /// The absolute directory.
    pub path: String,
    /// Which rule produced it.
    pub source: CwdSource,
}

/// Claim the session's size, or give it back.
///
/// Sending either one also changes how the session treats this connection from
/// then on: its [`Input`](crate::Input) and [`Paste`] no longer take the size
/// (nor does an empty input), only a claim does. So a client that wants to type
/// without resizing the session for everyone sends `claim: false` first,
/// before its [`Resize`](crate::Resize) and `attach`.
///
/// A claim lasts until the client releases it, detaches or disconnects, and the
/// size then goes back to the last client that had it and is still attached.
/// It also ends when another client takes the size, by typing or claiming.
/// While no client of the other kind is attached, the size this one reports is
/// used without a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeClaim {
    /// Take the size (`true`), or give it back (`false`).
    pub claim: bool,
}

/// A decoded additive-capability frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtFrame {
    /// `info` request.
    Info(Info),
    /// `info` reply.
    InfoData(InfoData),
    /// `paste`.
    Paste(Paste),
    /// `set-meta`.
    SetMeta(SetMeta),
    /// `detach` (no payload).
    Detach,
    /// In-band resize marker.
    Resized(Resized),
    /// Pushed title-changed event.
    EventTitle(EventTitle),
    /// Pushed bell event (no payload).
    EventBell,
    /// Pushed out-of-band resize event.
    EventResized(EventResized),
    /// Backpressure-recovery snapshot.
    Resync(Resync),
    /// Keepalive probe (no payload).
    Ping,
    /// Keepalive reply (no payload).
    Pong,
    /// `cwd` request.
    Cwd(Cwd),
    /// `cwd` reply.
    CwdData(CwdData),
    /// `colors`: what the client draws the session's default colors as, from
    /// now on. Sent only to a session that announced
    /// [`COLORS`](crate::capability::COLORS).
    Colors(ClientColors),
    /// Pushed foreground-program event.
    EventForeground(EventForeground),
    /// `clipboard-request`. Sent to a session that announced
    /// [`CLIPBOARD`](crate::capability::CLIPBOARD), and to a client that
    /// announced [`CLIPBOARD_HOST`](crate::capability::CLIPBOARD_HOST).
    ClipboardRequest(ClipboardRequest),
    /// `clipboard-reply`.
    ClipboardReply(ClipboardReply),
    /// `clipboard-cancel`.
    ClipboardCancel(ClipboardCancel),
    /// `size-claim`. Sent only to a session that announced
    /// [`SIZE_CLAIM`](crate::capability::SIZE_CLAIM).
    SizeClaim(SizeClaim),
}

impl ExtFrame {
    /// The wire type byte for this frame.
    pub fn ext_type(&self) -> ExtType {
        match self {
            ExtFrame::Info(_) => ExtType::Info,
            ExtFrame::InfoData(_) => ExtType::InfoData,
            ExtFrame::Paste(_) => ExtType::Paste,
            ExtFrame::SetMeta(_) => ExtType::SetMeta,
            ExtFrame::Detach => ExtType::Detach,
            ExtFrame::Resized(_) => ExtType::Resized,
            ExtFrame::EventTitle(_) => ExtType::EventTitle,
            ExtFrame::EventBell => ExtType::EventBell,
            ExtFrame::EventResized(_) => ExtType::EventResized,
            ExtFrame::Resync(_) => ExtType::Resync,
            ExtFrame::Ping => ExtType::Ping,
            ExtFrame::Pong => ExtType::Pong,
            ExtFrame::Cwd(_) => ExtType::Cwd,
            ExtFrame::CwdData(_) => ExtType::CwdData,
            ExtFrame::Colors(_) => ExtType::Colors,
            ExtFrame::EventForeground(_) => ExtType::EventForeground,
            ExtFrame::ClipboardRequest(_) => ExtType::ClipboardRequest,
            ExtFrame::ClipboardReply(_) => ExtType::ClipboardReply,
            ExtFrame::ClipboardCancel(_) => ExtType::ClipboardCancel,
            ExtFrame::SizeClaim(_) => ExtType::SizeClaim,
        }
    }

    fn encode_payload(&self) -> Result<Vec<u8>, ProtoError> {
        Ok(match self {
            ExtFrame::Info(m) => serde_json::to_vec(m)?,
            ExtFrame::InfoData(m) => serde_json::to_vec(m)?,
            ExtFrame::Paste(m) => serde_json::to_vec(m)?,
            ExtFrame::SetMeta(m) => serde_json::to_vec(m)?,
            ExtFrame::Resized(m) => serde_json::to_vec(m)?,
            ExtFrame::EventTitle(m) => serde_json::to_vec(m)?,
            ExtFrame::EventResized(m) => serde_json::to_vec(m)?,
            ExtFrame::Cwd(m) => serde_json::to_vec(m)?,
            ExtFrame::CwdData(m) => serde_json::to_vec(m)?,
            ExtFrame::Colors(m) => serde_json::to_vec(m)?,
            ExtFrame::EventForeground(m) => serde_json::to_vec(m)?,
            ExtFrame::ClipboardRequest(m) => serde_json::to_vec(m)?,
            ExtFrame::ClipboardReply(m) => serde_json::to_vec(m)?,
            ExtFrame::ClipboardCancel(m) => serde_json::to_vec(m)?,
            ExtFrame::SizeClaim(m) => serde_json::to_vec(m)?,
            // Binary, not JSON: `[seq: u64 BE][replay bytes]` (see [`Resync`]).
            ExtFrame::Resync(m) => {
                let mut buf = Vec::with_capacity(8 + m.replay.len());
                buf.extend_from_slice(&m.seq.to_be_bytes());
                buf.extend_from_slice(&m.replay);
                buf
            }
            // Payload-less frames carry an empty JSON object so the body is never
            // zero-length (a zero body is rejected by the decoder).
            ExtFrame::Detach | ExtFrame::EventBell | ExtFrame::Ping | ExtFrame::Pong => {
                b"{}".to_vec()
            }
        })
    }

    /// Encode to full wire bytes (length prefix + type byte + payload).
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let payload = self.encode_payload()?;
        let body_len = 1 + payload.len();
        if body_len > crate::MAX_FRAME_LEN {
            return Err(ProtoError::FrameTooLarge(body_len));
        }
        let mut out = Vec::with_capacity(LEN_PREFIX + body_len);
        out.extend_from_slice(&(body_len as u32).to_be_bytes());
        out.push(self.ext_type() as u8);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decode a single ext frame from the front of `buf`. The type byte must be
    /// an ext byte; a core or unknown byte is [`ProtoError::UnknownFrameType`].
    pub fn decode(buf: &[u8]) -> Result<(ExtFrame, usize), ProtoError> {
        if buf.len() < LEN_PREFIX {
            return Err(ProtoError::Incomplete {
                needed: Some(LEN_PREFIX - buf.len()),
            });
        }
        let body_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if body_len == 0 {
            return Err(ProtoError::MalformedPayload { kind: "frame" });
        }
        if body_len > crate::MAX_FRAME_LEN {
            return Err(ProtoError::FrameTooLarge(body_len));
        }
        let total = LEN_PREFIX + body_len;
        if buf.len() < total {
            return Err(ProtoError::Incomplete {
                needed: Some(total - buf.len()),
            });
        }
        let type_byte = buf[LEN_PREFIX];
        let payload = &buf[LEN_PREFIX + 1..total];
        let ty = ExtType::from_u8(type_byte).ok_or(ProtoError::UnknownFrameType(type_byte))?;
        let frame = match ty {
            ExtType::Info => ExtFrame::Info(serde_json::from_slice(payload)?),
            ExtType::InfoData => ExtFrame::InfoData(serde_json::from_slice(payload)?),
            ExtType::Paste => ExtFrame::Paste(serde_json::from_slice(payload)?),
            ExtType::SetMeta => ExtFrame::SetMeta(serde_json::from_slice(payload)?),
            ExtType::Detach => ExtFrame::Detach,
            ExtType::Resized => ExtFrame::Resized(serde_json::from_slice(payload)?),
            ExtType::EventTitle => ExtFrame::EventTitle(serde_json::from_slice(payload)?),
            ExtType::EventBell => ExtFrame::EventBell,
            ExtType::EventResized => ExtFrame::EventResized(serde_json::from_slice(payload)?),
            ExtType::Resync => {
                if payload.len() < 8 {
                    return Err(ProtoError::MalformedPayload { kind: "resync" });
                }
                let seq = u64::from_be_bytes(payload[..8].try_into().unwrap());
                ExtFrame::Resync(Resync {
                    seq,
                    replay: payload[8..].to_vec(),
                })
            }
            ExtType::Ping => ExtFrame::Ping,
            ExtType::Pong => ExtFrame::Pong,
            ExtType::Cwd => ExtFrame::Cwd(serde_json::from_slice(payload)?),
            ExtType::CwdData => ExtFrame::CwdData(serde_json::from_slice(payload)?),
            ExtType::Colors => ExtFrame::Colors(serde_json::from_slice(payload)?),
            ExtType::EventForeground => ExtFrame::EventForeground(serde_json::from_slice(payload)?),
            ExtType::ClipboardRequest => ExtFrame::ClipboardRequest(serde_json::from_slice(payload)?),
            ExtType::ClipboardReply => ExtFrame::ClipboardReply(serde_json::from_slice(payload)?),
            ExtType::ClipboardCancel => ExtFrame::ClipboardCancel(serde_json::from_slice(payload)?),
            ExtType::SizeClaim => ExtFrame::SizeClaim(serde_json::from_slice(payload)?),
        };
        Ok((frame, total))
    }
}

/// Either a frozen-core [`Frame`] or an additive [`ExtFrame`]. What a peer
/// reading the shared stream decodes from each frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnyFrame {
    /// A frozen-core frame.
    Core(Frame),
    /// An additive-capability frame.
    Ext(ExtFrame),
}

/// Decode one frame of either kind from the front of `buf`, dispatching on the
/// type byte: below [`FrameType::CAPABILITY_BASE`] it is a core frame, at or
/// above it an ext frame. Returns the frame and bytes consumed, or
/// [`ProtoError::Incomplete`] when the buffer does not yet hold a whole frame.
pub fn decode_any(buf: &[u8]) -> Result<(AnyFrame, usize), ProtoError> {
    if buf.len() < LEN_PREFIX {
        return Err(ProtoError::Incomplete {
            needed: Some(LEN_PREFIX - buf.len()),
        });
    }
    let body_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if body_len == 0 {
        return Err(ProtoError::MalformedPayload { kind: "frame" });
    }
    if body_len > crate::MAX_FRAME_LEN {
        return Err(ProtoError::FrameTooLarge(body_len));
    }
    let total = LEN_PREFIX + body_len;
    if buf.len() < total {
        return Err(ProtoError::Incomplete {
            needed: Some(total - buf.len()),
        });
    }
    let type_byte = buf[LEN_PREFIX];
    if type_byte < FrameType::CAPABILITY_BASE {
        let (f, n) = Frame::decode(buf)?;
        Ok((AnyFrame::Core(f), n))
    } else {
        let (e, n) = ExtFrame::decode(buf)?;
        Ok((AnyFrame::Ext(e), n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(frame: ExtFrame) {
        let bytes = frame.encode().expect("encode");
        let (decoded, consumed) = ExtFrame::decode(&bytes).expect("decode");
        assert_eq!(decoded, frame);
        assert_eq!(consumed, bytes.len());
        // And through the unified decoder.
        let (any, n) = decode_any(&bytes).expect("decode_any");
        assert_eq!(any, AnyFrame::Ext(frame));
        assert_eq!(n, bytes.len());
    }

    #[test]
    fn every_ext_frame_round_trips() {
        roundtrip(ExtFrame::Info(Info::default()));
        roundtrip(ExtFrame::InfoData(InfoData {
            title: Some("agent".into()),
            cols: 120,
            rows: 40,
            alt_screen: true,
            bracketed_paste: true,
            kitty_flags: 1,
            name: "demo/ws/alpha".into(),
            task: Some("fix-login".into()),
            argv: vec!["claude".into()],
            cwd: "/tmp/wt".into(),
            child_running: true,
            child_in_front: Some(true),
        }));
        roundtrip(ExtFrame::Paste(Paste {
            text: "hello\nworld".into(),
        }));
        roundtrip(ExtFrame::SetMeta(SetMeta {
            name: Some("demo/ws/beta".into()),
            task: Some(String::new()),
        }));
        roundtrip(ExtFrame::Detach);
        roundtrip(ExtFrame::Resized(Resized {
            seq: 99,
            cols: 100,
            rows: 30,
        }));
        roundtrip(ExtFrame::EventTitle(EventTitle {
            title: "t".into(),
        }));
        roundtrip(ExtFrame::EventBell);
        roundtrip(ExtFrame::EventResized(EventResized { cols: 80, rows: 24 }));
        roundtrip(ExtFrame::Resync(Resync {
            seq: 7,
            replay: b"\x1bc\x1b[0mhi".to_vec(),
        }));
        // An empty replay still round-trips (the seq prefix is always present).
        roundtrip(ExtFrame::Resync(Resync {
            seq: 0,
            replay: Vec::new(),
        }));
        roundtrip(ExtFrame::Ping);
        roundtrip(ExtFrame::Pong);
        roundtrip(ExtFrame::Cwd(Cwd::default()));
        for source in [CwdSource::Osc7, CwdSource::Process, CwdSource::Spawn] {
            roundtrip(ExtFrame::CwdData(CwdData {
                path: "/tmp/wt/src".into(),
                source,
            }));
        }
        roundtrip(ExtFrame::Colors(ClientColors {
            foreground: crate::Rgb { r: 2, g: 3, b: 3 },
            background: crate::Rgb { r: 255, g: 255, b: 255 },
        }));
        roundtrip(ExtFrame::EventForeground(EventForeground::default()));
        roundtrip(ExtFrame::EventForeground(EventForeground {
            program: Some(ForegroundProgram {
                name: "vi".into(),
                executable: Some("vim".into()),
            }),
        }));
        let text = || crate::ClipboardText::new("caf\u{e9}\n\u{1f980}\ttab");
        for op in [
            crate::ClipboardOp::Copy { text: text() },
            crate::ClipboardOp::Read,
            crate::ClipboardOp::Refused { what: crate::Osc52Refusal::Read },
        ] {
            roundtrip(ExtFrame::ClipboardRequest(ClipboardRequest { id: 9, op }));
        }
        roundtrip(ExtFrame::ClipboardReply(
            ClipboardReply::read(9, text().into_string()).with_note(Some("a note".into())),
        ));
        roundtrip(ExtFrame::ClipboardCancel(ClipboardCancel { id: 9 }));
        for claim in [true, false] {
            roundtrip(ExtFrame::SizeClaim(SizeClaim { claim }));
        }
    }

    /// A newer session may answer with a source this client has never heard
    /// of: the path still reads, the source as [`CwdSource::Unknown`].
    #[test]
    fn a_cwd_source_from_a_newer_session_still_decodes() {
        let data: CwdData =
            serde_json::from_str(r#"{"path":"/srv","source":"shell-integration"}"#).unwrap();
        assert_eq!(data.path, "/srv");
        assert_eq!(data.source, CwdSource::Unknown);
        assert_eq!(
            serde_json::to_string(&CwdSource::Osc7).unwrap(),
            r#""osc7""#
        );
    }

    #[test]
    fn decode_any_routes_core_and_ext() {
        let core = Frame::Resize(crate::Resize { cols: 80, rows: 24 })
            .encode()
            .unwrap();
        let (any, _) = decode_any(&core).unwrap();
        assert!(matches!(any, AnyFrame::Core(Frame::Resize(_))));

        let ext = ExtFrame::Ping.encode().unwrap();
        let (any, _) = decode_any(&ext).unwrap();
        assert!(matches!(any, AnyFrame::Ext(ExtFrame::Ping)));
    }

    #[test]
    fn decode_any_reports_bytes_consumed_across_a_mixed_stream() {
        let mut stream = Frame::Input(crate::Input { data: b"x".to_vec() })
            .encode()
            .unwrap();
        stream.extend(ExtFrame::EventBell.encode().unwrap());
        let (first, n1) = decode_any(&stream).unwrap();
        assert!(matches!(first, AnyFrame::Core(Frame::Input(_))));
        let (second, n2) = decode_any(&stream[n1..]).unwrap();
        assert_eq!(second, AnyFrame::Ext(ExtFrame::EventBell));
        assert_eq!(n1 + n2, stream.len());
    }

    #[test]
    fn ext_type_bytes_are_all_in_the_capability_range() {
        for b in 0x80u8..=0x93 {
            let ty = ExtType::from_u8(b).unwrap();
            assert_eq!(ty as u8, b);
            assert!(ty as u8 >= FrameType::CAPABILITY_BASE);
        }
        assert!(ExtType::from_u8(0x94).is_none());
    }

    #[test]
    fn incomplete_is_reported_until_the_whole_frame_is_present() {
        let bytes = ExtFrame::Resync(Resync {
            seq: 1,
            replay: b"state".to_vec(),
        })
        .encode()
        .unwrap();
        assert!(matches!(
            ExtFrame::decode(&bytes[..3]),
            Err(ProtoError::Incomplete { .. })
        ));
        assert!(matches!(
            ExtFrame::decode(&bytes[..bytes.len() - 1]),
            Err(ProtoError::Incomplete { .. })
        ));
        assert!(ExtFrame::decode(&bytes).is_ok());
    }
}
