//! # shelbi-session
//!
//! The `shelbi __session` process: **one small detached process per session**
//! that owns one PTY and one headless terminal emulator, and outlives whatever
//! launched it. This is the server side of the remove-tmux session protocol
//! (`shelbi-proto`); the client side is `shelbi-client` / `shelbi-term`.
//!
//! See the "Removing tmux" plan, section "One process per session", and the
//! Phase 0 findings under `docs/removing-tmux/phase0/` (emulator choice, spawn
//! recipe, query responder) that this crate applies.
//!
//! ## Shape
//!
//! - [`spawn::spawn_detached`] — what a *client* calls: launch a `shelbi
//!   __session` process detached (setsid / `systemd-run --user --scope`, stdio to
//!   `/dev/null`) with an explicit environment, so it survives the launcher (and
//!   a launching `ssh`) exiting.
//! - [`session::run`] — the *body* of `shelbi __session`: own the PTY and
//!   emulator, answer terminal queries with no client attached, serve clients on
//!   a Unix socket, and on child exit write `exit.json` + `final.txt`.
//! - [`layout`] — the on-disk directory (`~/.shelbi/sessions/<short-id>/` with
//!   `sock`, `lock`, `meta.json`, `exit.json`, `final.txt`, `raw.log`), and the
//!   short-id hashing that keeps the socket path under the 104-byte limit.
//! - [`lock`] — the lifetime lock (an unheld lock means the session is dead).
//! - [`responder`] — the startup query responder (the session is the *only*
//!   thing that answers cursor/DA/color queries, with no client attached).
//! - [`emulator`] — the headless `alacritty_terminal` emulator, kitty keyboard
//!   protocol enabled, 10,000 lines of scrollback.
//! - [`clipboard`]: the clipboard of the device showing the pane, for the
//!   programs in it (`shelbi clipboard`, OSC 52).
//! - [`history`] — the bounded recent-bytes ring and the optional raw output log.
//! - [`capture`] — the opt-in, timestamped PTY capture (output, input,
//!   resizes, attaches) for finding a rendering glitch after the fact; on
//!   Windows it also checks the emulator against conhost's own screen
//!   (`conhost`).
//! - [`transport`] — the Unix-socket frame server: the full session protocol
//!   (frozen core plus every additive capability — `info`, `paste`, `set-meta`,
//!   `detach`, `cwd`, the pushed title/bell/resized events, in-band sequenced
//!   resize, backpressure `resync`, and keepalive).
//! - [`cwd`] — the live working directory the `cwd` request answers: the last
//!   local OSC 7, else the foreground process's cwd, else the spawn cwd.
//! - [`foreground`] — the program the shell has in front, for the pushed
//!   `event-foreground`.
//! - `sizing`: whose size the PTY takes, and the `size-claim` capability.
//! - [`replay`] — attach replay: serialize the emulator's *full* state (both
//!   buffers, scrollback, saved cursors, scroll region, tabs, charsets, modes,
//!   the kitty keyboard-protocol stack) into a byte stream a fresh client
//!   emulator replays to end up identical. Wired into `attach` and the
//!   backpressure `resync`.
//! - [`output_split`] — rest-boundary framing of the live output stream, so a
//!   frame edge (and the replay/live split a client resumes at) never lands mid
//!   escape sequence or mid UTF-8.
//! - `vt` — the tokenizer the splitter and responder share, following the same
//!   transitions as the emulator's parser so the three agree on sequence ends.
//! - [`daemon_watchdog`] — a background thread that restarts a crashed hub
//!   daemon while this session's project is open (the service units are retired,
//!   so sessions are the watchers).

pub mod capture;
pub mod capture_show;
#[cfg(windows)]
pub mod conhost;
pub mod clipboard;
pub mod cwd;
pub mod daemon_watchdog;
pub mod emulator;
pub mod foreground;
pub mod history;
pub mod layout;
pub mod lock;
pub mod meta;
pub mod output_split;
pub mod procinfo;
pub mod replay;
pub mod resize_spacer;
pub mod responder;
pub mod session;
mod sizing;
pub mod spawn;
pub mod transport;
mod vt;

pub use layout::{SessionPaths, MAX_SOCKET_PATH};
pub use meta::{ExitRecord, Meta, PaneMeta};
pub use session::{run, RunArgs};
pub use spawn::{
    parse_env_arg, spawn_detached, spawn_detached_with_exe, valid_env_key, SpawnSpec, SpawnedSession,
};
