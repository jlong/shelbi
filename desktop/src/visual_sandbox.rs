//! The sandboxed Shelbi home an offscreen visual run (`--visual-figma`,
//! `--visual-views`) renders against, and its cleanup (feature
//! `visual-check`).
//!
//! [`Sandbox::create`] points `SHELBI_ROOT` and `SHELBI_HOME` at a fresh
//! short `/tmp/<prefix>-<pid>` directory (short: the hub's Unix socket paths
//! live under it) and unsets the hub and control socket variables, so nothing
//! reaches a live hub. It also makes the process refuse every on-demand
//! daemon start ([`shelbi_state::refuse_daemon_starts`]): the run renders
//! over fake daemons, and shared code that starts one on demand would
//! otherwise re-run `current_exe()`, which here is the app. Each such start
//! used to leave an app instance running in the sandbox after the run exited
//! (one per frame that made one).
//!
//! The sandbox is cleaned up once, however the run ends: at its normal end
//! ([`Sandbox`]'s drop, or the `atexit` hook every `std::process::exit` runs),
//! on a panic on the run's thread (which ends the run, unwinding or
//! aborting), and on SIGINT, SIGTERM or SIGHUP (Ctrl-C). Cleaning up stops a
//! daemon only through the sandbox's own `shelbi.pid`
//! ([`shelbi_state::stop_daemon`], which signals only a recorded pid it has
//! verified is still that process), never by name, then removes the
//! directory. With starts refused there should be none; the stop is there for
//! a daemon something else started under the sandbox's root.
//!
//! Each run prints `sandbox: <dir>` first, which
//! `scripts/visual-leak-check.sh` reads to count the processes left running
//! with that `SHELBI_HOME`. `SHELBI_VISUAL_PANIC_AT=<screen>` panics as
//! `--visual-figma` saves that screen ([`panic_if_asked`]), for the script's
//! panic case.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::OnceLock;

use shelbi_state::StopOutcome;

/// The one sandbox this process made.
static HOME: OnceLock<PathBuf> = OnceLock::new();
/// Set once [`cleanup`] has run.
static CLEANED: AtomicBool = AtomicBool::new(false);
/// The write end of the pipe the signal handler wakes the cleanup thread on.
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

/// A visual run's sandboxed Shelbi home; cleaned up when dropped (and on
/// every other way the run ends, see the module docs).
pub struct Sandbox {
    home: PathBuf,
}

impl Sandbox {
    /// Make `/tmp/<prefix>-<pid>` the process's Shelbi root. Call it first,
    /// on the run's thread, before gpui or any reader thread starts.
    pub fn create(prefix: &str) -> Sandbox {
        let home = PathBuf::from(format!("/tmp/{prefix}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("create the sandbox home");
        // SAFETY: single-threaded here, before gpui or any reader thread starts.
        unsafe {
            std::env::set_var("SHELBI_ROOT", &home);
            std::env::set_var("SHELBI_HOME", &home);
            std::env::remove_var("SHELBI_HUB_SOCK");
            std::env::remove_var("SHELBI_CONTROL_SOCK");
            std::env::remove_var("SHELBI_HUB_ADDR");
            std::env::remove_var("SHELBI_PROJECT");
        }
        shelbi_state::refuse_daemon_starts(
            "a visual run renders over fake daemons and never starts a real one",
        );
        HOME.set(home.clone()).expect("one sandbox per process");
        install_cleanup();
        println!("sandbox: {}", home.display());
        Sandbox { home }
    }

    /// The sandbox's directory, the process's Shelbi root.
    pub fn path(&self) -> &Path {
        &self.home
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        cleanup();
    }
}

/// Panic when `SHELBI_VISUAL_PANIC_AT` names `screen`: a panic mid-run, on
/// the run's thread, for `scripts/visual-leak-check.sh --panic-at`.
pub fn panic_if_asked(screen: &str) {
    if std::env::var("SHELBI_VISUAL_PANIC_AT").is_ok_and(|at| at == screen) {
        panic!("SHELBI_VISUAL_PANIC_AT={screen}: panicking as asked");
    }
}

/// Stop any daemon recorded in the sandbox's `shelbi.pid` and remove the
/// sandbox. Runs once; later calls do nothing.
pub fn cleanup() {
    if CLEANED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(home) = HOME.get() else { return };
    stop_daemon_in(home);
    let _ = std::fs::remove_dir_all(home);
}

/// Stop the daemon `home`'s own pid file records, if one is running there.
fn stop_daemon_in(home: &Path) {
    // `stop_daemon` reads the resolved root's pid file: it must still be the
    // sandbox, so nothing outside it is ever signalled.
    match shelbi_state::root() {
        Ok(root) if root == home => {}
        other => {
            eprintln!(
                "sandbox: not stopping any daemon: the root is {other:?}, not {}",
                home.display()
            );
            return;
        }
    }
    match shelbi_state::stop_daemon() {
        Ok(StopOutcome::NotRunning) => {}
        Ok(StopOutcome::Stopped { pid }) => {
            eprintln!("sandbox: stopped the daemon started under {} (pid {pid})", home.display())
        }
        Ok(StopOutcome::Refused { reason }) => {
            eprintln!("sandbox: left a daemon under {} running: {reason}", home.display())
        }
        Err(err) => eprintln!("sandbox: couldn't stop a daemon under {}: {err}", home.display()),
    }
}

/// Run [`cleanup`] however the process ends: `atexit`, a panic on this
/// thread, and the signals a terminal or a supervisor sends.
fn install_cleanup() {
    extern "C" fn at_exit() {
        cleanup();
    }
    // SAFETY: registers a plain `extern "C"` function, run at `exit`.
    unsafe { libc::atexit(at_exit) };

    // A panic on the run's thread ends the run: unwinding out of `run` (then
    // `exit`), or aborting when it crosses a gpui callback (no `atexit`).
    let run_thread = std::thread::current().id();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        if std::thread::current().id() == run_thread {
            cleanup();
        }
    }));

    // The handler only writes the signal's number to a pipe (async-signal
    // safe); a thread blocked on the pipe cleans up and exits.
    let mut fds = [-1; 2];
    // SAFETY: `fds` is a valid two-element array for `pipe` to fill.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        eprintln!("sandbox: no signal pipe; an interrupted run leaves its sandbox behind");
        return;
    }
    let [read_fd, write_fd] = fds;
    SIGNAL_PIPE.store(write_fd, Ordering::SeqCst);
    let spawned = std::thread::Builder::new()
        .name("visual-sandbox-signals".into())
        .spawn(move || {
            let mut sig = 0u8;
            loop {
                // SAFETY: reads one byte into `sig` from the pipe this thread owns.
                let n = unsafe { libc::read(read_fd, (&mut sig as *mut u8).cast(), 1) };
                if n == 1 {
                    break;
                }
                if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            eprintln!("\nvisual run stopped by signal {sig}: cleaning up its sandbox");
            cleanup();
            // SAFETY: ends the process at once, as the signal's default
            // action would have (no `atexit`: cleanup already ran).
            unsafe { libc::_exit(128 + i32::from(sig)) };
        });
    if spawned.is_err() {
        eprintln!("sandbox: no signal thread; an interrupted run leaves its sandbox behind");
        return;
    }
    extern "C" fn on_signal(sig: libc::c_int) {
        let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
        if fd >= 0 {
            let byte = sig as u8;
            // SAFETY: `write` is async-signal-safe; one byte from the stack.
            unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
        }
    }
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: a zeroed sigaction with only the handler and SA_RESTART set
        // is valid; `on_signal` does nothing but an async-signal-safe write.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(sig, &action, std::ptr::null_mut());
        }
    }
}
