//! Starting and stopping the tools the docs run (`git`, `gh`).

use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// How long a tool past its deadline gets to clean up (git removes its lock
/// files) between being asked to stop and being killed.
const STOP_GRACE: Duration = Duration::from_secs(2);

/// A [`Command`] for `program`. On Windows it never opens a console window:
/// a process with no console of its own (the desktop app) would otherwise get
/// one on screen for each `git`. The docs' tools never prompt, so they have no
/// use for the caller's console either. (This crate stands alone, so it
/// doesn't use `shelbi_core::platform::command`.)
pub(crate) fn command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Start `cmd` as the leader of its own process group, so [`stop`] reaches
/// what it starts (git's `ssh`), and with no signal blocked, whatever the
/// calling thread blocks.
///
/// The mask matters: a child inherits it, and a git that fails sends its `ssh`
/// SIGTERM and then waits for it to exit. With SIGTERM blocked that wait never
/// ends. (`shelbi` clears its own mask when it starts, so this only counts for
/// a caller that is something else, or a thread that blocks signals itself.)
pub(crate) fn spawn(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        let _unblocked = Unblocked::new();
        cmd.spawn()
    }
    #[cfg(not(unix))]
    cmd.spawn()
}

/// Stop a child [`spawn`] started and everything in its process group: ask,
/// give it [`STOP_GRACE`], then kill whatever is left. Reaps the child.
pub(crate) fn stop(child: &mut Child) {
    signal_tree(child, false);
    let asked = Instant::now();
    while matches!(child.try_wait(), Ok(None)) && asked.elapsed() < STOP_GRACE {
        std::thread::sleep(Duration::from_millis(10));
    }
    // Also when the child itself is gone: one it started may not be, and
    // keeps the group (and so its id) in existence.
    signal_tree(child, true);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn signal_tree(child: &Child, force: bool) {
    let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: killpg(2) reads no memory of ours. The group is the one
        // `spawn` made the child lead.
        unsafe { libc::killpg(pgid, sig) };
    }
}

/// Windows has nothing to ask with: the whole tree is ended the first time.
#[cfg(not(unix))]
fn signal_tree(child: &Child, force: bool) {
    if !force {
        let _ = command("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// The calling thread with every signal unblocked, until this is dropped.
#[cfg(unix)]
struct Unblocked {
    before: libc::sigset_t,
}

#[cfg(unix)]
impl Unblocked {
    fn new() -> Self {
        // SAFETY: both sets are plain data the calls fill; only the calling
        // thread's mask changes.
        unsafe {
            let mut none: libc::sigset_t = std::mem::zeroed();
            let mut before: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigemptyset(&mut before);
            libc::pthread_sigmask(libc::SIG_SETMASK, &none, &mut before);
            Self { before }
        }
    }
}

#[cfg(unix)]
impl Drop for Unblocked {
    fn drop(&mut self) {
        // SAFETY: puts back the mask `new` read on this same thread.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.before, std::ptr::null_mut()) };
    }
}
