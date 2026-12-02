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
//!   keeps its Unix meaning of "probe, don't touch".
//! * **Detaching** a spawn means a new process group with no console window
//!   (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`), the nearest analogue of
//!   `setsid`: the child outlives its launcher and gets no console Ctrl+C.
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

/// `std::fs::canonicalize`, minus Windows' verbatim prefix.
///
/// On Windows std returns `\\?\C:\...`, a form git, `sh` and most tools can't
/// read (git fails with "unknown error occurred while reading the configuration
/// files"). This returns the plain `C:\...` form whenever it means the same
/// path. On Unix it is std's call unchanged.
pub fn canonicalize(path: impl AsRef<std::path::Path>) -> io::Result<std::path::PathBuf> {
    dunce::canonicalize(path)
}

/// A [`Command`] that runs `line` through [`posix_shell`] (`sh -c line`).
pub fn sh_command(line: &str) -> Command {
    let mut cmd = Command::new(posix_shell());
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
/// replacement if this ever needs to be exact.
pub fn signal_group(pgid: u32, sig: i32) -> io::Result<()> {
    if pgid <= 1 {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    imp::signal_group(pgid, sig)
}

/// Fully detach a child from this process: its own session (Unix `setsid`) or
/// its own process group with no console window (Windows). It survives the
/// launcher's exit and never receives the launcher's terminal signals.
pub fn detach_command(cmd: &mut Command) {
    imp::detach_command(cmd)
}

/// [`detach_command`] and spawn, for a child that must outlive its launcher
/// (a session, the hub daemon, its watchdog).
///
/// On Windows, a launcher inside a kill-on-close job object (some terminals,
/// CI runners, IDEs) would take every child down with it when it exits, so the
/// spawn first asks to leave the job (`CREATE_BREAKAWAY_FROM_JOB`). A job that
/// forbids breakaway refuses that spawn with access denied; then it is retried
/// inside the job, which is the best that job allows. On Unix this is
/// [`detach_command`] plus `spawn`.
pub fn spawn_detached(cmd: &mut Command) -> io::Result<std::process::Child> {
    detach_command(cmd);
    imp::spawn_detached(cmd)
}

/// Put a child in a new process group it leads (Unix `process_group(0)`,
/// Windows `CREATE_NEW_PROCESS_GROUP`) so [`signal_group`] reaches its helpers.
pub fn new_process_group(cmd: &mut Command) {
    imp::new_process_group(cmd)
}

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

    pub fn detach_command(cmd: &mut Command) {
        // SAFETY: setsid(2) is async-signal-safe and touches no shared state;
        // it runs in the forked child before exec.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    pub fn new_process_group(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub fn spawn_detached(cmd: &mut Command) -> io::Result<std::process::Child> {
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
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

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
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }

    pub fn spawn_detached(cmd: &mut Command) -> io::Result<std::process::Child> {
        use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;
        const DETACHED: u32 = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        // `creation_flags` replaces rather than ORs, so each attempt sets the
        // full set.
        cmd.creation_flags(DETACHED | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                cmd.creation_flags(DETACHED);
                cmd.spawn()
            }
            other => other,
        }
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
