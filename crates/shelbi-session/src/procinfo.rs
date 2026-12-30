//! Best-effort lookups of other processes: a command, for forensics, a
//! working directory, for the session's live `cwd` answer, and a program's
//! name, for the one in the terminal's foreground.
//!
//! A session host records who signalled it in `exit.json` (see
//! [`crate::session`]). The kernel hands the handler only a pid; this resolves
//! it to something a human can act on while the sender may still be alive. It
//! never fails loudly: a sender that already exited (a `pkill` is gone within
//! milliseconds) or a platform without a lookup just yields `None`, and the pid
//! alone is still recorded.

/// Upper bound on the recorded command, so a sender with a huge argv (an agent
/// launched with its whole prompt inline) can't bloat `exit.json`.
const MAX_COMMAND_LEN: usize = 300;

/// The command of process `pid`: its argv joined by spaces on Linux, its
/// executable path on macOS and Windows. `None` when the process is gone or
/// unreadable.
pub fn process_command(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let cmd = lookup(pid)?;
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    Some(truncate(cmd, MAX_COMMAND_LEN))
}

#[cfg(target_os = "linux")]
fn lookup(pid: i32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = raw
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    Some(args.join(" "))
}

#[cfg(target_os = "macos")]
fn lookup(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `proc_pidpath` writes at most `buf.len()` bytes into a buffer we
    // own and returns the length written (<= 0 on failure).
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(windows)]
fn lookup(pid: i32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: OpenProcess takes plain values and returns a handle or null.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 32 * 1024];
    let mut len = buf.len() as u32;
    // SAFETY: the handle is open with query rights; `buf` is ours and `len`
    // holds its capacity in u16s, which the call overwrites with the length.
    let ok = unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
    // SAFETY: the handle is ours and still open.
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn lookup(_pid: i32) -> Option<String> {
    None
}

/// The foreground process group of the terminal behind `fd` (a PTY master):
/// `tcgetpgrp`. `None` when the call fails (no controlling session yet, or the
/// PTY closed).
/// Always `None` on Windows: a ConPTY has no foreground process group.
#[cfg(windows)]
pub fn foreground_pgrp(_fd: crate::cwd::MasterFd) -> Option<i32> {
    None
}

/// The foreground process group of the terminal behind `fd` (a PTY master):
/// `tcgetpgrp`. `None` when the call fails (no controlling session yet, or the
/// PTY closed).
#[cfg(unix)]
pub fn foreground_pgrp(fd: crate::cwd::MasterFd) -> Option<i32> {
    if fd < 0 {
        return None;
    }
    // SAFETY: `tcgetpgrp` only reads the terminal's state; an invalid or
    // non-terminal fd makes it return -1, which is handled.
    let pgrp = unsafe { libc::tcgetpgrp(fd) };
    (pgrp > 0).then_some(pgrp)
}

/// What process `pid` was run as: its `argv[0]`. `None` when the process is
/// gone, unreadable (another user's, on macOS), or the platform has no lookup.
pub fn process_argv0(pid: i32) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    argv0_lookup(pid).filter(|a| !a.is_empty())
}

#[cfg(target_os = "linux")]
fn argv0_lookup(pid: i32) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv0 = raw.split(|b| *b == 0).next()?;
    Some(String::from_utf8_lossy(argv0).into_owned())
}

#[cfg(target_os = "macos")]
fn argv0_lookup(pid: i32) -> Option<String> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut sysctl = |buf: *mut libc::c_void, len: &mut libc::size_t| {
        // SAFETY: `mib` holds three ints; the kernel writes at most `*len`
        // bytes to `buf` (none when it is null, where it only says how many
        // there are) and puts what it wrote in `*len`.
        unsafe { libc::sysctl(mib.as_mut_ptr(), 3, buf, len, std::ptr::null_mut(), 0) == 0 }
    };
    let mut len: libc::size_t = 0;
    if !sysctl(std::ptr::null_mut(), &mut len) || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len];
    if !sysctl(buf.as_mut_ptr().cast(), &mut len) {
        return None;
    }
    buf.truncate(len);
    argv0_in(&buf)
}

/// The `argv[0]` in a `KERN_PROCARGS2` answer: a native-endian `argc`, the
/// path that was executed, NULs up to a word boundary, then the arguments.
#[cfg(target_os = "macos")]
fn argv0_in(answer: &[u8]) -> Option<String> {
    let (argc, rest) = answer.split_first_chunk::<4>()?;
    if i32::from_ne_bytes(*argc) < 1 {
        return None;
    }
    let rest = &rest[rest.iter().position(|b| *b == 0)?..];
    let args = &rest[rest.iter().position(|b| *b != 0)?..];
    let argv0 = args.split(|b| *b == 0).next()?;
    Some(String::from_utf8_lossy(argv0).into_owned())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn argv0_lookup(_pid: i32) -> Option<String> {
    None
}

/// The executable file of process `pid`, links followed. `None` when the
/// process is gone, unreadable (another user's, on Linux), or the platform
/// has no lookup.
pub fn process_exe(pid: i32) -> Option<std::path::PathBuf> {
    if pid <= 0 {
        return None;
    }
    exe_lookup(pid).filter(|p| !p.as_os_str().is_empty())
}

#[cfg(target_os = "linux")]
fn exe_lookup(pid: i32) -> Option<std::path::PathBuf> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    // How the kernel marks a file that was replaced under its program (an
    // update).
    match exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
        Some(path) => Some(path.into()),
        None => Some(exe),
    }
}

#[cfg(not(target_os = "linux"))]
fn exe_lookup(pid: i32) -> Option<std::path::PathBuf> {
    lookup(pid).map(Into::into)
}

/// The processes in group `pgrp`, in no order. Empty when it has none, or the
/// platform has no lookup.
pub fn group_members(pgrp: i32) -> Vec<i32> {
    if pgrp <= 0 {
        return Vec::new();
    }
    members_lookup(pgrp)
}

#[cfg(target_os = "linux")]
fn members_lookup(pgrp: i32) -> Vec<i32> {
    let Ok(all) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    all.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            group_in_stat(&stat) == Some(pgrp)
        })
        .collect()
}

/// The process group in a `/proc/<pid>/stat` line: `pid (comm) state ppid
/// pgrp ...`, where the command may have spaces and parentheses of its own.
#[cfg(target_os = "linux")]
fn group_in_stat(stat: &str) -> Option<i32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(2)?.parse().ok()
}

#[cfg(target_os = "macos")]
fn members_lookup(pgrp: i32) -> Vec<i32> {
    let mut pids = vec![0i32; 64];
    let size = std::mem::size_of_val(&pids[..]) as libc::c_int;
    // SAFETY: `proc_listpgrppids` writes at most `size` bytes of pids into a
    // buffer we own; the slots it leaves stay 0.
    if unsafe { libc::proc_listpgrppids(pgrp, pids.as_mut_ptr().cast(), size) } <= 0 {
        return Vec::new();
    }
    pids.retain(|pid| *pid > 0);
    pids
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn members_lookup(_pgrp: i32) -> Vec<i32> {
    Vec::new()
}

/// The current working directory of process `pid`: `/proc/<pid>/cwd` on
/// Linux, `proc_pidinfo(PROC_PIDVNODEPATHINFO)` on macOS. `None` when the
/// process is gone, unreadable, or the platform has no lookup.
pub fn process_cwd(pid: i32) -> Option<std::path::PathBuf> {
    if pid <= 0 {
        return None;
    }
    let dir = cwd_lookup(pid)?;
    dir.is_absolute().then_some(dir)
}

#[cfg(target_os = "linux")]
fn cwd_lookup(pid: i32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "macos")]
fn cwd_lookup(pid: i32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: `proc_pidinfo` writes at most `size` bytes into the zeroed buffer
    // we own and returns how many it wrote; anything short of a whole struct is
    // treated as failure before the buffer is read.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    // SAFETY: fully written above (and zeroed before that).
    let info = unsafe { info.assume_init() };
    // `vip_path` is a NUL-terminated MAXPATHLEN buffer, declared by libc as
    // nested arrays; read it as one flat run of bytes.
    let raw = &info.pvi_cdir.vip_path;
    // SAFETY: `[[c_char; 32]; 32]` is 1024 contiguous `c_char`s.
    let bytes: &[u8] = unsafe {
        std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), std::mem::size_of_val(raw))
    };
    let len = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    if len == 0 {
        return None;
    }
    Some(std::ffi::OsStr::from_bytes(&bytes[..len]).into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn cwd_lookup(_pid: i32) -> Option<std::path::PathBuf> {
    None
}

/// The process on the other end of a local socket, `None` when the kernel
/// doesn't say. Always `None` on Windows.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn peer_pid(stream: &shelbi_core::platform::ipc::UnixStream) -> Option<i32> {
    use std::os::unix::io::AsRawFd;

    #[cfg(target_os = "linux")]
    let (level, option, mut value) =
        (libc::SOL_SOCKET, libc::SO_PEERCRED, libc::ucred { pid: 0, uid: 0, gid: 0 });
    #[cfg(target_os = "macos")]
    let (level, option, mut value) = (libc::SOL_LOCAL, libc::LOCAL_PEERPID, 0 as libc::pid_t);
    let size = std::mem::size_of_val(&value) as libc::socklen_t;
    let mut len = size;
    // SAFETY: the descriptor is open for as long as `stream` is borrowed, and
    // the kernel writes at most `len` bytes into `value`, which is ours.
    let ok = unsafe {
        libc::getsockopt(stream.as_raw_fd(), level, option, std::ptr::from_mut(&mut value).cast(), &mut len)
    };
    #[cfg(target_os = "linux")]
    let pid = value.pid;
    #[cfg(target_os = "macos")]
    let pid = value;
    (ok == 0 && len == size && pid > 0).then_some(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn peer_pid(_stream: &shelbi_core::platform::ipc::UnixStream) -> Option<i32> {
    None
}

/// How far up from a process [`runs_under`] looks.
#[cfg(unix)]
const MAX_ANCESTORS: usize = 64;

/// Whether process `pid` belongs to the terminal whose child is `root` (the
/// leader of its session): it is in that session, or descends from `root` (an
/// agent starts its commands in sessions of their own). A `pid` nobody could
/// tell doesn't.
#[cfg(unix)]
pub fn runs_under(pid: Option<i32>, root: i32) -> bool {
    let Some(pid) = pid.filter(|pid| *pid > 0 && root > 1) else {
        return false;
    };
    // SAFETY: `getsid` takes a plain pid and returns -1 for one that is gone.
    if unsafe { libc::getsid(pid) } == root {
        return true;
    }
    std::iter::successors(Some(pid), |pid| parent_pid(*pid).filter(|parent| *parent > 1))
        .take(MAX_ANCESTORS)
        .any(|pid| pid == root)
}

/// Windows doesn't say who is on the other end of a socket: whoever can open
/// this one (it is in the user's own folder) is taken at their word.
#[cfg(windows)]
pub fn runs_under(_pid: Option<i32>, _root: i32) -> bool {
    true
}

#[cfg(target_os = "linux")]
fn parent_pid(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (command) state ppid ...`, and the command can hold anything.
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "macos")]
fn parent_pid(pid: i32) -> Option<i32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `proc_pidinfo` writes at most `size` bytes into the zeroed buffer
    // we own and returns how many it wrote; anything short of a whole struct is
    // treated as failure before the buffer is read.
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
    if n != size {
        return None;
    }
    // SAFETY: fully written above (and zeroed before that).
    i32::try_from(unsafe { info.assume_init() }.pbi_ppid).ok()
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn parent_pid(_pid: i32) -> Option<i32> {
    None
}

/// Cut `s` to at most `max` bytes on a char boundary, marking the cut.
fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_our_own_command() {
        let cmd = process_command(std::process::id() as i32).expect("own command");
        assert!(!cmd.is_empty());
    }

    #[test]
    fn unknown_and_sentinel_pids_resolve_to_none() {
        assert_eq!(process_command(0), None);
        assert_eq!(process_command(-1), None);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))] // the only platforms with a lookup
    fn resolves_our_own_cwd() {
        let ours = std::env::current_dir().unwrap();
        let found = process_cwd(std::process::id() as i32).expect("own cwd");
        assert_eq!(
            found.canonicalize().unwrap(),
            ours.canonicalize().unwrap()
        );
        assert_eq!(process_cwd(0), None);
        assert_eq!(process_cwd(-1), None);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))] // the only platforms with a lookup
    fn resolves_our_own_program_and_group() {
        let us = std::process::id() as i32;
        assert_eq!(process_argv0(us), std::env::args().next());
        let exe = std::env::current_exe().unwrap();
        assert_eq!(process_exe(us).and_then(|p| p.canonicalize().ok()), exe.canonicalize().ok());
        // SAFETY: reads this process's own group.
        assert!(group_members(unsafe { libc::getpgrp() }).contains(&us));
        for nobody in [0, -1] {
            assert_eq!(process_argv0(nobody), None);
            assert_eq!(process_exe(nobody), None);
            assert!(group_members(nobody).is_empty());
        }
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn argv0_is_read_past_the_executed_path() {
        let answer = |argc: i32, rest: &[u8]| [&argc.to_ne_bytes()[..], rest].concat();
        assert_eq!(argv0_in(&answer(2, b"/usr/bin/vim\0\0\0\0vi\0notes.md\0HOME=/me\0")), Some("vi".into()));
        assert_eq!(argv0_in(&answer(0, b"/usr/bin/vim\0\0HOME=/me\0")), None);
        assert_eq!(argv0_in(b"\x01"), None);
        assert_eq!(argv0_in(&answer(1, b"/usr/bin/vim")), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_group_is_read_past_any_command() {
        assert_eq!(group_in_stat("42 (less) S 40 41 40 34816 41 4194304"), Some(41));
        assert_eq!(group_in_stat("42 (a) b (c)) R 40 41 40"), Some(41));
        assert_eq!(group_in_stat(""), None);
    }

    #[test]
    #[cfg(unix)]
    fn a_descriptor_that_is_not_a_terminal_has_no_foreground_group() {
        let file = tempfile::tempfile().unwrap();
        use std::os::unix::io::AsRawFd;
        assert_eq!(foreground_pgrp(file.as_raw_fd()), None);
        assert_eq!(foreground_pgrp(-1), None);
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_process_belongs_to_the_terminal_it_descends_from() {
        use std::os::unix::process::CommandExt;
        let ours = std::process::id() as i32;
        let (one, two) = shelbi_core::platform::ipc::UnixStream::pair().unwrap();
        assert_eq!(peer_pid(&one), Some(ours));
        drop(two);
        // In a session of its own, as an agent's commands are.
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        // SAFETY: `setsid` is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            })
        };
        let mut child = command.spawn().unwrap();
        let pid = child.id() as i32;
        assert!(runs_under(Some(pid), ours), "a descendant");
        assert!(runs_under(Some(pid), pid), "the child itself");
        assert!(!runs_under(Some(ours), pid), "its parent isn't in it");
        assert!(!runs_under(None, ours));
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn truncate_cuts_on_a_char_boundary() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 3), "abc…");
        // 'é' is two bytes; a cut inside it backs off to the boundary.
        assert_eq!(truncate("aé", 2), "a…");
    }
}
