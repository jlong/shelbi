//! The session's live working directory, for the `cwd` capability.
//!
//! A pane split from this session starts "where the user is", which is rarely
//! the directory the session was spawned in. The answer, freshest first
//! (`Plans/split-panes.md` section 4.6):
//!
//! 1. **The last OSC 7** the program printed (`file://host/path`), if its host
//!    is this machine (or empty, or `localhost`). An OSC 7 from inside `ssh`
//!    names the far host and is ignored. It also has to come from the program
//!    still in the foreground: a shell's OSC 7 says nothing about where `vim`
//!    or a nested shell that doesn't emit one has since gone, so when another
//!    process group holds the terminal, rule 2 answers instead.
//! 2. **The foreground process group's cwd**: `tcgetpgrp` on the PTY master,
//!    then that leader's cwd (tmux's `pane_current_path`). Should the leader be
//!    gone or unreadable, the session's own child is asked.
//! 3. **The spawn cwd** from `meta.json`.
//!
//! [`InfoData::cwd`](shelbi_proto::InfoData::cwd) stays the spawn cwd, for
//! compatibility.
//!
//! On Windows a ConPTY has no foreground process group and Shelbi has no
//! process cwd lookup there, so rule 2 never answers: a local OSC 7, else the
//! spawn cwd.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use shelbi_proto::{CwdData, CwdSource};

use crate::procinfo;

/// A PTY master descriptor (`-1` when there is none, as on Windows).
pub type MasterFd = i32;

/// A decoded OSC 7 path as a `PathBuf`. On Unix any bytes are a path. On
/// Windows the path must be UTF-8, and a drive path arrives as `/C:/dir`
/// (the URL form), so the leading `/` is dropped.
#[cfg(unix)]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

#[cfg(windows)]
fn path_from_bytes(bytes: Vec<u8>) -> Option<PathBuf> {
    let s = String::from_utf8(bytes).ok()?;
    let b = s.as_bytes();
    let drive = b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':';
    Some(PathBuf::from(if drive { &s[1..] } else { &s[..] }))
}

/// The URL schemes an OSC 7 body may use: the standard `file`, and kitty's
/// `kitty-shell-cwd` (same shape, unencoded path).
const SCHEMES: &[&str] = &["file://", "kitty-shell-cwd://"];

/// Parse an OSC body (`7;file://host/path`) into the directory it reports,
/// when it is an OSC 7 that names this machine. `local` is this machine's host
/// name (see [`local_hostname`]). Any other OSC, a remote host, a relative or
/// malformed path: `None`.
pub fn parse_osc7(body: &[u8], local: &str) -> Option<PathBuf> {
    let url = body.strip_prefix(b"7;")?;
    let url = std::str::from_utf8(url).ok()?;
    let rest = SCHEMES
        .iter()
        .find_map(|s| strip_prefix_ignore_case(url, s))?;
    // `host/path`: the authority ends at the first `/`, which begins the path.
    let slash = rest.find('/')?;
    let (host, path) = rest.split_at(slash);
    if !is_local_host(host, local) {
        return None;
    }
    // A query or fragment is not part of the path.
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let decoded = percent_decode(path)?;
    let dir = path_from_bytes(decoded)?;
    dir.is_absolute().then_some(dir)
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// Whether an OSC 7 host names this machine: empty, `localhost`, or this
/// machine's name. Names compare case-insensitively, and by their first label
/// too, since a shell's `$HOST` may be `mbp` while `gethostname` says
/// `mbp.local` (or the reverse).
fn is_local_host(host: &str, local: &str) -> bool {
    // A `user@` or `:port` part does not change which machine it is.
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if local.is_empty() {
        return false;
    }
    let first = |h: &str| h.split('.').next().unwrap_or(h).to_ascii_lowercase();
    host.eq_ignore_ascii_case(local) || first(host) == first(local)
}

/// Decode `%XX` escapes into raw bytes. A malformed escape is `None`: a path
/// the program mangled is not one to start a pane in.
fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

/// This machine's host name ([`shelbi_core::platform::hostname`]), read once.
/// Empty if unreadable, which leaves only an empty host or `localhost` counted
/// as local.
pub fn local_hostname() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| shelbi_core::platform::hostname().unwrap_or_default())
}

/// The last local OSC 7, with the foreground process group that held the
/// terminal when it was read (`None` if that was unknown).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reported {
    dir: PathBuf,
    pgrp: Option<i32>,
}

/// What a session tracks to answer `cwd`: the PTY master (for `tcgetpgrp`), its
/// child, its spawn cwd, and the last local OSC 7.
pub struct LiveDir {
    master_fd: MasterFd,
    child_pid: i32,
    spawn: PathBuf,
    reported: Mutex<Option<Reported>>,
}

impl LiveDir {
    /// Track the session whose PTY master is `master_fd` (valid for as long as
    /// the session holds its master) and whose child is `child_pid`.
    pub fn new(master_fd: MasterFd, child_pid: i32, spawn: PathBuf) -> Self {
        Self {
            master_fd,
            child_pid,
            spawn,
            reported: Mutex::new(None),
        }
    }

    /// Record a local OSC 7 the program just printed, noting who holds the
    /// terminal now.
    pub fn report(&self, dir: PathBuf) {
        let pgrp = procinfo::foreground_pgrp(self.master_fd);
        *self.reported.lock().unwrap() = Some(Reported { dir, pgrp });
    }

    /// Whether the child itself holds the terminal's foreground: a shell at
    /// its prompt does, one running a command doesn't. `None` when the
    /// platform can't say.
    pub fn child_in_front(&self) -> Option<bool> {
        // The child leads its own session, so its group is its pid.
        procinfo::foreground_pgrp(self.master_fd).map(|pgrp| pgrp == self.child_pid)
    }

    /// The process group a shell has put in front of itself. `None` while the
    /// child itself holds the terminal, and when the platform can't say.
    pub fn group_in_front(&self) -> Option<i32> {
        procinfo::foreground_pgrp(self.master_fd).filter(|pgrp| *pgrp != self.child_pid)
    }

    /// The session's best answer for its live directory.
    pub fn current(&self) -> CwdData {
        let reported = self.reported.lock().unwrap().clone();
        resolve(
            reported.as_ref().map(|r| (r.dir.as_path(), r.pgrp)),
            procinfo::foreground_pgrp(self.master_fd),
            procinfo::process_cwd,
            self.child_pid,
            &self.spawn,
        )
    }
}

/// The resolution order, with the process lookups passed in so it can be
/// tested without a terminal. `reported` is the last local OSC 7 and the
/// foreground group when it was read; `fg` is the foreground group now.
fn resolve(
    reported: Option<(&Path, Option<i32>)>,
    fg: Option<i32>,
    cwd_of: impl Fn(i32) -> Option<PathBuf>,
    child_pid: i32,
    spawn: &Path,
) -> CwdData {
    let answer = |path: &Path, source| CwdData {
        path: path.to_string_lossy().into_owned(),
        source,
    };
    if let Some((dir, then)) = reported {
        // Same program in front (or either side unknown), and the directory
        // still exists here.
        let same_program = match (then, fg) {
            (Some(then), Some(now)) => then == now,
            _ => true,
        };
        if same_program && dir.is_dir() {
            return answer(dir, CwdSource::Osc7);
        }
    }
    if let Some(dir) = fg.into_iter().chain([child_pid]).find_map(&cwd_of) {
        return answer(&dir, CwdSource::Process);
    }
    answer(spawn, CwdSource::Spawn)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "mbp.local";

    #[test]
    #[cfg(unix)] // Unix paths; see `windows_drive_paths_are_read`.
    fn osc7_with_an_empty_or_local_host_is_read() {
        for body in [
            "7;file:///Users/me/src",
            "7;file://localhost/Users/me/src",
            "7;file://LOCALHOST/Users/me/src",
            "7;file://mbp.local/Users/me/src",
            "7;file://mbp/Users/me/src",
            "7;FILE://Mbp.Local/Users/me/src",
            "7;kitty-shell-cwd://mbp/Users/me/src",
        ] {
            assert_eq!(
                parse_osc7(body.as_bytes(), HOST),
                Some(PathBuf::from("/Users/me/src")),
                "{body}"
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn osc7_from_another_host_is_not_read() {
        for body in [
            "7;file://build-box/home/me",
            "7;file://build-box.example.com/home/me",
            "7;file://me@devbox:22/home/me",
        ] {
            assert_eq!(parse_osc7(body.as_bytes(), HOST), None, "{body}");
        }
        // With no local name known, only an empty host or localhost counts.
        assert_eq!(parse_osc7(b"7;file://mbp/x", ""), None);
        assert_eq!(parse_osc7(b"7;file:///x", ""), Some(PathBuf::from("/x")));
    }

    #[test]
    #[cfg(unix)]
    fn osc7_paths_are_percent_decoded() {
        use std::os::unix::ffi::OsStringExt;
        assert_eq!(
            parse_osc7(b"7;file://mbp/Users/me/My%20Project%2Fsub", HOST),
            Some(PathBuf::from("/Users/me/My Project/sub"))
        );
        // Non-UTF-8 bytes survive as raw path bytes.
        let dir = parse_osc7(b"7;file:///tmp/caf%E9", HOST).unwrap();
        assert_eq!(dir.into_os_string().into_vec(), b"/tmp/caf\xe9");
        // A query or fragment is dropped.
        assert_eq!(
            parse_osc7(b"7;file:///srv/app?x=1#y", HOST),
            Some(PathBuf::from("/srv/app"))
        );
    }

    #[test]
    #[cfg(windows)]
    fn windows_drive_paths_are_read() {
        assert_eq!(
            parse_osc7(b"7;file://mbp/C:/Users/me/My%20Project", HOST),
            Some(PathBuf::from("C:/Users/me/My Project"))
        );
        assert_eq!(
            parse_osc7(b"7;file:///d:/src", HOST),
            Some(PathBuf::from("d:/src"))
        );
        // An MSYS-style `/c/...` path is not a Windows path: not read.
        assert_eq!(parse_osc7(b"7;file:///c/Users/me", HOST), None);
        assert_eq!(parse_osc7(b"7;file://build-box/C:/src", HOST), None);
    }

    #[test]
    fn other_or_malformed_osc_bodies_are_ignored() {
        for body in [
            "0;window title",
            "8;;https://example.com",
            "7;",
            "7;https://mbp/Users/me",
            "7;file://mbp",
            "7;file:///bad%2",
            "7;file:///bad%zz",
            "77;file:///x",
        ] {
            assert_eq!(parse_osc7(body.as_bytes(), HOST), None, "{body}");
        }
    }

    fn lookups(pid: i32) -> Option<PathBuf> {
        match pid {
            10 => Some(PathBuf::from("/fg/leader")),
            20 => Some(PathBuf::from("/child")),
            _ => None,
        }
    }

    #[test]
    fn a_local_osc7_wins_while_its_program_holds_the_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let got = resolve(
            Some((dir.path(), Some(10))),
            Some(10),
            lookups,
            20,
            Path::new("/s"),
        );
        assert_eq!(got.source, CwdSource::Osc7);
        assert_eq!(got.path, dir.path().to_string_lossy());
        // Either group unknown: the OSC 7 still stands.
        for (then, now) in [(None, Some(10)), (Some(10), None)] {
            let got = resolve(Some((dir.path(), then)), now, lookups, 20, Path::new("/s"));
            assert_eq!(got.source, CwdSource::Osc7);
        }
    }

    #[test]
    fn another_program_in_front_outranks_a_stale_osc7() {
        let dir = tempfile::tempdir().unwrap();
        let got = resolve(
            Some((dir.path(), Some(20))),
            Some(10),
            lookups,
            20,
            Path::new("/s"),
        );
        assert_eq!(got.source, CwdSource::Process);
        assert_eq!(got.path, "/fg/leader");
    }

    #[test]
    fn an_osc7_naming_a_missing_directory_is_skipped() {
        let got = resolve(
            Some((Path::new("/no/such/dir/anywhere"), Some(10))),
            Some(10),
            lookups,
            20,
            Path::new("/s"),
        );
        assert_eq!(
            (got.source, got.path.as_str()),
            (CwdSource::Process, "/fg/leader")
        );
    }

    #[test]
    fn the_child_then_the_spawn_dir_answer_when_the_leader_cannot() {
        // A leader that's gone: the session's own child.
        let got = resolve(None, Some(99), lookups, 20, Path::new("/s"));
        assert_eq!(
            (got.source, got.path.as_str()),
            (CwdSource::Process, "/child")
        );
        // No foreground group either.
        let got = resolve(None, None, lookups, 20, Path::new("/s"));
        assert_eq!(
            (got.source, got.path.as_str()),
            (CwdSource::Process, "/child")
        );
        // Nothing readable: the spawn dir.
        let got = resolve(None, Some(99), lookups, 98, Path::new("/spawned/here"));
        assert_eq!(
            (got.source, got.path.as_str()),
            (CwdSource::Spawn, "/spawned/here")
        );
    }
}
