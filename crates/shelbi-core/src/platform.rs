//! The handful of OS primitives Shelbi needs, behind one portable surface.
//!
//! Shelbi grew up on macOS and Linux and reaches for the same few Unix calls
//! everywhere: `kill(pid, 0)` to ask whether a process is alive, `kill`/`killpg`
//! to stop one, `setsid` to detach a spawn, `flock` for advisory locks, `getuid`
//! to scope per-user paths, and Unix domain sockets for every local protocol.
//! This module is the one place those calls live, with a Windows equivalent for
//! each, so callers write `platform::pid_alive(pid)` instead of reaching for
//! `libc`. Other crates still `cfg` on the OS where the behavior itself differs
//! (a PTY's console handshake, which shell a tab opens, Unix-only probes such
//! as `/proc`), but not to pick a syscall this module already wraps.
//!
//! On Windows:
//!
//! * **Sockets** are AF_UNIX too (Windows 10 1803+), through `uds_windows`,
//!   which mirrors std's `UnixStream`/`UnixListener` API. Socket paths, the
//!   discovery scheme and the wire protocol are unchanged.
//! * **Signals** don't exist. A "signal" sent here terminates the process
//!   (`TerminateProcess`), and a group signal terminates the whole tree
//!   (`taskkill /T /F`). The signal number is otherwise ignored so the session
//!   protocol's `Kill { signal }` frame keeps one meaning on the wire; signal 0
//!   keeps its Unix meaning of "probe, don't touch". A child whose whole tree
//!   must go (a session's child, a job's command) is kept in a [`ProcessJob`]
//!   instead, which reaches every descendant without following pids.
//! * **Detaching** a spawn means a new process group with no console window
//!   (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`), the nearest analogue of
//!   `setsid`: the child outlives its launcher and gets no console Ctrl+C.
//! * **Console windows.** The desktop app has no console, so Windows opens one,
//!   on screen, for every console program it starts. Everything it starts in
//!   the background therefore comes from [`command`] (or a helper built on it),
//!   which asks for no window in that case.
//! * **Locks** are `LockFileEx` byte-range locks over the whole file, which
//!   behave like `flock` for Shelbi's use (one lock per open file, released on
//!   close or process exit).

use std::fs::File;
use std::io;
use std::process::Command;

/// Signal numbers, as Shelbi stores and sends them (the session protocol's
/// `Kill` frame, pid files). They are POSIX's values, identical on macOS and
/// Linux; on Windows any of them means "terminate".
pub mod signal {
    pub const SIGHUP: i32 = 1;
    pub const SIGINT: i32 = 2;
    pub const SIGKILL: i32 = 9;
    pub const SIGTERM: i32 = 15;
}

/// Local stream sockets: std's on Unix, `uds_windows`' (same API) on Windows.
pub mod ipc {
    #[cfg(unix)]
    pub use std::os::unix::net::{UnixListener, UnixStream};
    #[cfg(windows)]
    pub use uds_windows::{UnixListener, UnixStream};

    use std::io::{self, Read};
    use std::time::{Duration, Instant};

    /// The longest [`until_ready`] sleeps between tries.
    const MAX_NAP: Duration = Duration::from_millis(20);

    /// Try `op`, on a non-blocking socket, until it does something other than
    /// `WouldBlock`. `TimedOut` once `deadline` passes; `None` waits for good.
    pub fn until_ready<T>(deadline: Option<Instant>, mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        let mut nap = Duration::from_millis(1);
        loop {
            match op() {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                other => return other,
            }
            let left = deadline.map_or(MAX_NAP, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(nap.min(left));
            nap = (nap * 2).min(MAX_NAP);
        }
    }

    /// Accept one connection, or fail once `limit` passes with nobody connecting.
    ///
    /// Each read of the (blocking) stream it returns has `limit` too, so a
    /// server that serves one client this way always ends, whatever the client
    /// does. A test's stand-in server needs that: the test joins it, often
    /// holding a lock that others wait for, so one missed connection would hang
    /// the whole run.
    pub fn accept_within(listener: &UnixListener, limit: Duration) -> io::Result<UnixStream> {
        listener.set_nonblocking(true)?;
        let accepted = until_ready(Some(Instant::now() + limit), || listener.accept());
        listener.set_nonblocking(false)?;
        let (stream, _) = accepted.map_err(|e| match e.kind() {
            io::ErrorKind::TimedOut => io::Error::new(e.kind(), format!("nobody connected within {limit:?}")),
            _ => e,
        })?;
        // macOS and Windows pass the listener's mode on.
        stream.set_nonblocking(false)?;
        // macOS refuses this once the peer has closed, and then no read waits.
        let _ = stream.set_read_timeout(Some(limit));
        Ok(stream)
    }

    /// Reads a blocking stream, and always sees its peer close or half-close.
    ///
    /// Windows can lose that wakeup: a `recv` already blocked on an AF_UNIX
    /// socket when the peer shuts down sometimes never returns, though a new
    /// `recv` on the same socket reports the end at once. On a CI runner that
    /// was one exchange in a few thousand, each stuck for good, and none in
    /// 85,000 with both ends polled. So on Windows this polls instead of
    /// blocking. Elsewhere it is a plain read.
    ///
    /// A read timeout set on the stream limits each read here too.
    ///
    /// The stream is non-blocking while a read waits, so nothing else may be
    /// writing to it (or to a clone) meanwhile.
    pub struct PeerReader<'a>(pub &'a UnixStream);

    impl Read for PeerReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if cfg!(windows) {
                self.read_polled(buf)
            } else {
                self.0.read(buf)
            }
        }
    }

    impl PeerReader<'_> {
        fn read_polled(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let deadline = self.0.read_timeout()?.map(|limit| Instant::now() + limit);
            self.0.set_nonblocking(true)?;
            let read = until_ready(deadline, || self.0.read(buf));
            self.0.set_nonblocking(false)?;
            read
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Write;
        use std::net::Shutdown;

        #[test]
        fn a_polled_read_gets_the_bytes_then_the_half_close_and_leaves_the_stream_blocking() {
            let sock = std::env::temp_dir().join(format!("shb-peer-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&sock);
            let listener = UnixListener::bind(&sock).unwrap();
            let mut client = UnixStream::connect(&sock).unwrap();
            let (served, _) = listener.accept().unwrap();
            let _ = std::fs::remove_file(&sock);
            let mut reader = PeerReader(&served);
            let mut buf = [0u8; 8];

            let late = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                client.write_all(b"hi").unwrap();
                std::thread::sleep(Duration::from_millis(50));
                client.shutdown(Shutdown::Write).unwrap();
                let mut reply = Vec::new();
                PeerReader(&client).read_to_end(&mut reply).unwrap();
                reply
            });
            assert_eq!(reader.read_polled(&mut buf).unwrap(), 2);
            assert_eq!(reader.read_polled(&mut buf).unwrap(), 0);
            // Far more than the socket holds, so this needs a blocking stream.
            let big = vec![7u8; 4 << 20];
            (&served).write_all(&big).unwrap();
            drop(served);
            assert_eq!(late.join().unwrap().len(), big.len());
        }

        #[test]
        fn a_polled_read_keeps_to_the_streams_read_timeout() {
            let sock = std::env::temp_dir().join(format!("shb-peer-limit-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&sock);
            let listener = UnixListener::bind(&sock).unwrap();
            let _silent = UnixStream::connect(&sock).unwrap();
            let served = accept_within(&listener, Duration::from_millis(30)).unwrap();
            let _ = std::fs::remove_file(&sock);
            let err = PeerReader(&served).read_polled(&mut [0u8; 8]).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        }

        #[test]
        fn accept_within_says_that_nobody_connected() {
            let sock = std::env::temp_dir().join(format!("shb-accept-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&sock);
            let listener = UnixListener::bind(&sock).unwrap();
            let err = accept_within(&listener, Duration::from_millis(30)).unwrap_err();
            let _ = std::fs::remove_file(&sock);
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
            assert!(err.to_string().contains("nobody connected within 30ms"), "{err}");
        }

        #[test]
        fn until_ready_gives_up_at_the_deadline() {
            let deadline = Instant::now() + Duration::from_millis(30);
            let err = until_ready(Some(deadline), || io::Result::<()>::Err(io::ErrorKind::WouldBlock.into())).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
            assert!(Instant::now() >= deadline);
        }
    }
}

/// The POSIX shell Shelbi runs command strings with (`sh -c <line>`).
///
/// Agent launch lines, workflow actions and hooks are POSIX shell, written by
/// users in their config, so they keep that meaning on every platform. Unix:
/// `/bin/sh`. Windows: `$SHELBI_SH` when set, else the `sh.exe` that ships with
/// Git for Windows (a hard requirement already), found from `git.exe` on
/// `PATH`, else plain `sh` for a `PATH` that carries one (MSYS2, Cygwin).
pub fn posix_shell() -> std::path::PathBuf {
    static SH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    SH.get_or_init(imp::posix_shell).clone()
}

/// Fill `buf` with random bytes from the system's secure generator:
/// `/dev/urandom` on Unix, `BCryptGenRandom` on Windows.
pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    imp::random_bytes(buf)
}

/// `std::fs::canonicalize`, minus Windows' verbatim prefix.
///
/// On Windows std returns `\\?\C:\...`, a form git, `sh` and most tools can't
/// read (git fails with "unknown error occurred while reading the configuration
/// files"). This returns the plain `C:\...` form whenever it means the same
/// path. On Unix it is std's call unchanged.
pub fn canonicalize(path: impl AsRef<std::path::Path>) -> io::Result<std::path::PathBuf> {
    dunce::canonicalize(path)
}

/// Mark the file at `path` as downloaded, as a browser marks one it saves:
/// macOS then checks it before running it, and asks. Nothing on other systems.
pub fn mark_downloaded(path: &std::path::Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        let file = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
        let mark = format!("0081;{now:08x};Shelbi;");
        // SAFETY: both names are NUL-terminated, and `mark` holds the length
        // given; the call keeps none of them.
        let rc = unsafe {
            libc::setxattr(file.as_ptr(), c"com.apple.quarantine".as_ptr(), mark.as_ptr().cast(), mark.len(), 0, 0)
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
    Ok(())
}

/// A [`Command`] for a background child: one that isn't meant to show a window.
///
/// Unix: `Command::new`. On Windows a console program (`git`, `sh`,
/// `shelbi`) started by a process with no console, such as the desktop app,
/// gets a new console *window*, which flashes over the user's screen. Started
/// through this it gets a console with no window (`CREATE_NO_WINDOW`), which
/// its own children share. From a process that has a console (the CLI, the TUI,
/// the daemon, a session) nothing changes: the child shares that console, so it
/// still hears Ctrl+C and can still prompt. A program with windows of its own
/// shows them either way.
///
/// Every crate the desktop app links starts its children this way
/// (`desktop/src/source_gate.rs` fails on one that doesn't).
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg_attr(unix, allow(unused_mut))]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    imp::no_console_window(&mut cmd);
    cmd
}

/// Whether `git` runs on this machine.
pub fn git_installed() -> bool {
    !git_is_stub() && command("git").arg("--version").output().is_ok_and(|o| o.status.success())
}

/// Whether running `git` would start Apple's stand-in for it, which only opens
/// a dialog that offers to install the Command Line Tools. Git is optional, so
/// nothing that merely looks at a folder may set that off. Always false off
/// macOS.
pub fn git_is_stub() -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        // Git doesn't go away again, so a real one is only looked for once.
        static REAL: AtomicBool = AtomicBool::new(false);
        if REAL.load(Ordering::Relaxed) {
            return false;
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let first = std::env::split_paths(&path).map(|dir| dir.join("git")).find(|git| git.is_file());
        let stub = first.as_deref() == Some(std::path::Path::new("/usr/bin/git")) && !command_line_tools();
        REAL.store(!stub, Ordering::Relaxed);
        stub
    }
    #[cfg(not(target_os = "macos"))]
    false
}

/// Whether Apple's Command Line Tools (or Xcode) are installed, which is what
/// makes macOS's `/usr/bin/git` the real one.
pub fn command_line_tools() -> bool {
    use std::process::Stdio;
    command("/usr/bin/xcode-select")
        .arg("-p")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A [`Command`] that runs `line` through [`posix_shell`] (`sh -c line`).
pub fn sh_command(line: &str) -> Command {
    let mut cmd = command(posix_shell());
    cmd.arg("-c").arg(line);
    cmd
}

/// Whether a process with this pid exists.
///
/// Unix: `kill(pid, 0)`, where `EPERM` (exists, but not ours) counts as alive.
/// A zombie (exited, not yet reaped) also counts as alive, since its pid is
/// still taken; callers that spawned the child reap it with `wait` first.
/// Windows: the process opens and its handle isn't signalled (it hasn't
/// exited); access denied counts as alive.
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    imp::pid_alive(pid)
}

/// Send `sig` (one of [`signal`]) to one process. Errors when the process is
/// already gone, so callers that don't care can ignore the result. Signal 0
/// only probes: `Ok` when the process exists, an error when it doesn't, and
/// nothing is delivered (on Windows too, where any other number terminates).
pub fn send_signal(pid: u32, sig: i32) -> io::Result<()> {
    if pid == 0 {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    imp::send_signal(pid, sig)
}

/// Send `sig` to the process group `pgid` leads (a child spawned through
/// [`detach_command`] or [`new_process_group`] leads its own). Signal 0 probes
/// the leader as in [`send_signal`].
///
/// On Windows this terminates the leader and every descendant with
/// `taskkill /T /F`, and refuses this process's own pid. `taskkill /T` finds
/// descendants by their recorded parent pid, so a child whose parent already
/// exited (and whose pid may since have been reused) can be missed or, rarely,
/// a stranger adopted. Callers that hold a pid across time verify it first
/// (see [`process_start_time`]); a Job Object per spawned tree is the robust
/// replacement where this needs to be exact: see [`ProcessJob`].
pub fn signal_group(pgid: u32, sig: i32) -> io::Result<()> {
    if pgid <= 1 {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    imp::signal_group(pgid, sig)
}

/// Unblock every signal on the calling thread, and so on each thread and child
/// process it starts from here on.
///
/// A signal mask survives `exec`, and std's `Command` hands the calling
/// thread's on. A macOS app does its background work on Grand Central Dispatch
/// threads, which block nearly every signal, so a process started from one
/// can't be sent SIGTERM, nor can anything it starts: a hub the desktop app
/// started ignored a stop, and its `git` waited forever on the `ssh` it had
/// told to exit. Every `shelbi` process calls this first thing in `main`,
/// before it has another thread. Nothing to do on Windows.
pub fn unblock_signals() {
    imp::unblock_signals()
}

/// Fully detach a child from this process: its own session (Unix `setsid`) or
/// its own process group with no console window (Windows). It survives the
/// launcher's exit and never receives the launcher's terminal signals. It
/// starts with no signal blocked, whatever the calling thread blocks (see
/// [`unblock_signals`]).
pub fn detach_command(cmd: &mut Command) {
    imp::detach_command(cmd)
}

/// [`detach_command`] and spawn, for a child that must outlive its launcher
/// (a session, the hub daemon, its watchdog). Its standard streams and
/// environment come from `how` (see [`Detached`]), not from `cmd`.
///
/// On Windows, a launcher inside a kill-on-close job object (some terminals,
/// CI runners, IDEs) would take every child down with it when it exits, so the
/// spawn first asks to leave the job (`CREATE_BREAKAWAY_FROM_JOB`). A job that
/// forbids breakaway refuses that with access denied. Inside a Shelbi
/// session's own [`ProcessJob`] (which forbids it, see there) the child is then
/// created with the session process as its parent instead, which puts it
/// outside that job: [`SESSION_PARENT_ENV`] names that process, and it is used
/// only while its start time still matches. Anywhere else the spawn is retried
/// inside the job, which is the best that job allows. On Unix this is
/// [`detach_command`] plus `spawn`.
pub fn spawn_detached(cmd: &mut Command, how: Detached) -> io::Result<DetachedChild> {
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    match &how.stderr {
        Some(file) => cmd.stderr(file.try_clone()?),
        None => cmd.stderr(std::process::Stdio::null()),
    };
    if let Some(env) = &how.env {
        cmd.env_clear();
        cmd.envs(env.iter().map(|(k, v)| (k, v)));
    }
    detach_command(cmd);
    imp::spawn_detached(cmd, &how)
}

/// What a [`spawn_detached`] child gets besides its command line: stdin and
/// stdout are always null; stderr is null unless [`stderr`](Self::stderr)
/// names a file; the environment is this process's (with whatever `cmd`
/// changes) unless [`env`](Self::env) gives the whole of it.
///
/// Stated here rather than on the `Command` because a `Command` can't report
/// its stdio or whether its environment was cleared, and on Windows the child
/// may be created by hand (see [`spawn_detached`]).
#[derive(Debug, Default)]
pub struct Detached {
    env: Option<Vec<(std::ffi::OsString, std::ffi::OsString)>>,
    stderr: Option<File>,
}

impl Detached {
    pub fn new() -> Self {
        Self::default()
    }

    /// Exactly these variables, nothing inherited.
    pub fn env<K, V>(mut self, vars: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<std::ffi::OsString>,
        V: Into<std::ffi::OsString>,
    {
        self.env = Some(vars.into_iter().map(|(k, v)| (k.into(), v.into())).collect());
        self
    }

    /// Write stderr to `file`.
    pub fn stderr(mut self, file: File) -> Self {
        self.stderr = Some(file);
        self
    }
}

/// A child [`spawn_detached`] started: std's `Child` on Unix. On Windows a
/// small stand-in with the same `id`, `try_wait` and `wait`, since the child
/// may have been created by hand (with another process as its parent), and
/// std can't wrap a process handle it didn't create.
#[cfg(unix)]
pub type DetachedChild = std::process::Child;
#[cfg(windows)]
pub use imp::DetachedChild;

/// The variable a Windows session sets in its child's environment, naming
/// itself (`<pid>:<start time>`, see [`process_start_time`]) as the parent a
/// [`spawn_detached`] from inside its [`ProcessJob`] creates the child under.
pub const SESSION_PARENT_ENV: &str = "SHELBI_SESSION_PARENT";

/// This process, as a value for [`SESSION_PARENT_ENV`]. `None` when its start
/// time can't be read (and always on Unix, which has no use for it).
pub fn session_parent_value() -> Option<String> {
    let pid = std::process::id();
    process_start_time(pid).map(|start| format!("{pid}:{start}"))
}

/// Put a child in a new process group it leads (Unix `process_group(0)`,
/// Windows `CREATE_NEW_PROCESS_GROUP`) so [`signal_group`] reaches its helpers.
/// On Windows it keeps what [`command`] does about console windows.
pub fn new_process_group(cmd: &mut Command) {
    imp::new_process_group(cmd)
}

/// A Windows Job Object that holds one spawned child and everything it starts,
/// so the whole tree can be stopped at once: the Windows stand-in for the Unix
/// process group such a child leads.
///
/// Membership is inherited by every process the child creates, so unlike
/// [`signal_group`] it reaches a process started a moment before the kill and
/// one whose parent already exited, and it never follows a recycled pid to a
/// stranger.
///
/// The job is **kill-on-close**: dropping it, or the holder exiting (even by a
/// crash), terminates whatever is still in it, the way a Unix PTY child hears
/// SIGHUP when its session goes. Only the process holding the job is tied to
/// it, never the launcher above that, so a session still outlives the client
/// that started it; and the handle isn't inherited, so the child can't keep
/// its own job alive.
///
/// Breakaway is **not** allowed. Git for Windows' MSYS runtime asks to break
/// away on every process it starts whenever the job permits it, so a job that
/// allowed breakaway would keep only the first `sh` and lose everything that
/// `sh` runs. Shelbi's own detached children (a session or hub daemon an agent
/// starts) still leave, as a `setsid` child leaves its group on Unix: inside a
/// session [`spawn_detached`] creates them with the session process as their
/// parent, which is outside this job.
///
/// A child joins after it is spawned ([`assign`](ProcessJob::assign)): a
/// process it starts in that first instant, before the assignment, would be
/// missed, so callers assign as soon as the spawn returns.
#[cfg(windows)]
pub use imp::ProcessJob;

/// A short, stable tag for the current user, for naming per-user paths
/// (socket directories, temp files). The numeric uid on Unix; the account
/// name on Windows.
pub fn user_tag() -> String {
    imp::user_tag()
}

/// Whether the current user is the superuser / an elevated administrator.
pub fn is_root() -> bool {
    imp::is_root()
}

/// This machine's host name.
pub fn hostname() -> Option<String> {
    imp::hostname()
}

/// The kind of advisory lock to take on a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockKind {
    Shared,
    Exclusive,
}

/// Take an advisory lock on all of `file`, blocking until it is granted.
pub fn lock_file(file: &File, kind: LockKind) -> io::Result<()> {
    imp::lock_file(file, kind, true).map(|_| ())
}

/// Try to take an advisory lock on all of `file` without blocking. `Ok(false)`
/// when another holder has a conflicting lock.
pub fn try_lock_file(file: &File, kind: LockKind) -> io::Result<bool> {
    imp::lock_file(file, kind, false)
}

/// Release a lock taken with [`lock_file`] / [`try_lock_file`]. Closing the
/// file releases it too.
pub fn unlock_file(file: &File) -> io::Result<()> {
    imp::unlock_file(file)
}

/// Run `f` with the process umask set to `mask`, restoring it afterwards. Used
/// to create sockets and secrets owner-only. A plain call on Windows, where
/// new files inherit the (per-user) ACL of their directory.
pub fn with_umask<T>(mask: u32, f: impl FnOnce() -> T) -> T {
    imp::with_umask(mask, f)
}

/// Free and total bytes on the filesystem holding `path`.
pub fn disk_space(path: &std::path::Path) -> io::Result<(u64, u64)> {
    imp::disk_space(path)
}

/// When the process `pid` started, as an opaque number that is stable for that
/// process's life and differs for a later process that reuses the pid. Used to
/// tell a daemon's own pid from a recycled one before signalling it. `None`
/// when the process is gone or the platform can't say.
///
/// Windows: the creation time (`GetProcessTimes`, 100 ns ticks since 1601).
/// Unix: always `None`, by design. `shelbi-state` already reads the start time
/// from `/proc` or `proc_pidinfo` in its own units, and its records are
/// compared against those, so Unix callers that need identity use that probe
/// (`shelbi_state::ssh_control`) and Windows-only callers use this one.
pub fn process_start_time(pid: u32) -> Option<u64> {
    imp::process_start_time(pid)
}

/// When this machine last started, to about a second. `None` when the platform
/// can't say.
pub fn boot_time() -> Option<std::time::SystemTime> {
    imp::boot_time()
}

/// A `(device, inode)`-style identity for an open file: equal for two handles
/// to the same file, different for a file recreated at the same path.
///
/// Unix: `(st_dev, st_ino)`. Windows: `(volume serial number, file index)`
/// from `GetFileInformationByHandle`.
pub fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    imp::file_identity(file)
}

/// Whether `meta` (from `symlink_metadata`/`metadata`) describes a Unix domain
/// socket file. Windows has no socket file type: an AF_UNIX socket shows up
/// as a reparse-point file that is not a symlink, which is what this checks.
pub fn is_socket_file(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        meta.file_type().is_socket()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && !meta.file_type().is_symlink()
            && !meta.is_dir()
    }
}

/// Whether an I/O error means "this process is out of file descriptors /
/// handles" (`EMFILE`/`ENFILE` on Unix).
pub fn is_fd_exhaustion(err: &io::Error) -> bool {
    imp::is_fd_exhaustion(err)
}

#[cfg(unix)]
mod imp {
    use super::LockKind;
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    pub fn posix_shell() -> std::path::PathBuf {
        std::path::PathBuf::from("/bin/sh")
    }

    pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
        use std::io::Read;
        File::open("/dev/urandom")?.read_exact(buf)
    }

    pub fn pid_alive(pid: u32) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
        // SAFETY: kill(2) with signal 0 performs only the existence and
        // permission check; it reads no memory of ours.
        let rc = unsafe { libc::kill(pid, 0) };
        rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    pub fn send_signal(pid: u32, sig: i32) -> io::Result<()> {
        let pid = libc::pid_t::try_from(pid).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: kill(2) reads no memory of ours.
        if unsafe { libc::kill(pid, sig) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn signal_group(pgid: u32, sig: i32) -> io::Result<()> {
        let pgid = libc::pid_t::try_from(pgid).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: kill(2) with a negative pid signals that group; no memory read.
        if unsafe { libc::kill(-pgid, sig) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn unblock_signals() {
        // SAFETY: `none` is plain data sigemptyset fills; pthread_sigmask only
        // changes the calling thread's mask. Both are async-signal-safe.
        unsafe {
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        }
    }

    pub fn detach_command(cmd: &mut Command) {
        // SAFETY: setsid(2) and the mask calls are async-signal-safe and touch
        // no shared state; they run in the forked child before exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                unblock_signals();
                Ok(())
            });
        }
    }

    pub fn new_process_group(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub fn spawn_detached(cmd: &mut Command, _how: &super::Detached) -> io::Result<std::process::Child> {
        cmd.spawn()
    }

    pub fn user_tag() -> String {
        // SAFETY: getuid(2) cannot fail and reads no memory of ours.
        unsafe { libc::getuid() }.to_string()
    }

    pub fn is_root() -> bool {
        // SAFETY: geteuid(2) cannot fail and reads no memory of ours.
        unsafe { libc::geteuid() == 0 }
    }

    pub fn hostname() -> Option<String> {
        let mut buf = [0 as libc::c_char; 256];
        // SAFETY: the buffer is valid for its length; gethostname NUL-terminates
        // on success (we also force a terminator below).
        if unsafe { libc::gethostname(buf.as_mut_ptr(), buf.len() - 1) } != 0 {
            return None;
        }
        buf[buf.len() - 1] = 0;
        // SAFETY: NUL-terminated above.
        let s = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
        Some(s.to_string_lossy().into_owned()).filter(|s| !s.is_empty())
    }

    pub fn lock_file(file: &File, kind: LockKind, block: bool) -> io::Result<bool> {
        let mut op = match kind {
            LockKind::Shared => libc::LOCK_SH,
            LockKind::Exclusive => libc::LOCK_EX,
        };
        if !block {
            op |= libc::LOCK_NB;
        }
        // SAFETY: flock(2) on a descriptor we own for the call's duration.
        if unsafe { libc::flock(file.as_raw_fd(), op) } == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if !block && err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(false)
        } else {
            Err(err)
        }
    }

    pub fn unlock_file(file: &File) -> io::Result<()> {
        // SAFETY: flock(2) on a descriptor we own for the call's duration.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn with_umask<T>(mask: u32, f: impl FnOnce() -> T) -> T {
        // SAFETY: umask(2) only swaps the process mask.
        let old = unsafe { libc::umask(mask as libc::mode_t) };
        let out = f();
        // SAFETY: as above.
        unsafe { libc::umask(old) };
        out
    }

    pub fn disk_space(path: &std::path::Path) -> io::Result<(u64, u64)> {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: `st` is plain data statvfs fills; `c` is NUL-terminated.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // `f_frsize` is the fundamental block size the counts are expressed in;
        // fall back to `f_bsize` on the rare platform that reports it as 0.
        // `f_bavail`, not `f_bfree`: what a non-root caller can actually use.
        #[allow(clippy::unnecessary_cast)] // field widths differ by platform
        let frsize = if st.f_frsize != 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
        #[allow(clippy::unnecessary_cast)]
        let (avail, blocks) = (st.f_bavail as u64, st.f_blocks as u64);
        let overflow = || io::Error::from(io::ErrorKind::InvalidData);
        Ok((
            avail.checked_mul(frsize).ok_or_else(overflow)?,
            blocks.checked_mul(frsize).ok_or_else(overflow)?,
        ))
    }

    pub fn is_fd_exhaustion(err: &io::Error) -> bool {
        matches!(err.raw_os_error(), Some(libc::EMFILE) | Some(libc::ENFILE))
    }

    pub fn process_start_time(_pid: u32) -> Option<u64> {
        None
    }

    #[cfg(target_os = "macos")]
    pub fn boot_time() -> Option<std::time::SystemTime> {
        // SAFETY: an all-zero `timeval` is a valid value.
        let mut at: libc::timeval = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::timeval>();
        // SAFETY: the name is NUL-terminated, and the kernel writes at most `len`
        // bytes to `at`.
        let done = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                (&mut at as *mut libc::timeval).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (done == 0).then(|| since_epoch(at.tv_sec)).flatten()
    }

    #[cfg(not(target_os = "macos"))]
    pub fn boot_time() -> Option<std::time::SystemTime> {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        since_epoch(stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?)
    }

    fn since_epoch(secs: i64) -> Option<std::time::SystemTime> {
        let secs = u64::try_from(secs).ok().filter(|secs| *secs > 0)?;
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
    }

    pub fn file_identity(file: &File) -> io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok((meta.dev(), meta.ino()))
    }
}

#[cfg(windows)]
mod imp {
    use super::LockKind;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    pub fn unblock_signals() {}

    pub fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
        use windows_sys::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
        for chunk in buf.chunks_mut(u32::MAX as usize) {
            // SAFETY: `chunk` is writable for its whole length; no algorithm
            // handle is needed with the system-preferred generator.
            let status = unsafe {
                BCryptGenRandom(std::ptr::null_mut(), chunk.as_mut_ptr(), chunk.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            };
            if status != 0 {
                return Err(io::Error::other(format!("BCryptGenRandom failed: {status:#x}")));
            }
        }
        Ok(())
    }

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, HANDLE, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, LockFileEx, UnlockFileEx, LOCKFILE_EXCLUSIVE_LOCK,
        LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP,
        CREATE_NO_WINDOW, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    /// See [`super::ProcessJob`].
    #[derive(Debug)]
    pub struct ProcessJob(HANDLE);

    // SAFETY: a job handle names a kernel object; any thread may use it.
    unsafe impl Send for ProcessJob {}
    unsafe impl Sync for ProcessJob {}

    impl ProcessJob {
        /// A new, empty, kill-on-close job that forbids breakaway.
        pub fn new() -> io::Result<Self> {
            use windows_sys::Win32::System::JobObjects::{
                CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            };
            // SAFETY: null attributes (a handle that isn't inherited), no name.
            let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = ProcessJob(h);
            // SAFETY: plain data; only the limit flags are set.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the handle is ours; `info` is the struct this class names.
            let ok = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(job)
        }

        /// Put the process behind `process` (a handle with set-quota and
        /// terminate rights, as a spawn returns) in this job. Processes it
        /// starts from then on join too.
        pub fn assign(&self, process: std::os::windows::io::RawHandle) -> io::Result<()> {
            use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
            // SAFETY: both handles are valid for the call.
            if unsafe { AssignProcessToJobObject(self.0, process as HANDLE) } != 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        /// Terminate every process in the job now (exit code 1, as
        /// [`super::send_signal`] uses). The job stays usable, and an empty
        /// job is not an error.
        pub fn terminate(&self) -> io::Result<()> {
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            // SAFETY: the handle is ours and open.
            if unsafe { TerminateJobObject(self.0, 1) } != 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        /// How many processes are in the job and still running.
        pub fn active_processes(&self) -> io::Result<u32> {
            use windows_sys::Win32::System::JobObjects::{
                JobObjectBasicAccountingInformation, QueryInformationJobObject,
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            };
            // SAFETY: plain data the call fills.
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the handle is ours; `info` is the struct this class names.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.0,
                    JobObjectBasicAccountingInformation,
                    &mut info as *mut _ as *mut _,
                    std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(info.ActiveProcesses)
        }
    }

    impl Drop for ProcessJob {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and still open. Closing the last
            // handle kills what is left in the job (kill-on-close).
            unsafe { CloseHandle(self.0) };
        }
    }

    /// An owned process handle, closed on drop.
    struct Proc(HANDLE);

    impl Proc {
        fn open(pid: u32, access: u32) -> io::Result<Self> {
            // SAFETY: OpenProcess takes plain values and returns a handle or null.
            let h = unsafe { OpenProcess(access, 0, pid) };
            if h.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(Proc(h))
            }
        }
    }

    impl Drop for Proc {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and still open.
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn posix_shell() -> std::path::PathBuf {
        use std::path::{Path, PathBuf};
        if let Some(sh) = std::env::var_os("SHELBI_SH").filter(|s| !s.is_empty()) {
            return PathBuf::from(sh);
        }
        // git.exe lives in `<root>\cmd` (installer) or `<root>\bin`; sh.exe in
        // `<root>\bin` and `<root>\usr\bin`.
        let path = std::env::var_os("PATH").unwrap_or_default();
        for dir in std::env::split_paths(&path) {
            if !dir.join("git.exe").is_file() {
                continue;
            }
            let root = match dir.file_name().and_then(|n| n.to_str()) {
                Some(n) if n.eq_ignore_ascii_case("cmd") || n.eq_ignore_ascii_case("bin") => {
                    dir.parent().map(Path::to_path_buf)
                }
                _ => None,
            };
            // `mingw64\bin\git.exe` sits two levels down.
            let root = root.or_else(|| dir.parent().and_then(Path::parent).map(Path::to_path_buf));
            if let Some(root) = root {
                for candidate in [root.join("bin").join("sh.exe"), root.join("usr").join("bin").join("sh.exe")] {
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
        PathBuf::from("sh")
    }

    pub fn pid_alive(pid: u32) -> bool {
        // A process handle is signalled once the process exits. That beats
        // `GetExitCodeProcess == STILL_ACTIVE`, which misreads a process that
        // exited with status 259 as running.
        match Proc::open(pid, PROCESS_SYNCHRONIZE) {
            // SAFETY: the handle is open with SYNCHRONIZE; a zero timeout
            // only polls its state.
            Ok(p) => (unsafe { WaitForSingleObject(p.0, 0) }) == WAIT_TIMEOUT,
            // It exists but belongs to someone we can't inspect.
            Err(e) => e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32),
        }
    }

    /// Signal 0's Unix meaning: report whether `pid` exists, touching nothing.
    fn probe(pid: u32) -> io::Result<()> {
        if super::pid_alive(pid) {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    }

    pub fn send_signal(pid: u32, sig: i32) -> io::Result<()> {
        if sig == 0 {
            return probe(pid);
        }
        let p = Proc::open(pid, PROCESS_TERMINATE)?;
        // SAFETY: the handle is open with terminate rights. Exit code 1, the
        // conventional "killed" status for a Windows console process.
        if unsafe { TerminateProcess(p.0, 1) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn signal_group(pgid: u32, sig: i32) -> io::Result<()> {
        if sig == 0 {
            return probe(pgid);
        }
        // On Unix a caller can't kill itself by group id unless it leads that
        // group; here the pid alone names the tree, so a stale or mistaken
        // record could take this process (and its children) down. Refuse.
        if pgid == std::process::id() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        // Windows has no group signal. The group leader's pid stands for the
        // whole tree it started; taskkill walks and terminates it. It runs by
        // full path so a `taskkill.exe` earlier on PATH (a repo's bin dir, a
        // tool shim) is never the one handed a pid to kill.
        let system_root = std::env::var_os("SystemRoot")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "C:\\Windows".into());
        let taskkill = std::path::Path::new(&system_root).join("System32").join("taskkill.exe");
        let status = Command::new(taskkill)
            .args(["/T", "/F", "/PID", &pgid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
    }

    pub fn detach_command(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    pub fn new_process_group(cmd: &mut Command) {
        // `creation_flags` replaces rather than ORs.
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | no_window_flag());
    }

    /// See [`super::command`].
    pub fn no_console_window(cmd: &mut Command) {
        cmd.creation_flags(no_window_flag());
    }

    /// `CREATE_NO_WINDOW` when this process has no console for a child to
    /// share, else nothing. Asked each time: a process can gain or lose one.
    fn no_window_flag() -> u32 {
        // SAFETY: no arguments. It returns 0 without a console; any console
        // has a code page, one with no window included (for which
        // `GetConsoleWindow` would say null).
        if unsafe { windows_sys::Win32::System::Console::GetConsoleCP() } == 0 {
            CREATE_NO_WINDOW
        } else {
            0
        }
    }

    pub fn spawn_detached(cmd: &mut Command, how: &super::Detached) -> io::Result<DetachedChild> {
        use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;
        // `creation_flags` replaces rather than ORs, so each attempt sets the
        // full set.
        cmd.creation_flags(DETACHED | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(child) => Ok(DetachedChild(Detached::Std(child))),
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                // In a job that forbids breakaway. A Shelbi session's job is
                // left through the session process; any other job keeps it.
                if let Some(parent) = session_parent() {
                    match spawn_under(&parent, cmd, how) {
                        Ok(child) => return Ok(child),
                        Err(e) => tracing::warn!(
                            error = %e,
                            "detached spawn under the session process failed; spawning inside the job"
                        ),
                    }
                }
                cmd.creation_flags(DETACHED);
                cmd.spawn().map(|child| DetachedChild(Detached::Std(child)))
            }
            Err(e) => Err(e),
        }
    }

    const DETACHED: u32 = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;

    /// See [`super::DetachedChild`].
    #[derive(Debug)]
    pub struct DetachedChild(Detached);

    #[derive(Debug)]
    enum Detached {
        /// Spawned by std (outside any job, or inside a job that kept it).
        Std(std::process::Child),
        /// Created by hand under the session process.
        Raw { process: std::os::windows::io::OwnedHandle, pid: u32 },
    }

    impl DetachedChild {
        pub fn id(&self) -> u32 {
            match &self.0 {
                Detached::Std(child) => child.id(),
                Detached::Raw { pid, .. } => *pid,
            }
        }

        pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
            match &mut self.0 {
                Detached::Std(child) => child.try_wait(),
                Detached::Raw { process, .. } => raw_wait(process.as_raw_handle() as HANDLE, 0),
            }
        }

        pub fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
            match &mut self.0 {
                Detached::Std(child) => child.wait(),
                Detached::Raw { process, .. } => {
                    use windows_sys::Win32::System::Threading::INFINITE;
                    raw_wait(process.as_raw_handle() as HANDLE, INFINITE)
                        .map(|status| status.expect("an infinite wait ends with an exit"))
                }
            }
        }
    }

    /// Wait up to `ms` for `process` to exit, then read its exit code. The
    /// handle being signalled is what says it exited, never the code itself:
    /// a process may exit with 259 (`STILL_ACTIVE`).
    fn raw_wait(process: HANDLE, ms: u32) -> io::Result<Option<std::process::ExitStatus>> {
        use std::os::windows::process::ExitStatusExt;
        use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::GetExitCodeProcess;
        // SAFETY: the handle is open with SYNCHRONIZE (a creation handle has
        // all rights).
        match unsafe { WaitForSingleObject(process, ms) } {
            WAIT_OBJECT_0 => {
                let mut code = 0u32;
                // SAFETY: as above, and the out-param is ours.
                if unsafe { GetExitCodeProcess(process, &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(std::process::ExitStatus::from_raw(code)))
            }
            WAIT_FAILED => Err(io::Error::last_os_error()),
            _ => Ok(None),
        }
    }

    /// The session process named by [`super::SESSION_PARENT_ENV`], opened to
    /// create a process under and to copy handles into, when it is still the
    /// process the variable was written for.
    fn session_parent() -> Option<Proc> {
        use windows_sys::Win32::System::Threading::PROCESS_CREATE_PROCESS;
        let value = std::env::var(super::SESSION_PARENT_ENV).ok()?;
        let (pid, start) = value.split_once(':')?;
        let (pid, start): (u32, u64) = (pid.parse().ok()?, start.parse().ok()?);
        if pid <= 4 || pid == std::process::id() {
            return None;
        }
        const PROCESS_DUP_HANDLE: u32 = 0x0040;
        let parent = Proc::open(
            pid,
            PROCESS_CREATE_PROCESS | PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
        )
        .ok()?;
        // Checked on the open handle, so the pid can't be reused in between.
        (start_time_of(parent.0) == Some(start)).then_some(parent)
    }

    /// Handles copied into another process for a child to inherit there,
    /// closed in that process again when dropped (the child holds its own
    /// copies by then, or was never created).
    struct RemoteHandles<'a> {
        process: &'a Proc,
        handles: Vec<HANDLE>,
    }

    impl RemoteHandles<'_> {
        /// Copy `local` into the process, inheritable; returns the copy's value
        /// there.
        fn copy(&mut self, local: HANDLE) -> io::Result<HANDLE> {
            use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
            use windows_sys::Win32::System::Threading::GetCurrentProcess;
            let mut remote: HANDLE = std::ptr::null_mut();
            // SAFETY: `local` is open in this process; the target process
            // handle has PROCESS_DUP_HANDLE.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    local,
                    self.process.0,
                    &mut remote,
                    0,
                    1,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            self.handles.push(remote);
            Ok(remote)
        }
    }

    impl Drop for RemoteHandles<'_> {
        fn drop(&mut self) {
            use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_CLOSE_SOURCE};
            for &h in &self.handles {
                // SAFETY: closes our copy inside the other process; no new
                // handle is made.
                unsafe {
                    DuplicateHandle(
                        self.process.0,
                        h,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        0,
                        0,
                        DUPLICATE_CLOSE_SOURCE,
                    )
                };
            }
        }
    }

    /// Create `cmd` (as [`super::spawn_detached`] set it up, with `how`'s
    /// stdio and environment) as a child of `parent`. It joins `parent`'s jobs,
    /// not this process's, and inherits only its three stdio handles.
    fn spawn_under(parent: &Proc, cmd: &Command, how: &super::Detached) -> io::Result<DetachedChild> {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::{
            CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
            UpdateProcThreadAttribute, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
            LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, STARTF_USESTDHANDLES, STARTUPINFOEXW,
        };

        let mut command_line = command_line(cmd);
        let mut environment = environment_block(cmd, how);
        let cwd = match cmd.get_current_dir() {
            Some(dir) => dir.to_path_buf(),
            None => std::env::current_dir()?,
        };
        let cwd: Vec<u16> = cwd.as_os_str().encode_wide().chain(Some(0)).collect();

        // The child's stdio, copied into the parent: it inherits from there.
        let null = File::options().read(true).write(true).open("NUL")?;
        let mut remote = RemoteHandles { process: parent, handles: Vec::new() };
        let null_remote = remote.copy(null.as_raw_handle() as HANDLE)?;
        let err_remote = match &how.stderr {
            Some(file) => remote.copy(file.as_raw_handle() as HANDLE)?,
            None => null_remote,
        };
        let mut inherit = vec![null_remote];
        if err_remote != null_remote {
            inherit.push(err_remote);
        }

        let mut size = 0usize;
        // SAFETY: a size query; it fails by design and fills `size`.
        unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut size) };
        let mut buf = vec![0u8; size];
        let list = buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: `buf` is the size the query asked for.
        if unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        struct List(LPPROC_THREAD_ATTRIBUTE_LIST);
        impl Drop for List {
            fn drop(&mut self) {
                // SAFETY: initialized above, deleted once.
                unsafe { DeleteProcThreadAttributeList(self.0) };
            }
        }
        let list = List(list);
        let parent_handle: HANDLE = parent.0;
        // SAFETY: the values outlive the CreateProcessW call below
        // (`parent_handle` and `inherit` live to the end of this function).
        unsafe {
            if UpdateProcThreadAttribute(
                list.0,
                0,
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS as usize,
                &parent_handle as *const HANDLE as *const _,
                std::mem::size_of::<HANDLE>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            ) == 0
                || UpdateProcThreadAttribute(
                    list.0,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    inherit.as_ptr() as *const _,
                    inherit.len() * std::mem::size_of::<HANDLE>(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }

        // SAFETY: plain data.
        let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = null_remote;
        si.StartupInfo.hStdOutput = null_remote;
        si.StartupInfo.hStdError = err_remote;
        si.lpAttributeList = list.0;
        // SAFETY: plain data the call fills.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: every buffer is NUL-terminated and alive for the call; the
        // stdio handles are valid in the parent, where inheritance reads them.
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | DETACHED,
                environment.as_mut_ptr() as *const _,
                cwd.as_ptr(),
                &si.StartupInfo,
                &mut pi,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both handles are new and ours.
        unsafe { CloseHandle(pi.hThread) };
        let process = unsafe { OwnedHandle::from_raw_handle(pi.hProcess as _) };
        Ok(DetachedChild(Detached::Raw { process, pid: pi.dwProcessId }))
    }

    /// The process start time behind an open handle (as [`process_start_time`]).
    fn start_time_of(process: HANDLE) -> Option<u64> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: the handle is open with query rights; the out-params are ours.
        if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
            return None;
        }
        Some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
    }

    /// `cmd`'s program and arguments as one Windows command line, quoted the
    /// way the C runtime splits it back (as std quotes them).
    pub(super) fn command_line(cmd: &Command) -> Vec<u16> {
        let mut line = Vec::new();
        push_quoted(&mut line, cmd.get_program(), true);
        for arg in cmd.get_args() {
            line.push(b' ' as u16);
            push_quoted(&mut line, arg, false);
        }
        line.push(0);
        line
    }

    fn push_quoted(line: &mut Vec<u16>, arg: &std::ffi::OsStr, force: bool) {
        let wide: Vec<u16> = arg.encode_wide().collect();
        let needs = force
            || wide.is_empty()
            || wide.iter().any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'"' as u16);
        if !needs {
            line.extend_from_slice(&wide);
            return;
        }
        line.push(b'"' as u16);
        let mut backslashes = 0usize;
        for &c in &wide {
            if c == b'\\' as u16 {
                backslashes += 1;
            } else {
                if c == b'"' as u16 {
                    // Each backslash before a quote, and the quote, escaped.
                    line.extend(std::iter::repeat_n(b'\\' as u16, backslashes + 1));
                }
                backslashes = 0;
            }
            line.push(c);
        }
        // Backslashes before the closing quote, doubled.
        line.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
        line.push(b'"' as u16);
    }

    /// The child's environment block: `how`'s whole environment, or this
    /// process's with `cmd`'s changes; without [`super::SESSION_PARENT_ENV`],
    /// which names a parent only for processes inside that session's job.
    fn environment_block(cmd: &Command, how: &super::Detached) -> Vec<u16> {
        use std::collections::BTreeMap;
        use std::ffi::OsString;
        // Windows variable names are case-insensitive; keyed by upper case.
        let mut vars: BTreeMap<String, (OsString, OsString)> = BTreeMap::new();
        let key = |k: &std::ffi::OsStr| k.to_string_lossy().to_uppercase();
        if how.env.is_none() {
            for (k, v) in std::env::vars_os() {
                vars.insert(key(&k), (k, v));
            }
        }
        for (k, v) in cmd.get_envs() {
            match v {
                Some(v) => vars.insert(key(k), (k.to_os_string(), v.to_os_string())),
                None => vars.remove(&key(k)),
            };
        }
        vars.remove(&super::SESSION_PARENT_ENV.to_uppercase());
        let mut block = Vec::new();
        for (k, v) in vars.values() {
            block.extend(k.encode_wide());
            block.push(b'=' as u16);
            block.extend(v.encode_wide());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }

    pub fn user_tag() -> String {
        std::env::var("USERNAME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect())
            .unwrap_or_else(|| "user".to_string())
    }

    pub fn is_root() -> bool {
        // Elevation doesn't change where Shelbi keeps its state on Windows, and
        // the Unix callers only use this to refuse running as root.
        false
    }

    pub fn hostname() -> Option<String> {
        std::env::var("COMPUTERNAME").ok().filter(|s| !s.is_empty())
    }

    pub fn lock_file(file: &File, kind: LockKind, block: bool) -> io::Result<bool> {
        let mut flags = 0;
        if kind == LockKind::Exclusive {
            flags |= LOCKFILE_EXCLUSIVE_LOCK;
        }
        if !block {
            flags |= LOCKFILE_FAIL_IMMEDIATELY;
        }
        // SAFETY: OVERLAPPED is plain data; zero means offset 0. The handle is
        // valid for the call's duration.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        let ok = unsafe { LockFileEx(file.as_raw_handle() as HANDLE, flags, 0, u32::MAX, u32::MAX, &mut ov) };
        if ok != 0 {
            return Ok(true);
        }
        // SAFETY: reads this thread's last-error value.
        let code = unsafe { GetLastError() };
        if !block && code == ERROR_LOCK_VIOLATION {
            Ok(false)
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    pub fn unlock_file(file: &File) -> io::Result<()> {
        // SAFETY: as in `lock_file`.
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        if unsafe { UnlockFileEx(file.as_raw_handle() as HANDLE, 0, u32::MAX, u32::MAX, &mut ov) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn with_umask<T>(_mask: u32, f: impl FnOnce() -> T) -> T {
        f()
    }

    pub fn disk_space(path: &std::path::Path) -> io::Result<(u64, u64)> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: `wide` is NUL-terminated; the out-params are ours.
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) } != 0 {
            Ok((avail, total))
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn is_fd_exhaustion(err: &io::Error) -> bool {
        // WSAEMFILE: too many open sockets.
        err.raw_os_error() == Some(10024)
    }

    pub fn process_start_time(pid: u32) -> Option<u64> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetProcessTimes;
        let p = Proc::open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: the handle is open with query rights; the out-params are ours.
        if unsafe { GetProcessTimes(p.0, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
            return None;
        }
        Some(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
    }

    pub fn boot_time() -> Option<std::time::SystemTime> {
        // SAFETY: takes nothing and can't fail.
        let up = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_millis(up))
    }

    pub fn file_identity(file: &File) -> io::Result<(u64, u64)> {
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        // SAFETY: plain data the call fills; the handle is valid for the call.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        Ok((info.dwVolumeSerialNumber as u64, index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_fill_the_buffer_and_differ() {
        let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
        random_bytes(&mut a).unwrap();
        random_bytes(&mut b).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, [0u8; 32]);
    }

    /// A detached child (the hub the desktop app starts from a GCD thread)
    /// starts with nothing blocked, though the thread starting it blocks
    /// SIGTERM.
    #[cfg(unix)]
    #[test]
    fn a_detached_child_can_be_sent_a_signal_its_launcher_blocks() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::thread::spawn(|| {
            // SAFETY: plain mask calls on this thread, which ends here.
            unsafe {
                let mut term: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut term);
                libc::sigaddset(&mut term, libc::SIGTERM);
                libc::pthread_sigmask(libc::SIG_BLOCK, &term, std::ptr::null_mut());
            }
            let mut cmd = command("sleep");
            cmd.arg("300");
            spawn_detached(&mut cmd, Detached::new()).unwrap()
        })
        .join()
        .unwrap();
        send_signal(child.id(), signal::SIGTERM).unwrap();
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > crate::TEST_WAIT {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the child never heard SIGTERM");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(status.signal(), Some(signal::SIGTERM));
    }

    #[test]
    fn this_process_is_alive() {
        assert!(pid_alive(std::process::id()));
    }

    #[test]
    fn pid_zero_is_never_alive() {
        assert!(!pid_alive(0));
    }

    #[test]
    fn an_exclusive_lock_excludes_a_second_handle() {
        let dir = std::env::temp_dir().join(format!("shelbi-lock-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lock");
        let a = File::create(&path).unwrap();
        let b = File::options().read(true).write(true).open(&path).unwrap();
        assert!(try_lock_file(&a, LockKind::Exclusive).unwrap());
        assert!(!try_lock_file(&b, LockKind::Exclusive).unwrap());
        unlock_file(&a).unwrap();
        assert!(try_lock_file(&b, LockKind::Exclusive).unwrap());
        drop((a, b));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_identity_follows_the_file_not_the_path() {
        let dir = std::env::temp_dir().join(format!("shelbi-ident-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f");
        let a = File::create(&path).unwrap();
        let a2 = File::open(&path).unwrap();
        assert_eq!(file_identity(&a).unwrap(), file_identity(&a2).unwrap());
        let moved = dir.join("g");
        drop((a, a2));
        std::fs::rename(&path, &moved).unwrap();
        let old = File::open(&moved).unwrap();
        let new = File::create(&path).unwrap();
        assert_ne!(file_identity(&old).unwrap(), file_identity(&new).unwrap());
        drop((old, new));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn this_process_has_a_stable_start_time() {
        let a = process_start_time(std::process::id()).expect("own start time");
        assert_eq!(Some(a), process_start_time(std::process::id()));
    }

    #[test]
    fn this_machine_started_before_this_process_did() {
        let booted = boot_time().expect("a boot time");
        let up = booted.elapsed().expect("in the past");
        // A clock or a unit read wrong would put it in 1970.
        assert!(up < std::time::Duration::from_secs(20 * 365 * 24 * 3600), "{up:?}");
    }

    #[test]
    fn signal_zero_probes_without_touching() {
        // Signalling ourselves with 0 must report "alive" and leave us running.
        assert!(send_signal(std::process::id(), 0).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn group_signal_refuses_own_pid() {
        let err = signal_group(std::process::id(), signal::SIGKILL).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(signal_group(std::process::id(), 0).is_ok(), "0 is a probe, not a kill");
    }

    /// What [`a_child_of_a_process_without_a_console_gets_no_window`] runs, as
    /// `SHELBI_TEST_CONSOLE_HELPER` says: `report` prints whether it has a
    /// console and a console window; the others start a `report` of their own.
    #[cfg(windows)]
    #[test]
    #[ignore = "a helper, run by another test"]
    fn console_helper() {
        use windows_sys::Win32::System::Console::{GetConsoleCP, GetConsoleWindow};
        let Ok(mode) = std::env::var("SHELBI_TEST_CONSOLE_HELPER") else {
            return;
        };
        if mode == "report" {
            // SAFETY: neither takes an argument.
            let (console, window) = unsafe { (GetConsoleCP() != 0, !GetConsoleWindow().is_null()) };
            println!("console={console} window={window}");
            return;
        }
        // SAFETY: no arguments.
        assert_eq!(unsafe { GetConsoleCP() }, 0, "the helper was started without a console");
        let mut cmd = command(std::env::current_exe().unwrap());
        if mode == "group" {
            new_process_group(&mut cmd);
        }
        let out = console_helper_args(&mut cmd, "report").output().unwrap();
        print!("{}", String::from_utf8_lossy(&out.stdout));
    }

    #[cfg(windows)]
    fn console_helper_args<'a>(cmd: &'a mut Command, mode: &str) -> &'a mut Command {
        cmd.args(["--exact", "platform::tests::console_helper", "--ignored", "--nocapture"])
            .env("SHELBI_TEST_CONSOLE_HELPER", mode)
    }

    /// The desktop app's case: no console of its own, so a console child would
    /// open one on screen.
    #[cfg(windows)]
    #[test]
    fn a_child_of_a_process_without_a_console_gets_no_window() {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
        for mode in ["plain", "group"] {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.creation_flags(DETACHED_PROCESS);
            let out = console_helper_args(&mut cmd, mode).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(text.contains("console=true window=false"), "{mode}: {text}");
        }
    }

    /// Wait up to ten seconds for `done`.
    #[cfg(windows)]
    fn eventually(mut done: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !done() {
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        true
    }

    /// A grandchild whose parent already exited (no parent-pid link leads to
    /// it any more) still goes when the job is terminated.
    #[cfg(windows)]
    #[test]
    fn a_process_job_reaches_an_orphaned_grandchild() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;
        use std::process::Stdio;
        let job = ProcessJob::new().unwrap();
        // `cmd` waits for its input, so it joins before it starts anything.
        let mut parent = Command::new("cmd")
            .arg("/Q")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        job.assign(parent.as_raw_handle()).unwrap();
        {
            let stdin = parent.stdin.as_mut().unwrap();
            writeln!(stdin, "start /B ping -n 60 127.0.0.1 >NUL").unwrap();
            writeln!(stdin, "exit").unwrap();
        }
        assert!(parent.wait().unwrap().success());
        assert!(
            eventually(|| job.active_processes().unwrap() == 1),
            "the grandchild outlived its parent, in the job"
        );
        job.terminate().unwrap();
        assert!(eventually(|| job.active_processes().unwrap() == 0), "the job is empty");
    }

    /// What [`a_detached_spawn_from_inside_a_session_job_outlives_the_job`]
    /// runs inside the job: when told to, waits for its go-ahead on stdin
    /// (by then it is in the job), starts a detached `ping` and prints its
    /// pid. A plain run of the suite does nothing here.
    #[cfg(windows)]
    #[test]
    #[ignore = "a helper, run by another test"]
    fn detached_spawn_helper() {
        if std::env::var_os("SHELBI_TEST_DETACH_HELPER").is_none() {
            return;
        }
        let mut go = String::new();
        std::io::stdin().read_line(&mut go).unwrap();
        if let Some(path) = std::env::var_os("SHELBI_TEST_DETACH_STDERR") {
            // A short child writing its one variable to the stderr file.
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "echo %ONLY_VAR% %PATH%x 1>&2"]);
            let how = Detached::new()
                .env([("ONLY_VAR", "from the spawn"), ("SystemRoot", "C:\\Windows")])
                .stderr(File::create(path).unwrap());
            let mut child = spawn_detached(&mut cmd, how).unwrap();
            println!("detached pid {}", child.id());
            child.wait().unwrap();
            return;
        }
        let mut cmd = Command::new("ping");
        cmd.args(["-n", "60", "127.0.0.1"]);
        let child = spawn_detached(&mut cmd, Detached::new()).unwrap();
        println!("detached pid {}", child.id());
    }

    /// The pid [`detached_spawn_helper`] printed, once it has exited. Read a
    /// line at a time: a child std spawned inherits the helper's stdout pipe,
    /// so the pipe's end only comes when the ping's does.
    #[cfg(windows)]
    fn detached_pid(helper: &mut std::process::Child) -> u32 {
        use std::io::BufRead;
        let stdout = std::io::BufReader::new(helper.stdout.take().unwrap());
        let mut seen = Vec::new();
        for line in stdout.lines() {
            let line = line.unwrap();
            if let Some(pid) = line.strip_prefix("detached pid ").and_then(|p| p.trim().parse().ok()) {
                helper.wait().unwrap();
                return pid;
            }
            seen.push(line);
        }
        panic!("no detached pid in {seen:?}");
    }

    /// A session's job forbids breakaway, yet a session or hub daemon an
    /// agent starts must outlive that session: `spawn_detached` creates it
    /// under the session process (here, this test), outside the job.
    #[cfg(windows)]
    #[test]
    fn a_detached_spawn_from_inside_a_session_job_outlives_the_job() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;
        use std::process::Stdio;
        let job = ProcessJob::new().unwrap();
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "platform::tests::detached_spawn_helper", "--ignored", "--nocapture"])
            .env("SHELBI_TEST_DETACH_HELPER", "1")
            .env(SESSION_PARENT_ENV, session_parent_value().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        job.assign(helper.as_raw_handle()).unwrap();
        writeln!(helper.stdin.take().unwrap(), "go").unwrap();
        let pid = detached_pid(&mut helper);
        let start = process_start_time(pid).expect("the detached child is running");
        drop(job);
        std::thread::sleep(std::time::Duration::from_millis(500));
        let survived = process_start_time(pid) == Some(start);
        let _ = send_signal(pid, signal::SIGKILL);
        assert!(survived, "the detached child outlived the job it was started from");
    }

    /// A child created under the session parent still gets the stderr file
    /// and exactly the environment it was given.
    #[cfg(windows)]
    #[test]
    fn a_detached_spawn_under_the_session_keeps_its_stderr_and_env() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;
        use std::process::Stdio;
        let dir = std::env::temp_dir().join(format!("shelbi-detach-err-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("stderr.log");
        let job = ProcessJob::new().unwrap();
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "platform::tests::detached_spawn_helper", "--ignored", "--nocapture"])
            .env("SHELBI_TEST_DETACH_HELPER", "1")
            .env("SHELBI_TEST_DETACH_STDERR", &log)
            .env(SESSION_PARENT_ENV, session_parent_value().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        job.assign(helper.as_raw_handle()).unwrap();
        writeln!(helper.stdin.take().unwrap(), "go").unwrap();
        detached_pid(&mut helper);
        let text = std::fs::read_to_string(&log).unwrap();
        // `%PATH%` stays literal: the variable isn't set in that environment.
        assert_eq!(text.trim(), "from the spawn %PATH%x");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without a session parent, a spawn inside a job that forbids breakaway
    /// stays in the job, as before: nothing else can take it out.
    #[cfg(windows)]
    #[test]
    fn a_detached_spawn_inside_a_foreign_job_stays_in_it() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;
        use std::process::Stdio;
        let job = ProcessJob::new().unwrap();
        let mut helper = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "platform::tests::detached_spawn_helper", "--ignored", "--nocapture"])
            .env("SHELBI_TEST_DETACH_HELPER", "1")
            .env_remove(SESSION_PARENT_ENV)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        job.assign(helper.as_raw_handle()).unwrap();
        writeln!(helper.stdin.take().unwrap(), "go").unwrap();
        let pid = detached_pid(&mut helper);
        // The ping, and the hidden console host its console comes with.
        assert!(job.active_processes().unwrap() >= 1, "the ping is in the job");
        let start = process_start_time(pid);
        drop(job);
        assert!(
            eventually(|| process_start_time(pid) != start),
            "closing the job ended the ping"
        );
    }

    #[cfg(windows)]
    #[test]
    fn command_lines_quote_as_the_c_runtime_splits_them() {
        let mut cmd = Command::new(r"C:\Program Files\x.exe");
        cmd.args(["plain", "two words", "", r#"say "hi""#, r"trail\", r"C:\dir\"]);
        let line = String::from_utf16(&imp::command_line(&cmd)).unwrap();
        assert_eq!(
            line.trim_end_matches('\0'),
            r#""C:\Program Files\x.exe" plain "two words" "" "say \"hi\"" trail\ C:\dir\"#
        );
    }

    #[cfg(windows)]
    #[test]
    fn dropping_a_process_job_ends_what_is_in_it() {
        use std::os::windows::io::AsRawHandle;
        let job = ProcessJob::new().unwrap();
        let mut child = Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        job.assign(child.as_raw_handle()).unwrap();
        let start = std::time::Instant::now();
        drop(job);
        // Kill-on-close's exit code isn't ours to choose; the timing shows it.
        child.wait().unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(30), "kill-on-close ended the child");
    }

    #[cfg(windows)]
    #[test]
    fn a_child_that_exited_259_is_not_alive() {
        // 259 is STILL_ACTIVE; an exit-code check would call this child alive.
        let mut child = Command::new("cmd").args(["/C", "exit 259"]).spawn().unwrap();
        let pid = child.id();
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(259));
        // `child` still holds its handle, so the pid can't be reused yet.
        assert!(!pid_alive(pid));
    }

    #[test]
    fn a_reaped_child_is_not_alive() {
        #[cfg(unix)]
        let mut child = Command::new("true").spawn().unwrap();
        #[cfg(windows)]
        let mut child = Command::new("cmd").args(["/C", "exit 0"]).spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!pid_alive(pid));
    }
}
