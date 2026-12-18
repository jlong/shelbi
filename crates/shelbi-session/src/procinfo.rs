//! Best-effort lookups of other processes: a command, for forensics, and a
//! working directory, for the session's live `cwd` answer.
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
    #[cfg(unix)]
    fn a_descriptor_that_is_not_a_terminal_has_no_foreground_group() {
        let file = tempfile::tempfile().unwrap();
        use std::os::unix::io::AsRawFd;
        assert_eq!(foreground_pgrp(file.as_raw_fd()), None);
        assert_eq!(foreground_pgrp(-1), None);
    }

    #[test]
    fn truncate_cuts_on_a_char_boundary() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 3), "abc…");
        // 'é' is two bytes; a cut inside it backs off to the boundary.
        assert_eq!(truncate("aé", 2), "a…");
    }
}
