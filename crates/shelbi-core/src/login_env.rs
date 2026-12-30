//! Capture the user's interactive login-shell environment.
//!
//! The daemon (and, per `rt-session-process`, every session process) must run
//! git, `gh`, SSH, and workflow actions with the user's real environment, not
//! the minimal one a detached spawn or an OS supervisor hands it. `.zshrc` is
//! where nvm, fnm, and Homebrew PATH setup usually live, and a plain `-l -c`
//! skips it, so the capture uses the interactive form `$SHELL -l -i -c env`.
//!
//! The result is captured once and cached for the process lifetime: a daemon
//! captures it at startup and overlays it onto its own environment, and a
//! session spawner reads the same map to build the child's explicit
//! environment. The parse is split out as a pure function so it is testable
//! without a shell.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Process-lifetime cache for a **successful** [`login_shell_env`] capture.
///
/// Only a capture that actually ran the login shell is stored. A failed or
/// timed-out capture is deliberately *not* cached, so a later call retries it
/// rather than being stuck with the fallback environment for the rest of the
/// process's life (`rt-login-env-capture-empty-path`: a single early timeout
/// used to poison every subsequent spawn from that process).
static CACHE: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Hard deadline for the login-shell capture. An interactive login shell on a
/// headless host (a CI runner, for one) can wedge — a slow rc, a prompt with no
/// tty, or a background process started by the rc that inherits our capture pipe
/// and never closes it, which would otherwise leave us blocked reading stdout
/// *forever* even after the shell itself exits. The capture must never take
/// longer than this.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// The user's interactive login-shell environment.
///
/// A **successful** capture is taken once and cached for the process lifetime.
/// If the capture fails or times out, this returns the launcher's own
/// environment as a fallback (see [`fallback_env`]) and does **not** cache it,
/// so the next call retries the capture.
///
/// It never returns an empty map off a failure: callers like the session
/// spawner `env_clear()` and then apply this map wholesale, so an empty result
/// would hand the child *no* `PATH` and the agent (`claude`, `codex`, …) would
/// fail to launch with `command not found`.
///
/// Concurrent callers share one capture: the later ones wait for it, and take
/// the fallback with it if it fails, rather than each starting a shell.
pub fn login_shell_env() -> BTreeMap<String, String> {
    login_shell_env_retrying(Duration::ZERO)
}

/// [`login_shell_env`] for a caller that asks often: a capture that failed
/// less than `retry_after` ago isn't tried again (a login shell that hangs
/// would otherwise cost every call the whole [`CAPTURE_TIMEOUT`]).
pub(crate) fn login_shell_env_retrying(retry_after: Duration) -> BTreeMap<String, String> {
    let mut env = resolve_shared(&CACHE, &LAST_FAILURE, retry_after, capture_platform_env);
    if let Some(extension) = PATH_EXTENSION.get() {
        extend_path(&mut env, &extension());
    }
    env
}

/// When the last capture failed. Held for the length of a capture, so it also
/// makes concurrent callers share one.
static LAST_FAILURE: Mutex<Option<Instant>> = Mutex::new(None);

/// [`resolve_login_env`] with one capture at a time: a caller that waited
/// through another's failed capture, or comes less than `retry_after` after
/// one, takes the fallback without running its own.
fn resolve_shared<F>(
    cache: &OnceLock<BTreeMap<String, String>>,
    last_failure: &Mutex<Option<Instant>>,
    retry_after: Duration,
    capture: F,
) -> BTreeMap<String, String>
where
    F: FnOnce() -> Option<BTreeMap<String, String>>,
{
    if let Some(cached) = cache.get() {
        return cached.clone();
    }
    let arrived = Instant::now();
    let mut last_failure = last_failure.lock().unwrap_or_else(|e| e.into_inner());
    if cache.get().is_none() && last_failure.is_some_and(|at| at >= arrived || at.elapsed() < retry_after) {
        return fallback_env();
    }
    let env = resolve_login_env(cache, capture);
    *last_failure = cache.get().is_none().then(Instant::now);
    env
}

/// Directories every [`login_shell_env`] ends its `PATH` with, once
/// installed ([`set_path_extension`]).
static PATH_EXTENSION: OnceLock<fn() -> Vec<PathBuf>> = OnceLock::new();

/// Have every [`login_shell_env`] from now on end its `PATH` with the
/// directories `dirs` returns (called each time, so it can follow a setting
/// that changes). `shelbi-state` installs one from `main` for the tools the
/// user located outside their `PATH` (`config.yaml`'s `tools:`); this crate
/// can't read that setting itself. The first call wins.
pub fn set_path_extension(dirs: fn() -> Vec<PathBuf>) {
    let _ = PATH_EXTENSION.set(dirs);
}

/// Append each of `dirs` to `env`'s `PATH` that isn't on it already.
pub fn extend_path(env: &mut BTreeMap<String, String>, dirs: &[PathBuf]) {
    if dirs.is_empty() {
        return;
    }
    let current = env.get("PATH").cloned().unwrap_or_default();
    let mut all: Vec<PathBuf> = std::env::split_paths(&current).filter(|d| !d.as_os_str().is_empty()).collect();
    let before = all.len();
    for dir in dirs {
        if !all.iter().any(|d| d == dir) {
            all.push(dir.clone());
        }
    }
    if all.len() != before {
        if let Ok(joined) = std::env::join_paths(all) {
            env.insert("PATH".to_string(), joined.to_string_lossy().into_owned());
        }
    }
}

/// The cache-or-fallback policy behind [`login_shell_env`], with the cache and
/// the capture both injected so it is testable without a real shell or the
/// process-global [`CACHE`].
///
/// * A cached (previously successful) capture is returned straight away.
/// * Otherwise `capture` runs. On success the result is cached and returned. On
///   failure it is **not** cached — so the next call retries — and the
///   launcher's own environment is returned as a non-empty fallback, with a
///   warning naming the capture timeout.
fn resolve_login_env<F>(cache: &OnceLock<BTreeMap<String, String>>, capture: F) -> BTreeMap<String, String>
where
    F: FnOnce() -> Option<BTreeMap<String, String>>,
{
    if let Some(cached) = cache.get() {
        return cached.clone();
    }
    match capture() {
        Some(env) => {
            // Store the first successful capture. A concurrent racer may have set
            // it already (then `set` is a no-op); either way the stored map wins.
            let _ = cache.set(env);
            cache.get().cloned().unwrap_or_else(fallback_env)
        }
        None => {
            tracing::warn!(
                "interactive login-shell env capture failed or timed out after {:?}; \
                 falling back to the launcher's own environment",
                CAPTURE_TIMEOUT
            );
            fallback_env()
        }
    }
}

/// Capture this platform's notion of the user's environment.
///
/// Unix: the interactive login shell's `env` (see [`capture_env_bounded`]).
///
/// Windows has no login shell whose rc files build `PATH`: the environment is
/// the launcher's, which Windows derives from the registry at logon. That is
/// exactly [`fallback_env`], so it is returned as a successful capture.
#[cfg(unix)]
fn capture_platform_env() -> Option<BTreeMap<String, String>> {
    capture_env_bounded(&login_shell(), CAPTURE_TIMEOUT)
}

#[cfg(windows)]
fn capture_platform_env() -> Option<BTreeMap<String, String>> {
    Some(fallback_env())
}

/// Windows names are case-insensitive and the block usually spells it `Path`.
/// Every `PATH` edit here (and in its callers) looks it up as `PATH`, so file it
/// under that one spelling; left as `Path`, an edit would add a second variable
/// that a case-insensitive spawn then lets either one win.
#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_path_key(env: &mut BTreeMap<String, String>) {
    let other = env.keys().find(|k| k.as_str() != "PATH" && k.eq_ignore_ascii_case("PATH")).cloned();
    if let Some(key) = other {
        let value = env.remove(&key).unwrap_or_default();
        env.entry("PATH".to_string()).or_insert(value);
    }
}

/// `$SHELL`, or `/bin/sh` when it is unset.
#[cfg_attr(windows, allow(dead_code))]
fn login_shell() -> String {
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
}

/// The launcher's own environment, used as the fallback when the login-shell
/// capture fails or times out.
///
/// The launcher (the TUI, the daemon, a CLI) was itself started from a shell, so
/// its environment carries at least `PATH`/`HOME`/`USER`/`SHELL`/`LANG` — enough
/// for the spawned agent to find its binary. This is strictly better than the
/// empty map a failed capture used to yield, which left a child with no `PATH`.
/// On Windows its search path is filed as `PATH` ([`normalize_path_key`]).
fn fallback_env() -> BTreeMap<String, String> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    #[cfg(windows)]
    normalize_path_key(&mut env);
    env
}

/// Run `shell -l -i -c env` with a hard deadline and parse its output.
///
/// Why this isn't a plain [`Command::output`]: `output()` reads stdout to EOF,
/// and EOF only arrives once *every* writer of the pipe is closed. An
/// interactive login shell's rc can start a background process that inherits the
/// pipe and outlives the shell, so `output()` could block forever even after the
/// shell exits. Instead we:
///
/// * put the shell in its own **session** with no controlling terminal (so
///   job-control noise and any children stay isolated from ours, *and* the
///   interactive shell never stops on SIGTTOU/SIGTTIN — see
///   [`bounded_capture_stdout`]),
/// * read stdout on a detached thread that hands the bytes back over a channel,
///   and
/// * wait on that channel with a deadline — on timeout we kill the shell and
///   give up with an empty map rather than block.
///
/// Exposed (not private) so a controlling-tty regression test can drive it
/// directly from a process that owns a pty.
pub fn capture_env_bounded(shell: &str, timeout: Duration) -> Option<BTreeMap<String, String>> {
    let mut cmd = crate::platform::command(shell);
    cmd.args(["-l", "-i", "-c", "env"]);
    bounded_capture_stdout(cmd, timeout).map(|out| parse_env_output(&out))
}

/// Run `cmd` to completion with a hard deadline and return its stdout if it
/// exits successfully in time.
///
/// Why this isn't a plain [`Command::output`]: `output()` reads stdout to EOF,
/// and EOF only arrives once *every* writer of the pipe is closed. An
/// interactive login shell's rc can start a background process that inherits the
/// pipe and outlives the shell, so `output()` could block forever even after the
/// shell exits. Instead we:
///
/// * put the child in its own **session** with no controlling terminal (so
///   job-control noise and any children stay isolated from ours, and the shell
///   never stops fighting over a tty it should not see),
/// * read stdout on a detached thread that hands the bytes back over a channel,
///   and
/// * wait on that channel with a deadline — on timeout we kill the child and
///   give up rather than block.
///
/// `stdin`/`stderr` are forced to `/dev/null` (an interactive shell can't block
/// on input, and rc/prompt noise never reaches us); stdout is captured.
pub(crate) fn bounded_capture_stdout(mut cmd: Command, timeout: Duration) -> Option<String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // `setsid`, not a plain `process_group(0)`: the capture shell must be
    // detached from any **controlling terminal**, not merely isolated into its
    // own group. When the launcher owns a controlling tty (the single-process
    // TUI opening a project), a `process_group(0)` child is a *background* group
    // on that tty, so the moment the interactive (`-i`) shell's rc touches
    // terminal modes it takes SIGTTOU/SIGTTIN and stops — wedging the capture
    // until the deadline and leaving every later spawn with an empty env
    // (`rt-login-env-capture-empty-path`). `setsid` gives the shell a brand-new
    // session with no controlling tty, so those signals never fire; it also
    // subsumes the group isolation (the child becomes session *and* group
    // leader, pgid == pid), matching the detached-spawn recipe elsewhere.
    //
    // SAFETY: `setsid(2)` is async-signal-safe and touches no shared state; it
    // runs in the forked child before exec. A freshly forked child is never
    // already a process-group leader, so the call does not fail in practice (and
    // its result is ignored regardless).
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    // Windows has no controlling-terminal signals to dodge; the equivalent
    // isolation is a new process group with no console window of its own.
    #[cfg(windows)]
    crate::platform::detach_command(&mut cmd);
    let mut child = cmd.spawn().ok()?;

    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        let _ = tx.send(buf);
    });

    // Wait for the child to exit, bounded by the deadline.
    let deadline = Instant::now() + timeout;
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() >= deadline => {
                // Wedged: kill the child and bail. (We can't reach a lingering
                // grandchild without libc, but the read below is bounded so we
                // never block on the pipe it may still hold.)
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => break false,
        }
    };

    if !exited_ok {
        return None;
    }

    // The child exited cleanly; collect its output, but never block past the
    // deadline (a lingering grandchild could still hold the pipe open).
    let grace = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(500));
    rx.recv_timeout(grace).ok()
}

/// Terminal-identity variables scrubbed from a session child's environment.
///
/// A `shelbi __session` process owns its own fresh PTY, so any multiplexer or
/// terminal identity inherited through the login-shell capture (or leaked from
/// whatever launched the spawner) would be a lie to the child. Per the
/// remove-tmux plan's "Spawn" section these are stripped before Shelbi sets its
/// own terminal variables.
pub const SCRUBBED_TERMINAL_VARS: &[&str] = &["TMUX", "TMUX_PANE", "TERM_PROGRAM", "STY"];

/// Variables that name *one* project, session or agent, which a launch sets
/// for itself and nothing may inherit.
///
/// Every managed launch (orchestrator, worker, review and gate agents, local
/// and remote) sets the ones it needs explicitly. Anything else holding one got
/// it by accident: a daemon started (`shelbi daemon run`, `--takeover`) or a
/// client opened from a shell inside another project's pane inherits that
/// pane's values, and every session it spawns would hand them on, so a
/// worker's `shelbi job run` resolved the *other* project and its result never
/// came back (`worker-env-stale-shelbi-project`). The daemon drops these from
/// its own environment at start, and [`build_session_env`] drops them from every
/// session child's. Hub-wide variables (`SHELBI_HOME`, `SHELBI_ROOT`,
/// `SHELBI_BIN`, the hub socket) are not on the list.
pub const PROJECT_SCOPED_VARS: &[&str] = &[
    "SHELBI_PROJECT",
    "SHELBI_SESSION",
    "SHELBI_WORKSPACE",
    "SHELBI_AGENT",
    "SHELBI_PANE",
    "SHELBI_TASK",
    "SHELBI_MANAGED_CONTEXT",
    "SHELBI_REVIEW_PGID_FILE",
    "SHELBI_WORKSPACE_DIR",
    "SHELBI_HUB_IDENTITY",
    SESSION_SOCK_VAR,
    "TASK_ID",
    "PROJECT",
];

/// The socket of the session a program runs in, which the session sets for its
/// child: how `shelbi clipboard` finds the pane it was typed in.
pub const SESSION_SOCK_VAR: &str = "SHELBI_SESSION_SOCK";

/// Remove every [`PROJECT_SCOPED_VARS`] entry from `env`, returning the names
/// that were present (for a caller that discloses what it dropped).
pub fn scrub_project_scoped(env: &mut BTreeMap<String, String>) -> Vec<&'static str> {
    PROJECT_SCOPED_VARS
        .iter()
        .copied()
        .filter(|key| env.remove(*key).is_some())
        .collect()
}

/// Build the **explicit** environment for a `shelbi __session` child.
///
/// The session process never inherits the environment of whatever launched it;
/// it is handed this map instead. The map is the user's interactive
/// login-shell environment ([`login_shell_env`]) with:
///
/// * the terminal-identity variables in [`SCRUBBED_TERMINAL_VARS`] removed,
/// * the per-launch project variables in [`PROJECT_SCOPED_VARS`] removed (each
///   managed launch sets its own explicitly), and
/// * Shelbi's own terminal identity set: `TERM=xterm-256color`,
///   `COLORTERM=truecolor`, `TERM_PROGRAM=shelbi`.
///
/// No custom terminfo is used (`xterm-256color` is present everywhere), so there
/// is nothing to install on a remote host. This is the shared helper the daemon
/// and the session spawner both build the child environment from.
pub fn session_child_env() -> BTreeMap<String, String> {
    let mut env = build_session_env(login_shell_env());
    if let Some(exe) = current_shelbi_exe() {
        pin_shelbi_binary(&mut env, &exe);
    }
    apply_path_prefix(&mut env);
    env
}

/// Directories a session child's `PATH` starts with, ahead of even the pinned
/// `shelbi`, once installed ([`set_path_prefix`]).
static PATH_PREFIX: OnceLock<fn() -> Vec<PathBuf>> = OnceLock::new();

/// Have every [`session_child_env`] from now on put the directories `dirs`
/// returns first on `PATH` (called each time). The `shelbi` binary installs one
/// on Windows for its shims of POSIX tools Git Bash lacks (`nc -U`, which agent
/// instructions and hooks use to reach the hub); this crate can't resolve
/// Shelbi's home to write them itself. The first call wins.
pub fn set_path_prefix(dirs: fn() -> Vec<PathBuf>) {
    let _ = PATH_PREFIX.set(dirs);
}

fn apply_path_prefix(env: &mut BTreeMap<String, String>) {
    if let Some(prefix) = PATH_PREFIX.get() {
        for dir in prefix().iter().rev() {
            let path = env.get("PATH").map(String::as_str).unwrap_or("");
            env.insert("PATH".to_string(), prepend_path_entry(dir, path));
        }
    }
}

/// [`session_child_env`] for a session run by `exe`, a `shelbi` named
/// explicitly: it is the binary pinned, not the launching process's own. A
/// launcher that isn't `shelbi` itself (the desktop app, spawning a shell or a
/// remote terminal) would otherwise pin its own executable, putting its folder
/// first on the session's `PATH`, where a case-insensitive filesystem finds
/// the app's `Shelbi` for a bare `shelbi`. A path that doesn't resolve is
/// pinned as given.
pub fn session_child_env_for(exe: &Path) -> BTreeMap<String, String> {
    let mut env = build_session_env(login_shell_env());
    let exe = crate::platform::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    pin_shelbi_binary(&mut env, &exe);
    apply_path_prefix(&mut env);
    env
}

/// Environment variable naming the exact `shelbi` binary a session (and any
/// workflow `run:` command on the hub) should invoke, for scripts and hooks
/// that want the precise path instead of relying on `PATH` resolution. See
/// [`pin_shelbi_binary`].
pub const SHELBI_BIN_VAR: &str = "SHELBI_BIN";

/// The running `shelbi` executable, canonicalized, for pinning onto a session
/// (or the daemon's own) environment. `None` only when `current_exe()` itself
/// fails — a degenerate case in which we leave `PATH` untouched rather than
/// guess, and the login-shell `PATH` resolves `shelbi` as before.
pub fn current_shelbi_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    // Canonicalize so the pinned dir and `SHELBI_BIN` name the real file (a
    // `~/bin/shelbi-next` wrapper execs the real binary, and `current_exe`
    // already reports the exec'd target), falling back to the raw path if the
    // file can't be resolved (e.g. it was replaced out from under us). Not std's
    // canonicalize: its `\\?\` form on Windows is a path `sh` can't run.
    Some(crate::platform::canonicalize(&exe).unwrap_or(exe))
}

/// Pin `exe` as *the* `shelbi` binary in `env`: put its parent directory first
/// on `PATH` (appearing exactly once) and set [`SHELBI_BIN_VAR`] to the
/// executable's full path.
///
/// A bare `shelbi` run inside the resulting environment then resolves to the
/// binary that launched the session, even when the captured login `PATH` puts a
/// *different* install's `shelbi` earlier (`rt-session-path-pins-own-binary`:
/// a side-by-side `shelbi-next` install whose `SHELBI_ROOT` and binary diverged
/// from the main-line `shelbi` that `PATH` found first). A single-install host
/// already has the exe dir somewhere on `PATH`; this just moves it to the front
/// without duplicating it.
pub fn pin_shelbi_binary(env: &mut BTreeMap<String, String>, exe: &Path) {
    // A raw `std::env::vars()` map on Windows usually spells it `Path`. Read
    // as `PATH` only, it would look empty, and the pin would replace the
    // whole search path with the exe's folder (losing `git`, `sh`, `claude`).
    #[cfg(windows)]
    normalize_path_key(env);
    env.insert(
        SHELBI_BIN_VAR.to_string(),
        exe.to_string_lossy().into_owned(),
    );
    if let Some(dir) = exe.parent().filter(|d| !d.as_os_str().is_empty()) {
        let path = env.get("PATH").map(String::as_str).unwrap_or("");
        env.insert("PATH".to_string(), prepend_path_entry(dir, path));
    }
}

/// Build a `PATH` string with `dir` as the first entry, preserving the order of
/// the remaining entries and dropping any entry that names `dir` itself (so the
/// directory appears exactly once). An empty/absent input `PATH` yields just
/// `dir`.
fn prepend_path_entry(dir: &Path, path: &str) -> String {
    #[cfg(windows)]
    const SEP: char = ';';
    #[cfg(not(windows))]
    const SEP: char = ':';
    let mut out = dir.to_string_lossy().into_owned();
    if path.is_empty() {
        return out;
    }
    for entry in path.split(SEP) {
        // Skip a duplicate of the pinned dir; keep every other entry verbatim
        // (including an empty entry, which POSIX reads as the current dir).
        if Path::new(entry) == dir {
            continue;
        }
        out.push(SEP);
        out.push_str(entry);
    }
    out
}

/// The pure transform [`session_child_env`] applies to a captured environment:
/// scrub the terminal-identity variables, then set Shelbi's own. Split out from
/// the shell capture so it is testable without running a shell.
pub fn build_session_env(mut env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    for key in SCRUBBED_TERMINAL_VARS {
        env.remove(*key);
    }
    scrub_project_scoped(&mut env);
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());
    env.insert("TERM_PROGRAM".to_string(), "shelbi".to_string());
    env
}

/// Parse the newline-separated `KEY=VALUE` output of `env` into a map.
///
/// A line that starts with a valid shell variable name followed by `=` begins
/// a new variable; any other line is treated as a continuation of the previous
/// variable's value (environment values may contain embedded newlines), joined
/// back with `\n`. Lines before the first valid assignment are ignored.
pub fn parse_env_output(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut current: Option<String> = None;
    // `.lines()` strips the line terminator and does not yield a spurious
    // trailing empty element for a trailing newline (which would otherwise fold
    // a stray `\n` onto the last value).
    for line in text.lines() {
        match split_assignment(line) {
            Some((key, value)) => {
                map.insert(key.to_string(), value.to_string());
                current = Some(key.to_string());
            }
            None => {
                if let Some(key) = &current {
                    if let Some(existing) = map.get_mut(key) {
                        existing.push('\n');
                        existing.push_str(line);
                    }
                }
            }
        }
    }
    map
}

/// Split `KEY=VALUE` when `KEY` is a valid shell variable name
/// (`[A-Za-z_][A-Za-z0-9_]*`). Returns `None` for anything else, including a
/// bare word, a continuation line, or a `=value` with no name.
fn split_assignment(line: &str) -> Option<(&str, &str)> {
    let eq = line.find('=')?;
    let (key, rest) = line.split_at(eq);
    let value = &rest[1..];
    if is_valid_name(key) {
        Some((key, value))
    } else {
        None
    }
}

/// Whether `s` is a non-empty shell variable name.
fn is_valid_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_path_appends_missing_dirs_once() {
        let join = |dirs: &[&str]| std::env::join_paths(dirs).unwrap().into_string().unwrap();
        let mut env = BTreeMap::from([("PATH".to_string(), join(&["/usr/bin", "/opt/x/bin"]))]);
        extend_path(&mut env, &[PathBuf::from("/opt/x/bin"), PathBuf::from("/opt/y/bin")]);
        assert_eq!(env["PATH"], join(&["/usr/bin", "/opt/x/bin", "/opt/y/bin"]));
        let mut empty = BTreeMap::new();
        extend_path(&mut empty, &[PathBuf::from("/opt/y/bin")]);
        assert_eq!(empty["PATH"], "/opt/y/bin");
        let mut untouched = BTreeMap::new();
        extend_path(&mut untouched, &[]);
        assert!(untouched.is_empty());
    }

    #[test]
    fn parses_simple_assignments() {
        let map = parse_env_output("PATH=/usr/bin:/bin\nHOME=/home/dev\nLANG=en_US.UTF-8\n");
        assert_eq!(map.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
        assert_eq!(map.get("HOME").map(String::as_str), Some("/home/dev"));
        assert_eq!(map.get("LANG").map(String::as_str), Some("en_US.UTF-8"));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn value_may_contain_equals() {
        let map = parse_env_output("LS_COLORS=di=34:ln=36\n");
        assert_eq!(map.get("LS_COLORS").map(String::as_str), Some("di=34:ln=36"));
    }

    #[test]
    fn continuation_lines_fold_into_the_previous_value() {
        // A multi-line value: the second physical line has no `KEY=` prefix,
        // so it belongs to the previous variable.
        let map = parse_env_output("GREETING=line one\nline two\nPATH=/bin\n");
        assert_eq!(
            map.get("GREETING").map(String::as_str),
            Some("line one\nline two")
        );
        assert_eq!(map.get("PATH").map(String::as_str), Some("/bin"));
    }

    #[test]
    fn empty_value_is_kept() {
        let map = parse_env_output("EMPTY=\nX=1\n");
        assert_eq!(map.get("EMPTY").map(String::as_str), Some(""));
        assert_eq!(map.get("X").map(String::as_str), Some("1"));
    }

    #[test]
    fn leading_noise_before_first_assignment_is_ignored() {
        // A shell that prints a banner before `env` output must not corrupt
        // the map or panic.
        let map = parse_env_output("welcome banner\nPATH=/bin\n");
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("PATH").map(String::as_str), Some("/bin"));
    }

    #[test]
    fn session_env_scrubs_terminal_identity_and_sets_shelbi_vars() {
        let mut base = BTreeMap::new();
        base.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
        base.insert("TMUX".to_string(), "/tmp/tmux-501/default,1,0".to_string());
        base.insert("TMUX_PANE".to_string(), "%3".to_string());
        base.insert("STY".to_string(), "12345.pts-0.host".to_string());
        base.insert("TERM_PROGRAM".to_string(), "iTerm.app".to_string());
        base.insert("TERM".to_string(), "screen-256color".to_string());

        let env = build_session_env(base);

        // Multiplexer / terminal identity scrubbed.
        assert!(!env.contains_key("TMUX"));
        assert!(!env.contains_key("TMUX_PANE"));
        assert!(!env.contains_key("STY"));
        // Shelbi's own terminal identity set (overriding any inherited value).
        assert_eq!(env.get("TERM").map(String::as_str), Some("xterm-256color"));
        assert_eq!(env.get("COLORTERM").map(String::as_str), Some("truecolor"));
        assert_eq!(env.get("TERM_PROGRAM").map(String::as_str), Some("shelbi"));
        // Unrelated variables survive untouched.
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
    }

    #[test]
    fn session_env_drops_another_projects_variables() {
        // A launcher started inside project `other`'s pane (the daemon's own
        // environment, or the login-shell capture it seeded) carries that
        // pane's identity; no session child may inherit it.
        let mut base = BTreeMap::new();
        base.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
        base.insert("SHELBI_HOME".to_string(), "/h/.shelbi".to_string());
        base.insert("SHELBI_BIN".to_string(), "/x/shelbi".to_string());
        for key in PROJECT_SCOPED_VARS {
            base.insert((*key).to_string(), "other".to_string());
        }

        let env = build_session_env(base);

        for key in PROJECT_SCOPED_VARS {
            assert!(!env.contains_key(*key), "{key} leaked into the session env");
        }
        // Hub-wide variables survive.
        assert_eq!(env.get("SHELBI_HOME").map(String::as_str), Some("/h/.shelbi"));
        assert_eq!(env.get("SHELBI_BIN").map(String::as_str), Some("/x/shelbi"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin:/bin"));
    }

    #[test]
    fn scrub_reports_what_it_dropped() {
        let mut env = BTreeMap::new();
        env.insert("SHELBI_PROJECT".to_string(), "other".to_string());
        env.insert("SHELBI_SESSION".to_string(), "shelbi-other".to_string());
        env.insert("SHELBI_ROOT".to_string(), "/r".to_string());
        assert_eq!(scrub_project_scoped(&mut env), ["SHELBI_PROJECT", "SHELBI_SESSION"]);
        assert_eq!(env.keys().collect::<Vec<_>>(), ["SHELBI_ROOT"]);
        assert!(scrub_project_scoped(&mut env).is_empty());
    }

    #[test]
    fn bounded_capture_returns_stdout_for_a_quick_command() {
        let mut cmd = Command::new(crate::platform::posix_shell());
        cmd.args(["-c", "echo PATH=/usr/bin:/bin"]);
        let out = bounded_capture_stdout(cmd, crate::TEST_WAIT);
        assert_eq!(out.as_deref().map(str::trim), Some("PATH=/usr/bin:/bin"));
    }

    #[test]
    fn bounded_capture_does_not_hang_when_a_background_child_holds_the_pipe() {
        // The shell prints its output and exits, but leaves a long-lived
        // background process that inherited the stdout pipe. A plain
        // `Command::output()` would block on EOF for the full `sleep` here; the
        // bounded capture must return promptly instead (this is the exact
        // 35-minute CI-hang shape the timeout guards against).
        let mut cmd = Command::new(crate::platform::posix_shell());
        cmd.args(["-c", "echo X=1; sleep 120 &"]);
        let start = Instant::now();
        let out = bounded_capture_stdout(cmd, Duration::from_secs(2));
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "capture must not block on the lingering pipe holder (took {elapsed:?})"
        );
        // Whatever it returns (the line, or nothing after the deadline), it must
        // not have hung. If it did return output, it must be the printed line.
        if let Some(text) = out {
            assert!(text.contains("X=1"), "unexpected capture output: {text:?}");
        }
    }

    #[test]
    fn bounded_capture_reports_failure_for_a_nonzero_exit() {
        let mut cmd = Command::new(crate::platform::posix_shell());
        cmd.args(["-c", "exit 3"]);
        assert_eq!(bounded_capture_stdout(cmd, crate::TEST_WAIT), None);
    }

    #[test]
    fn fallback_env_carries_the_launchers_path() {
        // The launcher always has a PATH; the fallback must forward it verbatim so
        // a spawned child (which `env_clear()`s and applies this map) is never left
        // with no PATH when the capture fails. Read the process PATH rather than
        // mutating it — the env is process-global and other tests run in parallel.
        let want = std::env::var("PATH").expect("the test process has a PATH");
        let fb = fallback_env();
        assert_eq!(fb.get("PATH"), Some(&want));
        assert!(!fb.is_empty());
    }

    #[test]
    fn a_forced_capture_failure_still_hands_a_child_a_nonempty_path() {
        // Criterion: a forced capture failure must not clobber the child env. The
        // session child env is `build_session_env(login_shell_env())`; on failure
        // `login_shell_env` returns the fallback, so the child still gets the
        // launcher's PATH rather than an empty one.
        let want = std::env::var("PATH").expect("the test process has a PATH");
        let cache = OnceLock::new();
        let env = resolve_login_env(&cache, || None);
        let child = build_session_env(env);
        assert_eq!(
            child.get("PATH"),
            Some(&want),
            "a failed capture must fall back to the launcher's PATH, not an empty map"
        );
    }

    #[test]
    fn a_failed_capture_is_not_cached_and_is_retried_until_it_succeeds() {
        use std::cell::Cell;

        let cache: OnceLock<BTreeMap<String, String>> = OnceLock::new();
        let calls = Cell::new(0usize);

        // First call: the capture fails. Result is the (non-empty) fallback, and
        // nothing is cached.
        let first = resolve_login_env(&cache, || {
            calls.set(calls.get() + 1);
            None
        });
        assert!(!first.is_empty(), "fallback env is non-empty");
        assert!(cache.get().is_none(), "a failed capture must not be cached");

        // Second call: the capture now succeeds. It was *retried* (ran again),
        // its result is returned, and it is cached.
        let mut good = BTreeMap::new();
        good.insert("PATH".to_string(), "/captured/bin".to_string());
        let second = resolve_login_env(&cache, || {
            calls.set(calls.get() + 1);
            Some(good.clone())
        });
        assert_eq!(second.get("PATH").map(String::as_str), Some("/captured/bin"));
        assert!(cache.get().is_some(), "a successful capture is cached");
        assert_eq!(calls.get(), 2, "the capture is retried after a failure");

        // Third call: served from the cache; the capture is not run again.
        let third = resolve_login_env(&cache, || {
            calls.set(calls.get() + 1);
            panic!("must not re-capture once a capture has succeeded");
        });
        assert_eq!(third.get("PATH").map(String::as_str), Some("/captured/bin"));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn concurrent_callers_share_one_capture_and_its_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        for succeeds in [true, false] {
            let cache = OnceLock::new();
            let last_failure = Mutex::new(None);
            let captures = AtomicUsize::new(0);
            let start = std::sync::Barrier::new(4);
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        start.wait();
                        let env = resolve_shared(&cache, &last_failure, Duration::ZERO, || {
                            captures.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(300));
                            succeeds.then(|| BTreeMap::from([("PATH".to_string(), "/captured".to_string())]))
                        });
                        assert_eq!(env.get("PATH").is_some_and(|p| p == "/captured"), succeeds);
                    });
                }
            });
            assert_eq!(captures.load(Ordering::SeqCst), 1, "succeeds: {succeeds}");
        }
    }

    #[test]
    fn a_recent_failure_is_retried_only_after_the_wait() {
        let cache = OnceLock::new();
        let last_failure = Mutex::new(None);
        let hour = Duration::from_secs(3600);
        resolve_shared(&cache, &last_failure, hour, || None);
        resolve_shared(&cache, &last_failure, hour, || panic!("retried too soon"));
        // `login_shell_env` itself always retries.
        let good = BTreeMap::from([("PATH".to_string(), "/captured".to_string())]);
        let env = resolve_shared(&cache, &last_failure, Duration::ZERO, || Some(good.clone()));
        assert_eq!(env, good);
        let cached = resolve_shared(&cache, &last_failure, hour, || panic!("captured again"));
        assert_eq!(cached, good);
    }

    #[test]
    fn pin_puts_the_exe_dir_first_even_when_another_shelbi_is_ahead() {
        // The captured login PATH puts a *different* install's dir (holding its
        // own `shelbi`) first. After pinning, the running exe's dir must lead.
        let join = |dirs: &[&str]| std::env::join_paths(dirs).unwrap().into_string().unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), join(&["/Users/dev/bin", "/usr/bin", "/bin"]));
        pin_shelbi_binary(&mut env, Path::new("/Users/dev/.shelbi-next/bin/shelbi"));

        let path = env.get("PATH").expect("PATH is set");
        let first = std::env::split_paths(path).next();
        assert_eq!(
            first.as_deref(),
            Some(Path::new("/Users/dev/.shelbi-next/bin")),
            "the running exe's dir must be the first PATH entry, got {path:?}"
        );
    }

    #[test]
    fn pin_does_not_duplicate_the_exe_dir_already_on_path() {
        // The exe dir is already on PATH (single-install host): it must move to
        // the front and appear exactly once, not be duplicated.
        let join = |dirs: &[&str]| std::env::join_paths(dirs).unwrap().into_string().unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), join(&["/usr/bin", "/Users/dev/bin", "/bin"]));
        pin_shelbi_binary(&mut env, Path::new("/Users/dev/bin/shelbi"));

        let path = env.get("PATH").expect("PATH is set");
        assert_eq!(*path, join(&["/Users/dev/bin", "/usr/bin", "/bin"]));
        let occurrences = std::env::split_paths(path).filter(|e| e == Path::new("/Users/dev/bin")).count();
        assert_eq!(occurrences, 1, "exe dir must not be duplicated in {path:?}");
    }

    #[test]
    fn a_path_spelled_otherwise_is_filed_as_path() {
        let mut env = BTreeMap::new();
        env.insert("Path".to_string(), "/usr/bin".to_string());
        normalize_path_key(&mut env);
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert!(!env.contains_key("Path"));
    }

    #[cfg(windows)]
    #[test]
    fn pin_keeps_a_path_the_windows_env_spells_path() {
        // `std::env::vars()` on Windows usually yields `Path`. The pin must
        // extend that search path, not replace it with the exe's folder alone.
        let mut env = BTreeMap::new();
        env.insert("Path".to_string(), r"C:\Program Files\Git\cmd;C:\Windows".to_string());
        pin_shelbi_binary(&mut env, Path::new(r"C:\shelbi\target\debug\shelbi.exe"));
        assert_eq!(
            env.get("PATH").map(String::as_str),
            Some(r"C:\shelbi\target\debug;C:\Program Files\Git\cmd;C:\Windows")
        );
        assert!(!env.contains_key("Path"));
    }

    #[test]
    fn pin_sets_shelbi_bin_to_the_exe_path() {
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
        pin_shelbi_binary(&mut env, Path::new("/opt/shelbi/bin/shelbi"));

        assert_eq!(
            env.get(SHELBI_BIN_VAR).map(String::as_str),
            Some("/opt/shelbi/bin/shelbi")
        );
    }

    #[test]
    fn pin_with_empty_path_yields_just_the_exe_dir() {
        // A missing/empty PATH must not grow a stray trailing colon (which POSIX
        // reads as the current dir) — the result is exactly the exe dir.
        let mut env = BTreeMap::new();
        pin_shelbi_binary(&mut env, Path::new("/opt/shelbi/bin/shelbi"));
        assert_eq!(env.get("PATH").map(String::as_str), Some("/opt/shelbi/bin"));
    }

    #[test]
    fn rejects_non_name_keys() {
        assert!(split_assignment("=value").is_none());
        assert!(split_assignment("9bad=value").is_none());
        assert!(split_assignment("has space=value").is_none());
        assert!(split_assignment("no-equals").is_none());
        assert_eq!(split_assignment("OK_1=v"), Some(("OK_1", "v")));
    }
}
