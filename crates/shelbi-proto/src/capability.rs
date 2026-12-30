//! Additive capabilities — the **non-frozen** part of the protocol.
//!
//! NOT FROZEN. Everything in this module is additive: a capability is announced
//! in the [`Hello`](crate::Hello) and a client uses it only when the session
//! advertised it, falling back to the frozen core otherwise. Names and frames
//! here may be added, renamed before they ship, or reshaped by the protocol
//! subtask (`rt-protocol-client`). None of this is part of the compatibility
//! guarantee.
//!
//! ## Why capabilities exist
//!
//! A session keeps the binary it started with, so a current client may talk to
//! a session built from an older release. The frozen core (hello, attach,
//! output, input, resize, snapshot, kill, exited) is always available. Anything
//! newer is gated behind a capability string so an old session simply does not
//! announce it and the client degrades gracefully.
//!
//! ## The capabilities
//!
//! Each name gates one or more [`ExtFrame`](crate::ExtFrame) kinds, defined in
//! [`crate::ext`]. A **request** capability ([`INFO`], [`PASTE`], [`SET_META`],
//! [`DETACH`], [`CWD`], [`COLORS`], [`SIZE_CLAIM`]) is used by a client only when the *session*
//! announced it, falling back to the frozen core otherwise. A **pushed** capability ([`EVENT_TITLE`],
//! [`EVENT_BELL`], [`EVENT_RESIZED`], [`EVENT_FOREGROUND`], [`OUTPUT_RESIZED`], [`RESYNC`]) is sent by
//! the session only to clients that announced understanding it, so an unknown
//! frame never lands on a peer that would reject it. [`KEEPALIVE`] is symmetric:
//! either end may `ping` and the other answers `pong`.
//!
//! - [`INFO`]: `info` request/reply — title, size, mode flags, metadata, child
//!   state.
//! - [`PASTE`]: `paste` — deliver text with bracketed paste when the program
//!   enabled it (distinct from raw [`Input`](crate::Input)).
//! - [`SET_META`]: `set-meta` — update a session's metadata (`meta.json`).
//! - [`DETACH`]: `detach` — explicit unsubscribe (the core only has implicit
//!   detach on disconnect).
//! - [`EVENT_TITLE`], [`EVENT_BELL`], [`EVENT_RESIZED`]: pushed events for a
//!   title change, a bell, and a size change.
//! - [`EVENT_FOREGROUND`]: pushed event for the program in the terminal's
//!   foreground, sent on attach and whenever it changes.
//! - [`OUTPUT_RESIZED`]: the in-band `resized(seq, cols, rows)` marker that
//!   rides the output stream so every emulator reflows at the same byte offset;
//!   [`EVENT_RESIZED`] is the out-of-band form for clients that watch size
//!   without reading output.
//! - [`RESYNC`]: backpressure recovery — a dropped-behind client is sent a fresh
//!   snapshot and the sequence to resume from instead of blocking the PTY.
//! - [`KEEPALIVE`]: `ping`/`pong`, so a dead connection is noticed (the relay
//!   depends on it).
//! - [`CWD`]: `cwd` request/reply — the session's *live* working directory
//!   (the last local OSC 7, else the foreground process's cwd, else the spawn
//!   cwd). [`InfoData::cwd`](crate::InfoData::cwd) stays the spawn cwd.
//! - [`COLORS`]: `colors`, the client's default colors, sent when it attaches
//!   and again whenever they change (a light/dark switch, another theme), so
//!   the program in the session can follow them.
//! - [`CLIPBOARD`] and [`CLIPBOARD_HOST`]: a program in the pane copies to, or
//!   asks to read, the clipboard of the device showing it. The session
//!   announces the first; only a client that can reach a clipboard and ask its
//!   user announces the second ([`VIEWER`]).
//! - [`SIZE_CLAIM`]: `size-claim`, a client claims the session's size or gives
//!   it back. Once it has sent either, what it types no longer takes the size.

/// `info`: request current title, size, mode flags, metadata, and child state.
pub const INFO: &str = "info";

/// `paste`: deliver text using bracketed paste when the program enabled it.
pub const PASTE: &str = "paste";

/// `set-meta`: update a session's metadata.
pub const SET_META: &str = "set-meta";

/// `detach`: explicitly unsubscribe from a session's output.
pub const DETACH: &str = "detach";

/// Pushed event: the session's title changed.
pub const EVENT_TITLE: &str = "event-title";

/// Pushed event: the program rang the bell.
pub const EVENT_BELL: &str = "event-bell";

/// Pushed event: the session's size changed (out-of-band).
pub const EVENT_RESIZED: &str = "event-resized";

/// Pushed event: which program the session's shell has in the foreground, on
/// attach and on every change. A session that can't tell (a ConPTY) announces
/// it all the same and says there is none.
pub const EVENT_FOREGROUND: &str = "event-foreground";

/// In-band `resized` markers riding the output stream (sequenced), so client
/// emulators reflow at the same point in the byte stream.
pub const OUTPUT_RESIZED: &str = "output-resized";

/// Backpressure recovery: a lagging client is dropped to a fresh snapshot
/// (`resync`) rather than blocking the PTY or growing a queue without bound.
pub const RESYNC: &str = "resync";

/// Keepalive `ping`/`pong`, so a dead connection is noticed.
pub const KEEPALIVE: &str = "keepalive";

/// `cwd`: request the session's live working directory. A session without it
/// (built before it existed) only knows its spawn cwd, which
/// [`InfoData::cwd`](crate::InfoData::cwd) and `meta.json` carry.
pub const CWD: &str = "cwd";

/// `colors`: the client's default foreground and background, now. The
/// [`Hello`](crate::Hello) can only say what they were when it connected; a
/// session without this keeps answering color queries with those.
pub const COLORS: &str = "colors";

/// `clipboard-request` / `clipboard-reply`: the session takes a clipboard
/// request from a program in its pane and passes it to the client that
/// controls the pane.
pub const CLIPBOARD: &str = "clipboard";

/// `size-claim`: the client says when it wants the session's size, instead of
/// taking it by typing ([`SizeClaim`](crate::SizeClaim)). For one much smaller
/// than the others, such as a phone. A client opts in by sending the frame:
/// announcing the name does nothing, since every client announces [`ALL`]. A
/// session without it gives its size to whoever types.
pub const SIZE_CLAIM: &str = "size-claim";

/// Announced by a **client** that can write its device's clipboard and ask its
/// user before giving any of it out. Deliberately not in [`ALL`]: a probe or a
/// viewer without a user in front of it must not be handed a request it would
/// never answer. A client that shows sessions connects with [`VIEWER`].
pub const CLIPBOARD_HOST: &str = "clipboard-host";

/// Every additive capability name this build knows about, for use in a
/// [`Hello`](crate::Hello)'s capability list. NOT FROZEN.
pub const ALL: &[&str] = &[
    INFO,
    PASTE,
    SET_META,
    DETACH,
    EVENT_TITLE,
    EVENT_BELL,
    EVENT_RESIZED,
    EVENT_FOREGROUND,
    OUTPUT_RESIZED,
    RESYNC,
    KEEPALIVE,
    CWD,
    COLORS,
    CLIPBOARD,
    SIZE_CLAIM,
];

/// What a client showing a session to its user announces: [`ALL`], and
/// [`CLIPBOARD_HOST`].
pub const VIEWER: &[&str] = &[
    INFO,
    PASTE,
    SET_META,
    DETACH,
    EVENT_TITLE,
    EVENT_BELL,
    EVENT_RESIZED,
    EVENT_FOREGROUND,
    OUTPUT_RESIZED,
    RESYNC,
    KEEPALIVE,
    CWD,
    COLORS,
    CLIPBOARD,
    SIZE_CLAIM,
    CLIPBOARD_HOST,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewer_announces_everything_and_its_clipboard() {
        assert_eq!(VIEWER.split_last(), Some((&CLIPBOARD_HOST, ALL)));
    }
}
