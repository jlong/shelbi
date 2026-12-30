//! The `shelbi __session` process body: own one PTY and one headless emulator,
//! answer terminal queries, serve clients, and on child exit write `exit.json` +
//! `final.txt` and quit.
//!
//! This is the long-lived, already-detached process (the detaching is done by
//! [`crate::spawn::spawn_detached`] before `exec`). It:
//!
//! 1. holds the lifetime [`lock`](crate::lock) and writes `meta.json`,
//! 2. opens a PTY with `portable-pty` and spawns the child in it with the
//!    explicit, scrubbed login environment,
//! 3. runs a reader thread that feeds the emulator, answers terminal queries off
//!    it (the [`responder`](crate::responder)), retains recent bytes, optionally
//!    logs raw output, surfaces title/bell events, and broadcasts sequenced
//!    output to attached clients,
//! 4. serves clients on a Unix socket (the full session protocol — see
//!    [`crate::transport`]), with a debounced PTY resize that follows the most
//!    recently active client and a keepalive ping, and
//! 5. on child exit (or SIGTERM/SIGHUP) kills the child's **process group**,
//!    pushes the `exited` event, writes `exit.json` (naming the signal and, when
//!    the kernel reports it, the sending pid and its command) and `final.txt`,
//!    and exits. Windows has no signals: there the group kill terminates the
//!    child's process tree, and a session stops via a `kill` frame (which ends
//!    the child) or by being terminated outright.
//!
//! ## Output ordering and sizing
//!
//! Every output chunk and every in-band `resized` marker is assigned a sequence
//! number under one gate ([`Shared::output`]) and enqueued to clients while the
//! gate is held, so the two travel in one totally ordered stream. The PTY takes
//! the size of the most recently active client (last to send input), debounced
//! by [`RESIZE_DEBOUNCE`] so a drag of the window does not thrash the child.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use shelbi_core::platform::{self, ipc::UnixListener, signal};
use shelbi_proto::{ClientColors, ExtFrame, Frame, Output, Resized};

use crate::emulator::{EmuEvent, Emulator};
use crate::history::{RawLog, RawRing};
use crate::layout::SessionPaths;
use crate::lock::SessionLock;
use crate::meta::{ExitRecord, Meta};
use crate::responder::{ColorState, CursorSource, FixedCursor, KittyFlags, Responder};
use crate::transport::{info_data, serve_client, ClientRegistry};

/// Lines of scrollback included (above the last screen) in `final.txt`.
const FINAL_HISTORY_LINES: usize = 1000;

/// How long a size must hold steady before the PTY is resized to it. Coalesces a
/// burst of resizes (a window drag) into one child resize.
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(20);

/// How often the session sends a keepalive `ping` to connected clients.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(20);

/// Grace period after the child exits for client writers to flush the pushed
/// `exited` event before the process tears down.
const EXIT_FLUSH_GRACE: Duration = Duration::from_millis(100);

/// Set by the SIGTERM/SIGHUP handler (or a dead listener) to ask the main loop
/// to shut down.
static TERMINATE: AtomicBool = AtomicBool::new(false);

/// The first terminating signal received (`0` = none: the shutdown was asked
/// for internally, by a dead listener). Recorded so `exit.json` names the real
/// signal instead of assuming SIGTERM.
static TERM_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// The pid that sent [`TERM_SIGNAL`] (`0` = unknown). A session host only dies
/// to a signal when something outside Shelbi's normal teardown aimed one at it
/// (a `kill`, a `pkill` pattern, a supervisor reap), so naming the sender in
/// `exit.json` is what turns "every session died at once" into a culprit.
static TERM_SENDER: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn on_terminate(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    _ctx: *mut libc::c_void,
) {
    // Only the first signal is recorded: a second one (a supervisor escalating)
    // must not overwrite the sender that started the shutdown.
    if TERM_SIGNAL
        .compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        TERM_SENDER.store(signal_sender_pid(info), Ordering::SeqCst);
    }
    TERMINATE.store(true, Ordering::SeqCst);
}

/// The sending pid carried in a `SA_SIGINFO` signal's `siginfo_t`, or `0` when
/// the kernel didn't supply one. Async-signal-safe: a plain field read.
#[cfg(unix)]
fn signal_sender_pid(info: *const libc::siginfo_t) -> i32 {
    if info.is_null() {
        return 0;
    }
    // SAFETY: the kernel hands the handler a valid `siginfo_t` for an
    // `SA_SIGINFO` handler; we only read the sender-pid field.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let pid = unsafe { (*info).si_pid() };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let pid = unsafe { (*info).si_pid };
    pid
}

/// Arguments for [`run`] — what `shelbi __session` was launched with.
#[derive(Debug, Clone)]
pub struct RunArgs {
    /// Short directory id (computed by the spawner).
    pub id: String,
    /// Readable session name, recorded in `meta.json`.
    pub name: String,
    /// Working directory for the child.
    pub cwd: PathBuf,
    /// Initial screen size.
    pub cols: u16,
    /// Initial screen size.
    pub rows: u16,
    /// Task id this session serves, if any.
    pub task: Option<String>,
    /// Whether the project enabled the full raw output log.
    pub raw_output_log: bool,
    /// The child program and its arguments.
    pub child_argv: Vec<String>,
    /// Variables the child gets on top of the scrubbed login environment
    /// (a split pane's `SHELBI_PANE`, an agent pane's `SHELBI_AGENT`, ...).
    /// Applied last, so they override a login variable of the same name.
    pub env: Vec<(String, String)>,
    /// What a split pane launched, recorded in `meta.json` ([`Meta::pane`]).
    pub pane: Option<crate::meta::PaneMeta>,
    /// The colors to answer the child's color queries with until a client
    /// reports its own: the configured theme's. `None` is a dark default.
    pub colors: Option<ClientColors>,
    /// Whether this session acts as a daemon watchdog (see
    /// [`crate::daemon_watchdog`]). True for a real `shelbi __session`; set
    /// `false` by in-process tests that drive [`run`] on a thread. The watchdog
    /// loops for the life of the process reading the global `$SHELBI_HOME`, so a
    /// test that mutates that env var per case (the standard per-test temp-home
    /// pattern) would otherwise race the watchdog's reads — a data race that
    /// stays hidden while a short run finishes before the first ~15s tick, but
    /// surfaces under a long, loaded `cargo test --workspace` where a tick lands
    /// mid-suite. A test session also has no daemon to keep alive.
    pub manage_daemon: bool,
}

/// The monotonic output-stream gate: it hands out a sequence number for each
/// output chunk and in-band resize marker, held across the enqueue so the two
/// travel in one totally ordered stream.
#[derive(Default)]
struct OutputGate {
    next_seq: u64,
}

/// Which client's size the PTY should take, and the debounce bookkeeping.
#[derive(Default)]
struct Sizing {
    /// The last client to send input; the PTY follows its viewport.
    active: Option<u64>,
    /// Each connected client's last reported viewport.
    per_client: HashMap<u64, (u16, u16)>,
    /// The size the debouncer should settle on, if different from `applied`.
    target: Option<(u16, u16)>,
    /// Bumped on every resize request so the debouncer can tell a burst from a
    /// settled value.
    generation: u64,
    /// The size currently applied to the PTY.
    applied: (u16, u16),
    /// Set on teardown so the debounce thread exits.
    closed: bool,
}

/// The clients showing this session and the colors each draws it in, in the
/// order they came. The first one's are the session's.
///
/// One program has one set of colors, and two clients can disagree (the
/// desktop app in light beside a TUI in dark). Following whichever client was
/// typed in or focused last would repaint the program each time the user moved
/// between them, so the one that came first keeps it until it leaves; then the
/// next takes over. When the last one leaves its colors stay, so reopening the
/// same window changes nothing.
#[derive(Default)]
struct Viewers(Vec<(u64, ClientColors)>);

impl Viewers {
    fn report(&mut self, client_id: u64, colors: ClientColors) {
        match self.0.iter_mut().find(|(id, _)| *id == client_id) {
            Some((_, shown)) => *shown = colors,
            None => self.0.push((client_id, colors)),
        }
    }

    fn leave(&mut self, client_id: u64) {
        self.0.retain(|(id, _)| *id != client_id);
    }

    /// The colors the program should be told, `None` with nobody watching.
    fn colors(&self) -> Option<ClientColors> {
        self.0.first().map(|(_, colors)| *colors)
    }
}

/// What the color notifier thread waits on ([`spawn_color_notifier`]).
#[derive(Default)]
struct ColorNews {
    /// The colors changed since the notifier last looked. A flag, not a queue:
    /// it reads the latest ones when it gets to write.
    changed: bool,
    /// Set on teardown so the notifier exits.
    closed: bool,
}

/// State shared between the PTY reader thread, the resize debouncer, the color
/// notifier, the keepalive timer, and the per-client threads.
pub struct Shared {
    /// The authoritative emulator (cursor source for query replies, text source
    /// for snapshots / `final.txt`, and the title/mode source for `info`).
    pub emu: Mutex<Emulator>,
    /// Default colors answered to OSC 10/11 queries (the launch's until a
    /// client reports its own).
    pub colors: ColorState,
    /// Whose colors those are.
    viewers: Mutex<Viewers>,
    /// Whether the child may have a color change to hear about.
    color_news: Mutex<ColorNews>,
    /// Wakes the color notifier.
    color_news_cv: Condvar,
    /// Active kitty keyboard flags (tracked by the responder).
    pub kitty: KittyFlags,
    /// Recent raw output bytes.
    pub ring: Mutex<RawRing>,
    /// The output-stream gate (sequence numbers; ordered broadcast).
    output: Mutex<OutputGate>,
    /// Size arbitration + debounce state.
    sizing: Mutex<Sizing>,
    /// Wakes the resize debouncer.
    sizing_cv: Condvar,
    /// The session's metadata (`meta.json`), mutable via `set-meta`.
    pub meta: Mutex<Meta>,
    /// Where `meta.json` and friends live.
    paths: SessionPaths,
    /// The PTY master, kept for `resize`. Always `Some` on Unix; on Windows the
    /// teardown takes it to close the pseudoconsole (see `close_pty_and_drain`).
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    /// The child's stdin (PTY master write side). Responder replies and client
    /// input/paste both go here; the mutex keeps each write whole (input
    /// arbitration).
    writer: Mutex<Box<dyn Write + Send>>,
    /// The child's process group id, for group kill. On Windows, the child's
    /// pid: the root of the process tree a group kill terminates.
    child_pgid: i32,
    /// Terminates the child itself through its process handle, which (unlike a
    /// pid) can't be recycled. Windows only: the tree kill by pid there can miss
    /// a child that is mid-exit, and the handle never does.
    #[cfg(windows)]
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    /// What answers the `cwd` request: the last local OSC 7, the foreground
    /// process's cwd, the spawn cwd.
    pub live_dir: crate::cwd::LiveDir,
    /// The Job Object holding the child and everything it starts (Windows):
    /// what a group kill terminates, and kill-on-close, so the tree also goes
    /// if this session dies. `None` only if the job couldn't be made or
    /// joined; the group kill then falls back to `taskkill /T`.
    #[cfg(windows)]
    job: Option<platform::ProcessJob>,
    /// Connected clients the reader broadcasts output to.
    pub clients: ClientRegistry,
    /// Clipboard requests on their way to the client that controls the pane.
    pub clipboard: crate::clipboard::Desk,
    /// The opt-in PTY capture (see [`crate::capture`]).
    pub capture: crate::capture::Capture,
    /// Keeps a resize from costing the child its next key (Windows).
    #[cfg(windows)]
    resize_spacer: crate::resize_spacer::ResizeSpacer,
}

impl Shared {
    /// Write raw bytes to the child (responder replies, client input, paste).
    /// Each call is whole and ordered relative to others (input arbitration).
    pub fn write_to_child(&self, bytes: &[u8]) {
        self.write_locked(&mut *self.writer.lock().unwrap(), bytes);
    }

    fn write_locked(&self, w: &mut (dyn Write + Send), bytes: &[u8]) {
        // One write with the input, so no resize can land between the two.
        // (An empty input types nothing: it only claims the size.)
        #[cfg(windows)]
        let spaced = match bytes {
            [] => Vec::new(),
            _ => [self.resize_spacer.before_input(), bytes].concat(),
        };
        #[cfg(windows)]
        let bytes = &spaced[..];
        // Under the writer lock, so the capture has inputs in the order the
        // child got them.
        self.capture.record(crate::capture::kind::INPUT, bytes);
        let _ = w.write_all(bytes);
        let _ = w.flush();
    }

    /// Record the colors a client draws this session in, and answer color
    /// queries with them if it is the one the session follows ([`Viewers`]).
    pub fn report_colors(&self, client_id: u64, colors: ClientColors) {
        self.update_viewers(|v| v.report(client_id, colors));
    }

    /// Forget a client's colors: it stopped showing the session.
    fn forget_colors(&self, client_id: u64) {
        self.update_viewers(|v| v.leave(client_id));
    }

    /// Change who is watching. If that changed the session's colors, wake the
    /// notifier to tell the child.
    ///
    /// This runs on a client's own thread, so it never waits for the child's
    /// writer: a child that stopped reading can hold that forever, and the
    /// client's next frames (its attach, a kill) must still be handled.
    fn update_viewers(&self, change: impl FnOnce(&mut Viewers)) {
        let changed = {
            let mut viewers = self.viewers.lock().unwrap();
            change(&mut viewers);
            viewers.colors().is_some_and(|colors| self.colors.set(colors))
        };
        if changed {
            self.color_news.lock().unwrap().changed = true;
            self.color_news_cv.notify_one();
        }
    }

    /// Tell the child its colors changed, if they did and it asked to hear
    /// (mode 2031). Waits for the child's writer, and reads the colors only
    /// once it has it, so what is written is never out of date.
    fn notify_colors(&self) {
        let mut w = self.writer.lock().unwrap();
        if let Some(report) = self.colors.take_notification() {
            self.write_locked(&mut *w, &report);
        }
    }

    /// Deliver `text` as a paste, wrapping it in bracketed-paste markers when the
    /// program enabled that mode, and writing it whole against other input.
    pub fn paste(&self, text: &str) {
        let bracketed = self.emu.lock().unwrap().bracketed_paste_active();
        let mut bytes = Vec::with_capacity(text.len() + 12);
        if bracketed {
            bytes.extend_from_slice(b"\x1b[200~");
        }
        bytes.extend_from_slice(text.as_bytes());
        if bracketed {
            bytes.extend_from_slice(b"\x1b[201~");
        }
        self.write_to_child(&bytes);
    }

    /// Render the screen (optionally with `history_lines` of scrollback) to text.
    pub fn snapshot_text(&self, history_lines: Option<u32>) -> String {
        let emu = self.emu.lock().unwrap();
        match history_lines {
            Some(n) => emu.screen_with_history(n as usize),
            None => emu.visible_text(),
        }
    }

    /// The [`InfoData`](shelbi_proto::InfoData) reply for an `info` request.
    pub fn info_data(&self) -> shelbi_proto::InfoData {
        info_data(self)
    }

    /// The [`CwdData`](shelbi_proto::CwdData) reply for a `cwd` request: where
    /// the program is now, not where it was spawned.
    pub fn cwd_data(&self) -> shelbi_proto::CwdData {
        self.live_dir.current()
    }

    /// Whether the session is winding down.
    pub(crate) fn is_closed(&self) -> bool {
        self.sizing.lock().unwrap().closed
    }

    /// Update `meta.json`: set `name` and/or `task` (`Some("")` clears the task),
    /// leaving a `None` field unchanged. Best-effort write — a failure is logged
    /// and does not take down the session.
    pub fn set_meta(&self, name: Option<String>, task: Option<String>) {
        let json = {
            let mut meta = self.meta.lock().unwrap();
            if let Some(name) = name {
                meta.name = name;
            }
            if let Some(task) = task {
                meta.task = if task.is_empty() { None } else { Some(task) };
            }
            meta.to_json()
        };
        if let Ok(json) = json {
            let _ = std::fs::write(self.paths.meta(), json);
        }
    }

    /// Subscribe a client to the output stream, gaplessly: under the output gate
    /// (held across the emulator read, so no output slips between the replay and
    /// the subscription — see the lock-order note on [`Shared::emit_and_feed`])
    /// send the initial attach [`Resync`](shelbi_proto::Resync) — a full replay
    /// of the emulator's state — then mark it attached. Live output then resumes
    /// at exactly `seq`, with no gap or duplicate.
    pub fn attach(&self, ch: &Arc<crate::transport::ClientChannel>) {
        let gate = self.output.lock().unwrap();
        if ch.wants_resync() {
            let seq = gate.next_seq;
            let replay = self.emu.lock().unwrap().replay();
            self.capture.record(crate::capture::kind::ATTACH, &replay);
            if let Ok(bytes) = ExtFrame::Resync(shelbi_proto::Resync { seq, replay }).encode() {
                ch.enqueue_priority(&bytes);
            }
        }
        ch.mark_attached(true);
        drop(gate);
        ch.want_foreground_told();
    }

    /// Unsubscribe a client from the output stream, dropping its queued output.
    pub fn detach(&self, ch: &Arc<crate::transport::ClientChannel>) {
        ch.mark_attached(false);
        ch.clear();
        self.forget_colors(ch.id);
        self.clipboard.left(&self.clients, ch.id);
    }

    /// Whether process `pid` runs in this pane.
    pub(crate) fn runs_here(&self, pid: Option<i32>) -> bool {
        crate::procinfo::runs_under(pid, self.child_pgid)
    }

    /// Record a client sending input: it becomes the active (sizing) client, and
    /// the PTY is asked to follow its viewport.
    pub fn on_input(&self, client_id: u64) {
        let mut st = self.sizing.lock().unwrap();
        if st.active != Some(client_id) {
            st.active = Some(client_id);
            if let Some(&size) = st.per_client.get(&client_id) {
                self.request_resize(&mut st, size);
            }
        }
    }

    /// Record a client's reported viewport. If it is (or becomes, when none is)
    /// the active client, the PTY is asked to follow it.
    pub fn on_resize(&self, client_id: u64, cols: u16, rows: u16) {
        let mut st = self.sizing.lock().unwrap();
        st.per_client.insert(client_id, (cols, rows));
        if st.active.is_none() || st.active == Some(client_id) {
            self.request_resize(&mut st, (cols, rows));
        }
    }

    /// Request that the PTY settle on `size`, waking the debouncer. A no-op if
    /// it already matches the applied size.
    fn request_resize(&self, st: &mut Sizing, size: (u16, u16)) {
        if st.applied == size && st.target.is_none() {
            return;
        }
        st.target = Some(size);
        st.generation += 1;
        // From here, not from when it is applied: conhost can still be reading
        // a key typed just before the resize when the resize reaches it.
        #[cfg(windows)]
        self.resize_spacer.resized();
        self.sizing_cv.notify_one();
    }

    /// Forget a disconnected client's colors and sizing state.
    pub fn forget_client(&self, client_id: u64) {
        self.forget_colors(client_id);
        self.clipboard.left(&self.clients, client_id);
        let mut st = self.sizing.lock().unwrap();
        st.per_client.remove(&client_id);
        if st.active == Some(client_id) {
            st.active = None;
        }
    }

    /// Resize the PTY and emulator, then announce the new size: an in-band
    /// [`Resized`] marker in the output stream (sequenced, so client emulators
    /// reflow at the same point) and an out-of-band `event-resized`.
    fn apply_resize(&self, cols: u16, rows: u16) {
        if let Ok(master) = self.master.lock() {
            if let Some(master) = master.as_ref() {
                let _ = master.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
        }
        #[cfg(windows)]
        self.resize_spacer.resized();
        // Resize the emulator and emit the in-band marker under the output gate
        // (lock order gate -> emu, as in `emit_and_feed`), so the emulator
        // reflows at exactly the `seq` the marker carries and output/resize stay
        // totally ordered.
        {
            let mut gate = self.output.lock().unwrap();
            self.emu.lock().unwrap().resize(cols, rows);
            self.capture.record(
                crate::capture::kind::RESIZE,
                format!("{cols} {rows}").as_bytes(),
            );
            let seq = gate.next_seq;
            gate.next_seq += 1;
            if self.clients.has_attached() {
                if let Ok(bytes) = ExtFrame::Resized(Resized { seq, cols, rows }).encode() {
                    self.clients.enqueue_inband_resized(&bytes);
                }
            }
        }
        // Out-of-band event.
        self.clients.push_event_resized(cols, rows);
    }

    /// Feed one rest-aligned chunk of PTY output into the emulator and emit it as
    /// one sequenced [`Output`] frame, **atomically under the output gate** (held
    /// across the emulator feed). Returns the post-feed cursor (for the
    /// [`responder`](crate::responder)) and the UI events the chunk produced.
    ///
    /// The gate is held across the feed so that [`Shared::attach`] and
    /// [`Shared::resync_base`], which read `(replay, next_seq)` under the same
    /// gate, always observe an emulator reflecting exactly the frames already
    /// emitted — the invariant that makes the replay/live boundary gapless and
    /// duplicate-free. The reader only ever feeds rest-aligned chunks (see
    /// [`crate::output_split`]), so a frame edge never lands inside a sequence
    /// and the emulator's state matches the frame boundaries exactly.
    ///
    /// Lock order is **gate before emu**, shared with `attach`, `resync_base`,
    /// and `apply_resize`; nothing acquires them in the opposite order, so there
    /// is no deadlock.
    fn emit_and_feed(&self, data: &[u8]) -> ((u16, u16), Vec<EmuEvent>) {
        let mut gate = self.output.lock().unwrap();
        let seq = gate.next_seq;
        gate.next_seq += 1;
        let result = {
            let mut emu = self.emu.lock().unwrap();
            // Record before feeding: a capture switched on just now first
            // records the state this chunk applies to.
            if self.capture.is_on() {
                if self.capture.needs_state() {
                    let (cols, rows) = emu.size();
                    self.capture.state(cols, rows, &emu.replay());
                }
                self.capture.output(data);
            }
            emu.feed(data);
            (emu.cursor_1based(), emu.drain_events())
        };
        if self.clients.has_attached() {
            if let Ok(bytes) = Frame::Output(Output {
                seq,
                data: data.to_vec(),
            })
            .encode()
            {
                self.clients.enqueue_output(&bytes);
            }
        }
        result
    }

    /// The `(resume_seq, replay)` a backpressure [`Resync`](shelbi_proto::Resync)
    /// recovers a dropped client with: the sequence the next output will carry,
    /// plus a full replay of the emulator's current state. Read under the output
    /// gate held across the emulator read (lock order **gate before emu**, as in
    /// [`Shared::emit_and_feed`]), so the replay reflects exactly the frames with
    /// `seq < resume_seq` and live output resumes with no gap or duplicate.
    pub fn resync_base(&self) -> (u64, Vec<u8>) {
        let gate = self.output.lock().unwrap();
        let seq = gate.next_seq;
        let replay = self.emu.lock().unwrap().replay();
        self.capture.record(crate::capture::kind::ATTACH, &replay);
        drop(gate);
        (seq, replay)
    }

    /// Signal the child's whole process group (default SIGTERM).
    ///
    /// Only ever signals the child's **own** group. `portable-pty` `setsid`s the
    /// child into a fresh session, so its pgid equals its pid and differs from
    /// ours; we refuse pgid 0/1 (every process / init) and our own group so a
    /// failed-to-detach child can never take the session — or a test harness —
    /// down with it.
    ///
    /// Windows has no process groups or signals: any signal but 0 terminates
    /// the child's Job Object, which holds every process it started, then the
    /// child itself through its handle.
    pub fn kill_child_group(&self, signal: Option<i32>) {
        let sig = signal.unwrap_or(signal::SIGTERM);
        if self.child_pgid <= 1 {
            return;
        }
        #[cfg(unix)]
        {
            let own_pgid = unsafe { libc::getpgid(0) };
            if self.child_pgid == own_pgid {
                return;
            }
            unsafe {
                libc::killpg(self.child_pgid, sig);
            }
        }
        #[cfg(windows)]
        {
            if sig == 0 || self.child_pgid as u32 == std::process::id() {
                return;
            }
            match &self.job {
                Some(job) => {
                    let _ = job.terminate();
                }
                // Tree first: taskkill finds descendants through their parent,
                // so it must run while the child is still alive.
                None => {
                    let _ = platform::signal_group(self.child_pgid as u32, sig);
                }
            }
            if let Ok(mut killer) = self.killer.lock() {
                let _ = killer.kill();
            }
        }
    }
}

/// Run the session to completion. Returns when the child has exited (or a
/// terminating signal was received) and `exit.json` / `final.txt` are written.
pub fn run(args: RunArgs) -> Result<()> {
    // Give this session the descriptor headroom launchd's 256 soft limit denies
    // it: a session fans out a descriptor per client connection, per serving
    // thread, and per throwaway probe, and hitting the cap turns `accept` into a
    // stream of `EMFILE` that strands the listener as a zombie supervision then
    // relaunches in a loop (`rt-review-slot-relaunch-loop`). Best-effort — a
    // too-low limit only degrades gracefully (the accept loop backs off).
    match shelbi_core::raise_file_limit() {
        Ok((prev, new)) if new > prev => {
            eprintln!("shelbi session: raised open-file soft limit {prev} -> {new}");
        }
        Ok(_) => {}
        Err(e) => eprintln!("shelbi session: could not raise open-file limit: {e}"),
    }

    let paths = SessionPaths::resolve(&args.id)?;
    paths.check_socket_fits()?;
    std::fs::create_dir_all(&paths.dir)
        .with_context(|| format!("creating session dir {}", paths.dir.display()))?;

    // Hold the lifetime lock for as long as this function runs. Dropping it (on
    // any return path, including a panic unwinding to the caller) marks the
    // session dead.
    let _lock = SessionLock::acquire(&paths.lock())?;

    let meta = Meta {
        pane: args.pane.clone(),
        id: args.id.clone(),
        name: args.name.clone(),
        argv: args.child_argv.clone(),
        cwd: args.cwd.clone(),
        task: args.task.clone(),
        launched_at: chrono::Utc::now().to_rfc3339(),
        protocol_version: shelbi_proto::PROTOCOL_VERSION,
        // Our own pid, so a supervisor can terminate us out of band if we ever
        // become an "alive but not listening" zombie (socket refusing connects,
        // so the usual over-the-socket kill can't reach us).
        pid: std::process::id(),
    };
    write_meta(&paths, &meta)?;

    install_signal_handlers();

    // Watch the hub daemon: with the service units retired, an open project's
    // sessions are what bring a crashed daemon back (see `daemon_watchdog`).
    // In-process tests opt out (`manage_daemon: false`): the watchdog's
    // long-lived env reads would race their per-test `$SHELBI_HOME` mutation.
    if args.manage_daemon {
        crate::daemon_watchdog::spawn(&args.name);
    }

    // --- PTY + child -----------------------------------------------------
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows: args.rows,
            cols: args.cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| anyhow::anyhow!("openpty failed: {e}"))?;

    let mut cmd = CommandBuilder::new(&args.child_argv[0]);
    cmd.args(&args.child_argv[1..]);
    cmd.cwd(&args.cwd);
    // Explicit environment: never inherit the launcher's. The scrubbed login
    // environment with Shelbi's own TERM variables.
    cmd.env_clear();
    for (k, v) in shelbi_core::session_child_env() {
        cmd.env(k, v);
    }
    // The spawner's own variables go on top (a pane's `SHELBI_PANE`, ...).
    for (k, v) in &args.env {
        cmd.env(k, v);
    }
    // Where `shelbi clipboard` finds the pane it runs in.
    cmd.env(shelbi_core::SESSION_SOCK_VAR, paths.sock());
    // Windows: name this process as the parent a detached spawn from inside
    // the child's job is created under, so a session or hub daemon an agent
    // starts outlives this one (see `platform::spawn_detached`).
    #[cfg(windows)]
    if let Some(value) = platform::session_parent_value() {
        cmd.env(platform::SESSION_PARENT_ENV, value);
    }

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| anyhow::anyhow!("spawning child failed: {e}"))?;
    // Into its job before it can start anything of its own (see
    // `platform::ProcessJob`). The job lives in this session, not the client
    // that launched it.
    #[cfg(windows)]
    let job = child_job(&*child);
    // Our copy of the slave is no longer needed; drop it so the PTY collapses
    // cleanly when the child exits.
    drop(pair.slave);

    let child_pid = child.process_id().unwrap_or(0) as i32;
    // portable-pty puts the child in its own session (setsid), so pgid == pid.
    #[cfg(unix)]
    let child_pgid = if child_pid > 0 {
        unsafe { libc::getpgid(child_pid) }
    } else {
        -1
    };
    // No groups on Windows: the child's pid roots the tree a group kill reaps.
    #[cfg(windows)]
    let child_pgid = if child_pid > 0 { child_pid } else { -1 };

    // The master's descriptor, for `tcgetpgrp` when answering `cwd`. It stays
    // open for as long as `Shared` owns the master.
    // A ConPTY has no descriptor (and no foreground group) to ask.
    #[cfg(unix)]
    let master_fd = pair.master.as_raw_fd().unwrap_or(-1);
    #[cfg(windows)]
    let master_fd = -1;

    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| anyhow::anyhow!("cloning PTY reader failed: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| anyhow::anyhow!("taking PTY writer failed: {e}"))?;

    // Which ConPTY the session loaded (Windows), for the capture header.
    #[cfg(windows)]
    let conpty = crate::conhost::conpty_in_use();
    #[cfg(not(windows))]
    let conpty = String::from("none");
    let capture = crate::capture::Capture::for_session(
        &paths.dir,
        &args.id,
        serde_json::json!({
            "session": args.name,
            "id": args.id,
            "pid": std::process::id(),
            "child_pid": child_pid,
            "argv": args.child_argv,
            "cols": args.cols,
            "rows": args.rows,
            "conpty": conpty,
            "os": std::env::consts::OS,
            "version": env!("CARGO_PKG_VERSION"),
        }),
    );

    let shared = Arc::new(Shared {
        emu: Mutex::new(Emulator::new(args.cols, args.rows)),
        colors: args.colors.map(ColorState::new).unwrap_or_default(),
        viewers: Mutex::default(),
        color_news: Mutex::default(),
        color_news_cv: Condvar::new(),
        kitty: KittyFlags::default(),
        ring: Mutex::new(RawRing::default()),
        output: Mutex::new(OutputGate::default()),
        sizing: Mutex::new(Sizing {
            applied: (args.cols, args.rows),
            ..Sizing::default()
        }),
        sizing_cv: Condvar::new(),
        meta: Mutex::new(meta),
        paths: paths.clone(),
        master: Mutex::new(Some(pair.master)),
        writer: Mutex::new(writer),
        child_pgid,
        #[cfg(windows)]
        killer: Mutex::new(child.clone_killer()),
        live_dir: crate::cwd::LiveDir::new(master_fd, child_pid, args.cwd.clone()),
        #[cfg(windows)]
        job,
        clients: ClientRegistry::default(),
        clipboard: Default::default(),
        capture,
        #[cfg(windows)]
        resize_spacer: Default::default(),
    });

    // Optional raw output log (owned by the reader thread).
    let raw_log = if args.raw_output_log {
        RawLog::enabled(&paths.raw_log()).with_context(|| "enabling raw output log")?
    } else {
        RawLog::disabled()
    };

    // --- background threads ---------------------------------------------
    let reader_thread = spawn_reader_thread(shared.clone(), reader, raw_log);
    spawn_resize_debouncer(shared.clone());
    spawn_color_notifier(shared.clone());
    crate::foreground::spawn_watcher(shared.clone());
    spawn_keepalive_thread(shared.clone());
    spawn_capture_thread(shared.clone(), child_pid);

    // --- socket server ---------------------------------------------------
    let sock_path = paths.sock();
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)
        .with_context(|| format!("binding session socket {}", sock_path.display()))?;
    spawn_accept_thread(shared.clone(), listener);

    // --- wait for the child ----------------------------------------------
    let exit = wait_for_child(&mut *child, &shared);

    // --- teardown --------------------------------------------------------
    // Reap the whole group in case the child left anything behind.
    shared.kill_child_group(Some(signal::SIGTERM));

    // Mark the session as exiting on disk *before* anyone hears `exited`: from
    // here until `exit.json` lands (after the flush grace and `final.txt`) the
    // lock is still held and the socket still accepts, so without the marker a
    // client reattaching across a relaunch could pick this dying session over
    // its replacement, be dropped a moment later, and count a second death
    // (`client-connect-skips-exited-sessions`). Best-effort: a failed write
    // only reopens that narrow window.
    let _ = std::fs::write(paths.exiting(), b"");

    // A ConPTY keeps its output pipe open after the child exits, and may still
    // hold the child's last output, until the pseudoconsole is closed. Close it
    // and let the reader drain to EOF, so clients see all output before
    // `exited` and `final.txt` has it. (On Unix the PTY hits EOF on its own.)
    #[cfg(windows)]
    close_pty_and_drain(&shared, reader_thread);
    #[cfg(unix)]
    drop(reader_thread);

    // Push the frozen-core `exited` event, then give writers a moment to flush.
    shared.clients.broadcast_exited(shelbi_proto::Exited {
        code: exit.code,
        signal: exit.signal,
        reason: exit.reason.clone(),
    });
    thread::sleep(EXIT_FLUSH_GRACE);

    // Stop the debouncer and the color notifier, and wind down client writers.
    {
        let mut st = shared.sizing.lock().unwrap();
        st.closed = true;
        shared.sizing_cv.notify_all();
    }
    shared.color_news.lock().unwrap().closed = true;
    shared.color_news_cv.notify_all();
    shared.clients.close_all();

    write_final(&paths, &shared);
    write_exit(&paths, &exit)?;
    let _ = std::fs::remove_file(&sock_path);
    Ok(())
}

/// The outcome of waiting for the child.
struct ChildExit {
    code: Option<i32>,
    signal: Option<i32>,
    reason: Option<String>,
    sender_pid: Option<i32>,
    sender: Option<String>,
}

/// Why the session host itself shut down (as opposed to its child exiting): the
/// signal it received and who sent it, or an internal request from a dead
/// listener (no signal).
#[derive(Debug, Clone, PartialEq, Eq)]
struct TerminateCause {
    signal: Option<i32>,
    sender_pid: Option<i32>,
    sender: Option<String>,
}

impl TerminateCause {
    /// Read what the signal handler recorded and resolve the sender's command.
    fn observe() -> Self {
        let signal = match TERM_SIGNAL.load(Ordering::SeqCst) {
            0 => None,
            s => Some(s),
        };
        let sender_pid = match TERM_SENDER.load(Ordering::SeqCst) {
            p if p > 0 => Some(p),
            _ => None,
        };
        let sender = sender_pid.and_then(crate::procinfo::process_command);
        Self {
            signal,
            sender_pid,
            sender,
        }
    }

    fn reason(&self) -> String {
        let Some(sig) = self.signal else {
            return "session listener failed; shutting down".to_string();
        };
        let mut reason = format!("session received {}", signal_name(sig));
        match (self.sender_pid, &self.sender) {
            (Some(pid), Some(cmd)) => reason.push_str(&format!(" from pid {pid} ({cmd})")),
            (Some(pid), None) => reason.push_str(&format!(" from pid {pid}")),
            _ => {}
        }
        reason
    }

    fn into_exit(self) -> ChildExit {
        ChildExit {
            code: None,
            signal: self.signal,
            reason: Some(self.reason()),
            sender_pid: self.sender_pid,
            sender: self.sender,
        }
    }
}

/// A readable name for the signals a session host handles; the number otherwise.
fn signal_name(sig: i32) -> String {
    match sig {
        signal::SIGTERM => "SIGTERM".to_string(),
        signal::SIGHUP => "SIGHUP".to_string(),
        other => format!("signal {other}"),
    }
}

/// A new Job Object with `child` in it, or `None` (logged) when either step
/// fails, leaving the group kill to `taskkill /T`.
#[cfg(windows)]
fn child_job(child: &(dyn portable_pty::Child + Send + Sync)) -> Option<platform::ProcessJob> {
    let handle = child.as_raw_handle()?;
    let job = platform::ProcessJob::new().and_then(|job| job.assign(handle).map(|()| job));
    match job {
        Ok(job) => Some(job),
        Err(e) => {
            eprintln!("shelbi session: child not in a job object ({e}); a group kill falls back to taskkill");
            None
        }
    }
}

fn wait_for_child(
    child: &mut (dyn portable_pty::Child + Send + Sync),
    shared: &Arc<Shared>,
) -> ChildExit {
    loop {
        if TERMINATE.load(Ordering::SeqCst) {
            // Resolve the sender before the 100ms grace below: a short-lived
            // sender (`kill`, `pkill`) is gone soon after it signals.
            let cause = TerminateCause::observe();
            shared.kill_child_group(Some(signal::SIGTERM));
            thread::sleep(Duration::from_millis(100));
            shared.kill_child_group(Some(signal::SIGKILL));
            let _ = child.wait();
            return cause.into_exit();
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return ChildExit {
                    code: Some(status.exit_code() as i32),
                    signal: None,
                    reason: None,
                    sender_pid: None,
                    sender: None,
                };
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                return ChildExit {
                    code: None,
                    signal: None,
                    reason: Some(format!("error waiting for child: {e}")),
                    sender_pid: None,
                    sender: None,
                };
            }
        }
    }
}

/// Read the PTY master forever: split the stream at parser-rest boundaries, feed
/// the emulator, answer queries, surface title/bell events, retain bytes,
/// optionally log, and emit sequenced output. Runs until the PTY closes (child
/// exit), after which the thread ends.
fn spawn_reader_thread(
    shared: Arc<Shared>,
    mut reader: Box<dyn Read + Send>,
    mut raw_log: RawLog,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut responder = Responder::new(shared.kitty.clone(), shared.colors.clone());
        // Split the live stream only where the parser is at rest, so every
        // output frame edge (and the replay/live split a client resumes at)
        // falls at Ground, never inside a sequence or a UTF-8 char.
        let mut splitter = crate::output_split::RestSplitter::new();
        // Before anything keeps, logs or forwards the output.
        let mut osc52 = crate::clipboard::Osc52Filter::default();
        let mut found = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let piece = splitter.push(&osc52.push(&chunk[..n], &mut found));
            if !piece.is_empty() {
                process_output(&shared, &mut responder, &mut raw_log, &piece);
            }
            for found in found.drain(..) {
                if let crate::clipboard::Osc52::Query(names) = &found {
                    shared.write_to_child(&crate::clipboard::empty_answer(names));
                }
                shared.clipboard.ask(&shared.clients, None, crate::clipboard::osc52_op(found));
            }
        }
        // EOF: release any held trailing partial so no bytes are dropped (the
        // child is gone, nothing more can complete the sequence).
        let mut tail = splitter.push(osc52.flush());
        tail.extend(splitter.flush());
        if !tail.is_empty() {
            process_output(&shared, &mut responder, &mut raw_log, &tail);
        }
    })
}

/// How long teardown waits for a closing ConPTY to flush and the reader to hit
/// EOF. Bounded so a wedged conhost can't keep the session from exiting.
#[cfg(windows)]
const PTY_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Close the pseudoconsole and wait (bounded) for the reader to drain it.
///
/// Closing a ConPTY makes conhost flush what it still holds and close the
/// output pipe; only then does the reader see EOF. The close runs on its own
/// thread because `ClosePseudoConsole` can block until conhost exits.
#[cfg(windows)]
fn close_pty_and_drain(shared: &Arc<Shared>, reader: thread::JoinHandle<()>) {
    let master = shared.master.lock().ok().and_then(|mut m| m.take());
    thread::spawn(move || drop(master));
    let deadline = std::time::Instant::now() + PTY_DRAIN_TIMEOUT;
    while !reader.is_finished() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
}

/// Process one rest-aligned chunk of child output: emit it as a sequenced frame
/// while feeding the emulator (atomically, so a concurrent attach/resync stays
/// gapless), answer any terminal queries it contains, surface title/bell, and
/// retain/log the bytes.
fn process_output(
    shared: &Arc<Shared>,
    responder: &mut Responder,
    raw_log: &mut RawLog,
    data: &[u8],
) {
    #[cfg(windows)]
    shared.resize_spacer.output(data);

    // Feed the emulator and emit the output frame atomically under the output
    // gate; the returned cursor is current, so the responder's replies are too.
    let (cursor, events) = shared.emit_and_feed(data);

    let answers = responder.scan(data, &FixedCursor(cursor.0, cursor.1));
    for answer in answers {
        shared.write_to_child(&answer.reply);
    }
    if let Some(dir) = responder.take_reported_dir() {
        shared.live_dir.report(dir);
    }

    // Surface title/bell as pushed events.
    for event in events {
        match event {
            EmuEvent::Title(title) => shared.clients.push_event_title(&title),
            EmuEvent::Bell => shared.clients.push_event_bell(),
        }
    }

    // Retain recent bytes and (optionally) log the raw stream.
    shared.ring.lock().unwrap().push(data);
    raw_log.write(data);
}

/// Apply the most-recently-active client's size to the PTY, debounced so a burst
/// of resizes settles into one child resize.
fn spawn_resize_debouncer(shared: Arc<Shared>) {
    thread::spawn(move || loop {
        let gen0 = {
            let mut st = shared.sizing.lock().unwrap();
            while st.target.is_none() && !st.closed {
                st = shared.sizing_cv.wait(st).unwrap();
            }
            if st.closed {
                return;
            }
            st.generation
        };

        thread::sleep(RESIZE_DEBOUNCE);

        let settled = {
            let mut st = shared.sizing.lock().unwrap();
            if st.closed {
                return;
            }
            if st.generation != gen0 {
                // A newer request arrived during the wait; re-debounce.
                continue;
            }
            match st.target.take() {
                Some(size) if size != st.applied => {
                    st.applied = size;
                    Some(size)
                }
                _ => None,
            }
        };

        if let Some((cols, rows)) = settled {
            shared.apply_resize(cols, rows);
        }
    });
}

/// Tell the child about color changes, from a thread of the session's own: the
/// write waits for as long as the child doesn't read, and no client may wait
/// with it. Changes that arrive meanwhile are one wake-up, told as the latest
/// colors, so nothing piles up behind a stuck child.
fn spawn_color_notifier(shared: Arc<Shared>) {
    thread::spawn(move || loop {
        {
            let mut news = shared.color_news.lock().unwrap();
            while !news.changed && !news.closed {
                news = shared.color_news_cv.wait(news).unwrap();
            }
            if news.closed {
                return;
            }
            // Cleared before the colors are read, so a change from here on
            // wakes this thread again.
            news.changed = false;
        }
        shared.notify_colors();
    });
}

/// Periodically ping connected clients so a dead connection is noticed.
fn spawn_keepalive_thread(shared: Arc<Shared>) {
    thread::spawn(move || loop {
        thread::sleep(KEEPALIVE_INTERVAL);
        if shared.sizing.lock().unwrap().closed {
            return;
        }
        shared.clients.send_keepalives();
    });
}

/// How often the capture thread looks at the capture (its switches are re-read
/// at most once a second regardless) and, on Windows, may check conhost.
const CAPTURE_TICK: Duration = Duration::from_millis(100);

/// Keep the [`capture`](crate::capture) in step with its on/off switches, so it
/// starts and stops even while the session is silent, and on Windows compare
/// conhost's screen with the emulator's while it records.
fn spawn_capture_thread(shared: Arc<Shared>, child_pid: i32) {
    thread::spawn(move || {
        #[cfg(windows)]
        let mut check = ConhostCheck::new(child_pid);
        #[cfg(not(windows))]
        let _ = child_pid;
        loop {
            thread::sleep(CAPTURE_TICK);
            if shared.sizing.lock().unwrap().closed {
                return;
            }
            if !shared.capture.refresh() {
                continue;
            }
            #[cfg(windows)]
            check.tick(&shared);
        }
    });
}

/// Output must have stopped this long before conhost's screen is read: conhost
/// paints what an app wrote within a frame (~16 ms) and the reader sees it at
/// once, so a quiet spell this long means conhost has sent all it has.
#[cfg(windows)]
const CONHOST_QUIET: Duration = Duration::from_millis(60);

/// After reading conhost's screen, wait this long for output again: anything
/// the app wrote while the helper ran gets painted (so output moves on) within
/// it, and the reading is then thrown away rather than compared.
#[cfg(windows)]
const CONHOST_SETTLE: Duration = Duration::from_millis(50);

/// The capture's conhost check (Windows): when the screen has settled, read
/// conhost's own screen buffer and compare it with the emulator's. A
/// difference is the glitch the capture is for (Shelbi's screen no longer
/// matches what ConPTY means it to be), recorded as a `d` record with both
/// screens, once per distinct difference.
#[cfg(windows)]
struct ConhostCheck {
    pid: u32,
    exe: Option<PathBuf>,
    enabled: bool,
    /// The output count at the last comparison: nothing to check until it
    /// moves.
    compared_at: u64,
    failures: u32,
    reported: Option<u64>,
    /// Whether a comparison has been made yet (the first is noted in the
    /// capture, so a capture without divergences shows the check ran).
    compared: bool,
}

#[cfg(windows)]
impl ConhostCheck {
    fn new(child_pid: i32) -> Self {
        let off = std::env::var(crate::capture::CHECK_ENV).is_ok_and(|v| v == "0");
        Self {
            pid: child_pid.max(0) as u32,
            exe: std::env::current_exe().ok(),
            enabled: !off && child_pid > 0,
            compared_at: 0,
            failures: 0,
            reported: None,
            compared: false,
        }
    }

    fn tick(&mut self, shared: &Shared) {
        use std::hash::{Hash, Hasher};
        let Some(exe) = self.exe.as_deref().filter(|_| self.enabled) else {
            return;
        };
        let (count, since) = shared.capture.output_activity();
        if count == self.compared_at || since.is_none_or(|d| d < CONHOST_QUIET) {
            return;
        }
        let conhost = match crate::conhost::probe(exe, self.pid) {
            Ok(screen) => screen,
            Err(e) => {
                self.failures += 1;
                if self.failures >= 3 {
                    self.enabled = false;
                    let note = format!("conhost check off: {e:#}");
                    shared
                        .capture
                        .record(crate::capture::kind::NOTE, note.as_bytes());
                }
                return;
            }
        };
        self.failures = 0;
        thread::sleep(CONHOST_SETTLE);
        let (emulator, wrap_pending) = {
            let emu = shared.emu.lock().unwrap();
            (emu.screen_grid(), emu.wrap_pending())
        };
        if shared.capture.output_activity().0 != count {
            return; // the screen moved on under the reading: try again later
        }
        self.compared_at = count;
        if !self.compared {
            self.compared = true;
            let note = format!(
                "conhost check running (helper {}, child pid {})",
                exe.display(),
                self.pid
            );
            shared
                .capture
                .record(crate::capture::kind::NOTE, note.as_bytes());
        }
        if conhost.rows.len() != emulator.rows.len() || conhost.agrees_with(&emulator) {
            self.reported = None;
            return;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (
            &conhost.rows,
            conhost.cursor,
            &emulator.rows,
            emulator.cursor,
        )
            .hash(&mut h);
        let key = h.finish();
        if self.reported == Some(key) {
            return;
        }
        self.reported = Some(key);
        let record = serde_json::json!({
            "conhost": conhost,
            "emulator": emulator,
            "emulator_wrap_pending": wrap_pending,
        });
        shared.capture.record(
            crate::capture::kind::DIVERGENCE,
            record.to_string().as_bytes(),
        );
    }
}

/// Backoff after an `accept()` that failed on resource exhaustion
/// (`EMFILE`/`ENFILE`), so the loop doesn't hot-spin while file descriptors free
/// up. Short enough that a client reconnecting in that window still lands.
const ACCEPT_RETRY_BACKOFF: Duration = Duration::from_millis(50);

/// Accept client connections, one serving thread each.
///
/// The accept loop must never quietly abandon the listener while the process
/// lives on: a session that stops accepting connections but keeps running is the
/// "alive but not listening" zombie — discovery still reports it live (its lock
/// is held), so every client keeps choosing it and none can attach, stranding
/// them on "Connecting…" forever. So a **transient** `accept()` error (a client
/// that aborted between connect and accept, an interrupted syscall, or a
/// momentary fd exhaustion) is logged and retried, never fatal. A **fatal** one
/// (the listener fd itself is unusable and can't recover) asks the main loop to
/// tear the whole session down, so the process *exits* and releases its lock —
/// discovery then correctly reports it dead and supervision relaunches it. Keep
/// the listener, or exit: never linger as a zombie.
fn spawn_accept_thread(shared: Arc<Shared>, listener: UnixListener) {
    thread::spawn(move || {
        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let shared = shared.clone();
                    thread::spawn(move || serve_client(stream, shared));
                }
                Err(e) if is_transient_accept_error(&e) => {
                    // The listener is still valid; keep serving. Back off only on
                    // resource exhaustion so the loop doesn't spin while fds free
                    // — and log it, rather than spinning silently, so a session
                    // walking into its descriptor cap is visible in the record
                    // instead of only showing up as the relaunch loop it causes
                    // (`rt-review-slot-relaunch-loop`).
                    if is_resource_exhaustion(&e) {
                        eprintln!(
                            "shelbi session: accept() hit the open-file limit ({e}); \
                             backing off {}ms (raise RLIMIT_NOFILE if this persists)",
                            ACCEPT_RETRY_BACKOFF.as_millis(),
                        );
                        thread::sleep(ACCEPT_RETRY_BACKOFF);
                    }
                    continue;
                }
                Err(_) => {
                    // The listener is unrecoverable. Rather than drop it and leave
                    // a zombie (process up, socket refusing), ask the main loop to
                    // shut the session down cleanly so it exits and is relaunched.
                    TERMINATE.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
    });
}

/// Whether an `accept()` error is transient — the listener is still valid and
/// the loop should keep serving. A connection aborted between connect and accept
/// (`ECONNABORTED`), an interrupted syscall (`EINTR`), a spurious `WouldBlock`,
/// or a momentary descriptor exhaustion (`EMFILE`/`ENFILE`) must never take the
/// listener down.
fn is_transient_accept_error(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    if matches!(e.kind(), Interrupted | ConnectionAborted | WouldBlock) {
        return true;
    }
    is_resource_exhaustion(e)
}

/// Whether an `accept()` error is file-descriptor exhaustion (`EMFILE` /
/// `ENFILE`) — transient (fds free up) but worth a brief backoff so the loop
/// doesn't hot-spin. These have no stable [`std::io::ErrorKind`], so match the
/// raw OS error.
fn is_resource_exhaustion(e: &std::io::Error) -> bool {
    // `WSAEMFILE` on Windows.
    platform::is_fd_exhaustion(e)
}

/// Windows has no SIGTERM/SIGHUP to catch: a session is stopped by a `Kill`
/// frame (which kills the child, and the session winds down from there) or by
/// being terminated outright, which no handler could observe.
#[cfg(windows)]
fn install_signal_handlers() {}

/// Route SIGTERM/SIGHUP to [`on_terminate`] as `SA_SIGINFO` handlers, so the
/// sender's pid is available to record.
#[cfg(unix)]
fn install_signal_handlers() {
    for sig in [libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: a zeroed `sigaction` is a valid starting value; we set the
        // handler, the flags, and an empty mask before installing it.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_terminate as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}

fn write_meta(paths: &SessionPaths, meta: &Meta) -> Result<()> {
    let json = meta.to_json().context("serializing meta.json")?;
    std::fs::write(paths.meta(), json)
        .with_context(|| format!("writing {}", paths.meta().display()))?;
    Ok(())
}

fn write_final(paths: &SessionPaths, shared: &Arc<Shared>) {
    let text = shared
        .emu
        .lock()
        .unwrap()
        .screen_with_history(FINAL_HISTORY_LINES);
    let _ = std::fs::write(paths.final_txt(), text);
}

fn write_exit(paths: &SessionPaths, exit: &ChildExit) -> Result<()> {
    let rec = ExitRecord {
        code: exit.code,
        signal: exit.signal,
        exited_at: chrono::Utc::now().to_rfc3339(),
        reason: exit.reason.clone(),
        sender_pid: exit.sender_pid,
        sender: exit.sender.clone(),
    };
    let json = rec.to_json().context("serializing exit.json")?;
    std::fs::write(paths.exit(), json)
        .with_context(|| format!("writing {}", paths.exit().display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_accept_errors_do_not_take_the_listener_down() {
        use std::io::{Error, ErrorKind};
        // A client that aborted between connect and accept, an interrupted
        // syscall, and a spurious would-block are all transient: keep serving.
        assert!(is_transient_accept_error(&Error::from(
            ErrorKind::ConnectionAborted
        )));
        assert!(is_transient_accept_error(&Error::from(ErrorKind::Interrupted)));
        assert!(is_transient_accept_error(&Error::from(ErrorKind::WouldBlock)));
        // Descriptor exhaustion is transient too — and flagged for a backoff.
        #[cfg(unix)]
        let exhaustion = [libc::EMFILE, libc::ENFILE];
        // WSAEMFILE: Winsock's "too many open sockets".
        #[cfg(windows)]
        let exhaustion = [10024];
        for code in exhaustion {
            let err = Error::from_raw_os_error(code);
            assert!(is_transient_accept_error(&err));
            assert!(is_resource_exhaustion(&err));
        }
    }

    #[test]
    fn a_fatal_accept_error_is_not_classified_transient() {
        use std::io::Error;
        // An unrecoverable listener error (e.g. the fd is no longer a socket):
        // not transient, so the loop exits the process instead of spinning or
        // silently abandoning the listener.
        #[cfg(unix)]
        let fatal = Error::from_raw_os_error(libc::ENOTSOCK);
        // WSAENOTSOCK.
        #[cfg(windows)]
        let fatal = Error::from_raw_os_error(10038);
        assert!(!is_transient_accept_error(&fatal));
        assert!(!is_resource_exhaustion(&fatal));
    }

    /// A child's stdin that takes nothing until it is let go, as a hung
    /// program's does once its input buffer is full.
    #[cfg(unix)]
    #[derive(Clone, Default)]
    struct StuckInput(Arc<(Mutex<StuckState>, Condvar)>);

    #[cfg(unix)]
    #[derive(Default)]
    struct StuckState {
        writing: bool,
        reads: bool,
        got: Vec<u8>,
    }

    #[cfg(unix)]
    impl StuckInput {
        fn wait_for(&self, what: &str, ready: impl Fn(&StuckState) -> bool) -> Vec<u8> {
            let (state, cv) = &*self.0;
            let (state, waited) = cv
                .wait_timeout_while(state.lock().unwrap(), WAIT, |s| !ready(s))
                .unwrap();
            assert!(!waited.timed_out(), "{what}; the child got {:?}", state.got);
            state.got.clone()
        }

        fn let_go(&self) {
            self.0 .0.lock().unwrap().reads = true;
            self.0 .1.notify_all();
        }
    }

    #[cfg(unix)]
    impl Write for StuckInput {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let (state, cv) = &*self.0;
            let mut state = state.lock().unwrap();
            state.writing = true;
            cv.notify_all();
            let mut state = cv.wait_while(state, |s| !s.reads).unwrap();
            state.got.extend_from_slice(bytes);
            cv.notify_all();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Generous: it only runs out when something is really stuck.
    #[cfg(unix)]
    const WAIT: Duration = Duration::from_secs(30);

    /// A session with mode 2031 on whose child doesn't read, with one write to
    /// it already blocked.
    #[cfg(unix)]
    fn stuck_session(dir: &std::path::Path) -> (Arc<Shared>, StuckInput) {
        let input = StuckInput::default();
        let meta = Meta {
            pane: None,
            id: "stuck".into(),
            name: "stuck".into(),
            argv: Vec::new(),
            cwd: dir.to_path_buf(),
            task: None,
            launched_at: String::new(),
            protocol_version: shelbi_proto::PROTOCOL_VERSION,
            pid: 0,
        };
        let shared = Arc::new(Shared {
            emu: Mutex::new(Emulator::new(80, 24)),
            colors: ColorState::default(),
            viewers: Mutex::default(),
            color_news: Mutex::default(),
            color_news_cv: Condvar::new(),
            kitty: KittyFlags::default(),
            ring: Mutex::default(),
            output: Mutex::default(),
            sizing: Mutex::default(),
            sizing_cv: Condvar::new(),
            meta: Mutex::new(meta),
            paths: SessionPaths::new(dir, "stuck"),
            master: Mutex::new(None),
            writer: Mutex::new(Box::new(input.clone())),
            child_pgid: -1,
            live_dir: crate::cwd::LiveDir::new(-1, 0, dir.to_path_buf()),
            clients: ClientRegistry::default(),
            clipboard: Default::default(),
            capture: crate::capture::Capture::disabled(),
        });
        spawn_color_notifier(shared.clone());
        Responder::new(shared.kitty.clone(), shared.colors.clone())
            .scan(b"\x1b[?2031h", &FixedCursor(1, 1));
        let typing = shared.clone();
        thread::spawn(move || typing.write_to_child(b"typed"));
        input.wait_for("the first write starts", |s| s.writing);
        (shared, input)
    }

    #[cfg(unix)]
    fn background(b: u8) -> ClientColors {
        let grey = |v| shelbi_proto::Rgb { r: v, g: v, b: v };
        ClientColors { foreground: grey(0x80), background: grey(b) }
    }

    #[test]
    #[cfg(unix)]
    fn a_client_that_leaves_while_the_child_is_stuck_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let (shared, input) = stuck_session(dir.path());

        let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        let (done, served) = std::sync::mpsc::channel();
        let serving = shared.clone();
        thread::spawn(move || {
            serve_client(server, serving);
            let _ = done.send(());
        });
        let hello = shelbi_proto::Hello {
            protocol_version: shelbi_proto::PROTOCOL_VERSION,
            colors: Some(background(0xff)),
            capabilities: Vec::new(),
        };
        let resize = shelbi_proto::Resize { cols: 100, rows: 30 };
        for frame in [Frame::Hello(hello), Frame::Resize(resize)] {
            client.write_all(&frame.encode().unwrap()).unwrap();
        }
        let deadline = std::time::Instant::now() + WAIT;
        while shared.sizing.lock().unwrap().per_client.is_empty() {
            assert!(std::time::Instant::now() < deadline, "its resize is handled");
            thread::sleep(Duration::from_millis(5));
        }
        // The client the size follows, as if it had typed.
        shared.on_input(0);

        drop(client);
        served.recv_timeout(WAIT).expect("the client's thread ends");
        let sizing = shared.sizing.lock().unwrap();
        assert_eq!(sizing.active, None, "its hold on the size is released");
        assert!(sizing.per_client.is_empty());
        drop(sizing);
        assert!(shared.viewers.lock().unwrap().0.is_empty(), "and its colors");
        input.let_go();
    }

    #[test]
    #[cfg(unix)]
    fn color_changes_behind_a_stuck_child_are_told_once_as_the_latest() {
        let dir = tempfile::tempdir().unwrap();
        let (shared, input) = stuck_session(dir.path());

        // On one thread, as a client's frames are: none of these waits.
        let (done, reported) = std::sync::mpsc::channel();
        let reporting = shared.clone();
        thread::spawn(move || {
            for b in [0xff, 0x10, 0xf0, 0x20, 0xe0] {
                reporting.report_colors(1, background(b));
            }
            let _ = done.send(());
        });
        reported.recv_timeout(WAIT).expect("a color report doesn't wait for the child");
        assert_eq!(shared.colors.get(), background(0xe0), "queries get the latest at once");

        input.let_go();
        input.wait_for("the child is told", |s| s.got.ends_with(b"n"));
        // The next change comes after it, so anything told twice would show.
        shared.report_colors(1, background(0x10));
        let got = input.wait_for("the child is told again", |s| s.got.ends_with(b";1n"));
        assert_eq!(
            String::from_utf8(got).unwrap(),
            "typed\x1b[?997;2n\x1b[?997;1n",
        );
    }
}
