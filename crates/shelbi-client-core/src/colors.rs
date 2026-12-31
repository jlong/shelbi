//! The colors this process draws sessions in, told to every session it shows.
//!
//! A program asks its terminal for the background to pick a light or dark
//! theme, and the session answers for the client showing it. So a client says
//! what it draws with: [`report`], at startup and whenever its theme or
//! appearance changes. Every [`Connection`](crate::Connection) that is
//! attached then tells its session, whether that session is on this machine
//! or across a relay, and one that attaches later says so as it does. Nothing
//! else in a client has to know which panes are open.
//!
//! Only a session that announced [`COLORS`](shelbi_proto::capability::COLORS)
//! is told; one started by an older Shelbi would drop the connection over a
//! frame it doesn't know, and keeps the colors it started with.
//!
//! [`report`] never blocks: a client calls it from its UI thread. A change is
//! sent once it has held still for [`SETTLE`], so dragging through a list of
//! themes doesn't repaint every agent at each step, and each session is
//! written to on its own thread, so one behind a stalled link delays no other.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::Duration;

use shelbi_proto::{ClientColors, ExtFrame};

use crate::error::ClientError;
use crate::reader::SharedWrite;

/// How long new colors must hold before open sessions are told.
pub const SETTLE: Duration = Duration::from_millis(150);

#[derive(Default)]
struct State {
    colors: Option<ClientColors>,
    /// The sessions being shown. A dropped connection's entry goes at the
    /// next change.
    shown: Vec<Weak<Shown>>,
    /// Whether the thread that tells them is running.
    teller: bool,
}

static STATE: Mutex<State> = Mutex::new(State { colors: None, shown: Vec::new(), teller: false });
static CHANGED: Condvar = Condvar::new();

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// This process now draws sessions with `colors` as their default foreground
/// and background. Returns at once; reporting the same colors again does
/// nothing.
pub fn report(colors: ClientColors) {
    let mut st = state();
    if st.colors.replace(colors) == Some(colors) {
        return;
    }
    if !st.teller {
        st.teller = std::thread::Builder::new()
            .name("shelbi-session-colors".into())
            .spawn(tell_changes)
            .is_ok();
    }
    CHANGED.notify_one();
}

/// The colors last [`report`]ed, `None` for a process that shows no sessions.
pub fn reported() -> Option<ClientColors> {
    state().colors
}

/// Wait for a change, let it settle, and tell every shown session.
fn tell_changes() {
    let mut told = None;
    let mut st = state();
    loop {
        while st.colors == told {
            st = CHANGED.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        loop {
            let settling = st.colors;
            drop(st);
            std::thread::sleep(SETTLE);
            st = state();
            if st.colors == settling {
                break;
            }
        }
        told = st.colors;
        st.shown.retain(|s| s.strong_count() > 0);
        let shown: Vec<_> = st.shown.iter().filter_map(Weak::upgrade).collect();
        drop(st);
        for session in shown {
            session.tell_soon();
        }
        st = state();
    }
}

/// One attached session that takes color reports.
pub(crate) struct Shown {
    write: SharedWrite,
    /// What it was last told. Locked after `write`.
    told: Mutex<Option<ClientColors>>,
    /// A thread is already waiting to tell it.
    waiting: AtomicBool,
    /// The client detached: its colors are no longer the session's business.
    over: AtomicBool,
}

impl Shown {
    /// Start telling the session behind `write`, beginning with the colors in
    /// use now (if this process has said).
    pub(crate) fn begin(write: SharedWrite) -> Result<Arc<Self>, ClientError> {
        let shown = Arc::new(Self { write, told: Mutex::new(None), waiting: AtomicBool::new(false), over: AtomicBool::new(false) });
        // Listed before it is told, so a change in between isn't missed.
        state().shown.push(Arc::downgrade(&shown));
        shown.tell()?;
        Ok(shown)
    }

    /// Tell it nothing more. Call it before sending `detach`: a send already
    /// on its way then either goes first or not at all.
    pub(crate) fn end(&self) {
        self.over.store(true, Ordering::SeqCst);
    }

    /// Send the colors in use now, unless the session has them.
    fn tell(&self) -> Result<(), ClientError> {
        let mut w = self.write.lock().map_err(|_| ClientError::ReaderGone)?;
        if self.over.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut told = self.told.lock().map_err(|_| ClientError::ReaderGone)?;
        // Read with the writer held: whoever writes last sends the latest.
        let Some(colors) = reported().filter(|c| *told != Some(*c)) else {
            return Ok(());
        };
        w.write_all(&ExtFrame::Colors(colors).encode()?)?;
        w.flush()?;
        *told = Some(colors);
        Ok(())
    }

    fn tell_soon(self: Arc<Self>) {
        if self.waiting.swap(true, Ordering::SeqCst) {
            return;
        }
        let session = self.clone();
        let spawned = std::thread::Builder::new().name("shelbi-session-colors-send".into()).spawn(move || {
            // Cleared first: a change from here on needs another send.
            session.waiting.store(false, Ordering::SeqCst);
            // A failed write is a connection that is going away; its reader
            // reports that.
            let _ = session.tell();
        });
        if spawned.is_err() {
            self.waiting.store(false, Ordering::SeqCst);
        }
    }
}
