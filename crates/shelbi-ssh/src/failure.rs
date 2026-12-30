//! Why an `ssh` that was meant to stay up (a machine's `shelbi relay`) ended:
//! what it said last, and which part of the connection failed.
//!
//! [`StderrTail`] keeps the end of the child's stderr, and [`classify_failure`]
//! sorts an exit code and that text into a [`ConnectionFailure`]. The sort is
//! pure, so whatever explains a failure later reads the same answer.

#[cfg(unix)]
use std::fs::File;
use std::io::Read;
#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(unix)]
use shelbi_core::child_output::ready;
use shelbi_state::tailnet::ssh::ApprovalLink;

use crate::tailscale::approval_of;
use crate::{AUTH_MARKERS, HOST_KEY_MARKERS};

/// How much of a child's stderr [`StderrTail`] keeps, from its end.
pub const STDERR_KEEP: usize = 4096;

/// More than a pipe ever holds unread.
#[cfg(unix)]
const PIPE_HOLDS: usize = 1 << 20;

/// The longest reason [`last_line`] gives, in characters. It goes into table
/// cells and one-line notices.
const LINE_MAX: usize = 200;

/// The exit code `ssh` uses for its own failures. Any other code is the far
/// command's, passed through.
const SSH_FAILED: i32 = 255;

// ===========================================================================
// Keeping stderr
// ===========================================================================

#[derive(Default)]
struct Kept {
    bytes: Vec<u8>,
    ended: bool,
}

impl Kept {
    /// Take in what one `read` gave.
    fn take_in(&mut self, read: std::io::Result<usize>, chunk: &[u8]) {
        match read {
            Ok(0) => self.ended = true,
            Ok(n) => {
                self.bytes.extend_from_slice(&chunk[..n]);
                let excess = self.bytes.len().saturating_sub(STDERR_KEEP);
                self.bytes.drain(..excess);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => self.ended = true,
        }
    }
}

/// The last [`STDERR_KEEP`] bytes of a child's stderr, read on a thread of its
/// own so a child that prints a lot never blocks on a full pipe.
#[derive(Clone)]
pub struct StderrTail(Arc<Tail>);

struct Tail {
    /// Read only with `kept` locked, so what has left the pipe is in `kept`.
    #[cfg(unix)]
    pipe: File,
    kept: Mutex<Kept>,
    ended: Condvar,
}

impl StderrTail {
    /// Start reading `pipe` until it ends.
    #[cfg(unix)]
    pub fn follow(pipe: impl Into<OwnedFd>) -> StderrTail {
        let tail = StderrTail::unread(pipe.into().into());
        let reader = tail.clone();
        std::thread::spawn(move || {
            while !reader.catch_up().ended {
                if ready(&reader.0.pipe, libc::POLLIN, Duration::from_secs(60)).is_err() {
                    reader.lock().ended = true;
                    reader.0.ended.notify_all();
                }
            }
        });
        tail
    }

    /// Start reading `pipe` until it ends. No `ssh` runs from Windows
    /// ([`crate::ssh_supported`]), so there [`text`](Self::text) has only what
    /// the thread got to.
    #[cfg(not(unix))]
    pub fn follow(mut pipe: impl Read + Send + 'static) -> StderrTail {
        let tail = StderrTail(Arc::new(Tail { kept: Mutex::default(), ended: Condvar::new() }));
        let reader = tail.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; STDERR_KEEP];
            while !reader.lock().ended {
                let read = pipe.read(&mut chunk);
                reader.lock().take_in(read, &chunk);
            }
            reader.0.ended.notify_all();
        });
        tail
    }

    /// A tail with no thread reading `pipe` yet.
    #[cfg(unix)]
    fn unread(pipe: File) -> StderrTail {
        StderrTail(Arc::new(Tail { pipe, kept: Mutex::default(), ended: Condvar::new() }))
    }

    /// Read what is in the pipe now, without waiting for more.
    #[cfg(unix)]
    fn catch_up(&self) -> MutexGuard<'_, Kept> {
        let mut kept = self.lock();
        let mut chunk = [0u8; STDERR_KEEP];
        // Past a full pipe, it is being printed as this reads.
        let mut left = PIPE_HOLDS;
        while !kept.ended && left > 0 && ready(&self.0.pipe, libc::POLLIN, Duration::ZERO).unwrap_or(false) {
            let read = (&self.0.pipe).read(&mut chunk);
            left = left.saturating_sub(*read.as_ref().unwrap_or(&0));
            kept.take_in(read, &chunk);
        }
        if kept.ended {
            self.0.ended.notify_all();
        }
        kept
    }

    #[cfg(not(unix))]
    fn catch_up(&self) -> MutexGuard<'_, Kept> {
        self.lock()
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.0.kept.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Wait until the pipe ends, for the last words of whatever a child that
    /// just exited had started. `max` bounds it: a ControlMaster the child left
    /// behind can hold the pipe open for minutes.
    pub fn wait_end(&self, max: Duration) {
        let until = Instant::now() + max;
        let mut kept = self.lock();
        while !kept.ended {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            kept = self.0.ended.wait_timeout(kept, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// The end of what it has printed so far. That includes everything a child
    /// that has exited printed itself: the reading thread can be behind, on a
    /// busy machine for longer than anyone waits, so this doesn't rely on it.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.catch_up().bytes).into_owned()
    }
}

// ===========================================================================
// Sorting a failure
// ===========================================================================

/// Which part of a connection to a machine failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedPart {
    /// SSH didn't connect, or lost its connection: refused, timed out, no
    /// route, a name that doesn't resolve.
    Ssh,
    /// SSH reached the machine, which refused the sign-in, or whose host key
    /// isn't trusted.
    SignIn,
    /// Shelbi's own connection: the far command didn't run or failed, or the
    /// shared connection (the ControlMaster) broke. Also anything that ended
    /// without SSH naming a connection error; with no
    /// [`line`](ConnectionFailure::line) to go on, only a plain `ssh` to the
    /// machine can say for sure.
    Shelbi,
}

/// Why a connection to a machine failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionFailure {
    pub part: FailedPart,
    /// The child's exit code; `None` when a signal ended it, or it never ran
    /// or hasn't ended.
    pub code: Option<i32>,
    /// The last thing it said ([`last_line`]); `None` when it said nothing.
    pub line: Option<String>,
    /// Tailscale holds the sign-in until someone approves it here. Never read
    /// from `line`, which the machine can have written.
    pub approval: Option<ApprovalLink>,
}

impl ConnectionFailure {
    /// A connection that went quiet: nothing exited, nothing was said.
    pub fn silent() -> ConnectionFailure {
        classify_failure(None, "")
    }

    /// Whether SSH is known to have worked: the far side's own exit code came
    /// back.
    pub fn ssh_worked(&self) -> bool {
        self.code.is_some_and(|code| code != SSH_FAILED)
    }

    /// The relay's failure in a few words, for a table cell.
    pub fn relay_reason(&self, host: &str) -> String {
        match &self.line {
            Some(line) => format!("relay to `{host}`: {line}"),
            None => format!("relay to `{host}` is unreachable"),
        }
    }

    /// The failure as a sentence, for someone waiting on `host`. It says SSH
    /// works only when that is known.
    pub fn explain(&self, host: &str) -> String {
        match &self.line {
            Some(line) if self.ssh_worked() => {
                format!("SSH to {host} works, but Shelbi's connection to it didn't start: {line}")
            }
            Some(line) => format!("`{host}` is unreachable: {line}"),
            None => format!("`{host}` is unreachable"),
        }
    }
}

/// A connection that couldn't be started on this machine at all.
impl From<shelbi_core::Error> for ConnectionFailure {
    fn from(e: shelbi_core::Error) -> Self {
        ConnectionFailure {
            part: FailedPart::Shelbi,
            code: None,
            line: last_line(&e.to_string()),
            approval: None,
        }
    }
}

/// A command that gave no output to read: it couldn't run, didn't end in time,
/// or waits for an approval ([`crate::NeedsApproval`]).
impl From<std::io::Error> for ConnectionFailure {
    fn from(e: std::io::Error) -> Self {
        let said = e.to_string();
        match approval_of(&e).cloned() {
            Some(link) => {
                ConnectionFailure { part: FailedPart::SignIn, code: None, line: Some(said), approval: Some(link) }
            }
            None => classify_failure(None, &said),
        }
    }
}

/// The shared connection's own errors. They can carry a connection error's
/// words (`Control socket connect(…): Connection refused`), so they are looked
/// for first.
///
/// Narrower than [`classify_mux_failure`](crate::classify_mux_failure), which
/// asks whether a fresh connection is worth a try and so also takes a reset or
/// closed connection. Those are SSH's here.
const MASTER_MARKERS: &[&str] = &[
    "mux_client",
    "read from master failed",
    "control socket",
    "controlsocket",
    "controlpath",
    "unix_listener",
];

/// What `ssh` says when it couldn't connect, or lost the connection.
const SSH_MARKERS: &[&str] = &[
    "ssh: connect to host",
    "could not resolve hostname",
    "kex_exchange_identification",
    "banner exchange",
    "connection refused",
    "timed out",
    "no route to host",
    "network is unreachable",
    "network is down",
    "host is down",
    "connection closed",
    "closed by remote host",
    "connection reset",
    "client_loop:",
    "not responding",
];

/// How a Tailscale SSH server starts the line that says why it refused someone.
const TAILSCALE: &str = "tailscale:";

/// What `ssh` adds to its stderr at `LogLevel=INFO`, by how each line starts:
/// its notices about a new host key, a forward or the key exchange, and
/// Tailscale's own comments on a sign-in that worked. None is ever why a
/// connection failed.
const CHATTER: &[&str] = &["#", "warning: ", "** ", "allocated port ", "shared connection to "];

/// `stderr` from a connection opened at `LogLevel=INFO`
/// ([`hears_tailscale`](crate::hears_tailscale)), without what that level
/// added, except what it was raised for: Tailscale's refusal, and the link it
/// waits for.
pub fn without_chatter(stderr: &str) -> String {
    let link = asked_link(stderr);
    let is_chatter = |line: &&str| {
        if link.as_ref().is_some_and(|link| line.contains(link)) {
            return false;
        }
        let line = line.trim_start().to_ascii_lowercase();
        CHATTER.iter().any(|start| line.starts_with(start))
    };
    stderr.split_inclusive('\n').filter(|line| !is_chatter(line)).collect()
}

/// Why Tailscale SSH refused the sign-in, if it did: "tailscale: tailnet policy
/// does not permit you to SSH as user …".
pub fn tailscale_line(stderr: &str) -> Option<String> {
    let says = |line: &&str| line.trim_start().to_ascii_lowercase().starts_with(TAILSCALE);
    last_line(stderr.split(['\n', '\r']).rfind(says)?)
}

/// The word that stands where Tailscale's SSH server puts the link someone has to
/// open before it lets a sign-in through ("# To authenticate, visit:
/// https://…"). `None` once it has. Anyone can print such a line, so on its own
/// it means nothing: [`crate::open_shared`] decides.
pub(crate) fn asked_link(stderr: &str) -> Option<String> {
    let mut link = None;
    // A line still being read could hold half a link.
    for line in stderr.split_inclusive('\n').filter(|line| line.ends_with('\n')) {
        let said = line.to_ascii_lowercase();
        if said.contains("to authenticate, visit") {
            link = line.split_whitespace().find(|word| word.starts_with("https://"));
        } else if said.contains("authentication checked") {
            link = None;
        }
    }
    link.map(str::to_string)
}

/// Sort a connection's exit `code` (`None` when it has none) and its `stderr`
/// into what failed and what it said last.
pub fn classify_failure(code: Option<i32>, stderr: &str) -> ConnectionFailure {
    let ssh_worked = code.is_some_and(|code| code != SSH_FAILED);
    // It says why, and `ssh` can still say that the connection closed after.
    if let Some(refusal) = tailscale_line(stderr).filter(|_| !ssh_worked) {
        return ConnectionFailure { part: FailedPart::SignIn, code, line: Some(refusal), approval: None };
    }
    let part = if ssh_worked {
        // The far side's own exit code: SSH did its job.
        FailedPart::Shelbi
    } else {
        let parts: Vec<FailedPart> = stderr.lines().filter_map(line_part).collect();
        if parts.contains(&FailedPart::SignIn) {
            // A refusal is often followed by "Connection closed by …".
            FailedPart::SignIn
        } else {
            // The last line that says: `ssh` complains about a dead shared
            // connection and then tries a direct one.
            parts.last().copied().unwrap_or(FailedPart::Shelbi)
        }
    };
    ConnectionFailure {
        part,
        code,
        line: last_line(stderr),
        approval: None,
    }
}

/// The part one line of stderr blames, if `ssh` wrote it.
fn line_part(line: &str) -> Option<FailedPart> {
    let line = line.trim().to_ascii_lowercase();
    let has = |markers: &[&str]| markers.iter().any(|m| line.contains(m));
    if line.contains("(os error ") {
        // The far `shelbi relay` talking (Rust's wording), not `ssh`.
        None
    } else if has(MASTER_MARKERS) {
        Some(FailedPart::Shelbi)
    } else if line.starts_with(TAILSCALE) || has(HOST_KEY_MARKERS) || has(AUTH_MARKERS) {
        Some(FailedPart::SignIn)
    } else if has(SSH_MARKERS) {
        Some(FailedPart::Ssh)
    } else {
        None
    }
}

/// The last line of `stderr` that says anything, ready to follow a colon:
/// without `ssh`'s own `ssh: connect to host … port …:` (the reader knows
/// which host), terminal codes or a final period, and cut to a readable
/// length.
pub fn last_line(stderr: &str) -> Option<String> {
    let line = stderr.split(['\n', '\r']).map(plain).rfind(|l| !l.is_empty())?;
    let said = line.strip_prefix("ssh: ").unwrap_or(&line);
    let said = said
        .strip_prefix("connect to host ")
        .and_then(|rest| rest.split_once(": "))
        .map_or(said, |(_, why)| why);
    let said = said.trim_end_matches('.');
    if said.is_empty() {
        return Some(line);
    }
    if said.chars().count() <= LINE_MAX {
        return Some(said.to_string());
    }
    let cut: String = said.chars().take(LINE_MAX - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// `line` without color codes and control characters, trimmed.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.next_if_eq(&'[').is_some() {
            // A CSI sequence runs to its first byte in `@`..=`~`.
            while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {}
        } else if c == '\t' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As on a machine too busy to run the reading thread, with something else
    /// holding the pipe so that it never ends.
    #[cfg(unix)]
    #[test]
    fn the_text_has_what_was_printed_before_the_thread_reads_it() {
        use std::io::Write;
        let (read, mut write) = std::io::pipe().unwrap();
        let tail = StderrTail::unread(OwnedFd::from(read).into());
        assert_eq!(tail.text(), "");
        write.write_all(b"Connection refused\n").unwrap();
        assert_eq!(tail.text(), "Connection refused\n");
        write.write_all(&[b'.'; 2 * STDERR_KEEP]).unwrap();
        write.write_all(b"\nout of memory\n").unwrap();
        let text = tail.text();
        assert_eq!((text.len(), last_line(&text).as_deref()), (STDERR_KEEP, Some("out of memory")));
    }

    fn line(stderr: &str) -> String {
        last_line(stderr).expect("a line")
    }

    #[test]
    fn ssh_that_never_connected_is_sshs_failure() {
        for (stderr, said) in [
            ("ssh: connect to host devbox port 22: Connection refused\r\n", "Connection refused"),
            ("ssh: connect to host devbox port 22: Operation timed out\r\n", "Operation timed out"),
            ("ssh: connect to host fe80::1 port 22: No route to host", "No route to host"),
            (
                "ssh: Could not resolve hostname devbox: nodename nor servname provided, or not known",
                "Could not resolve hostname devbox: nodename nor servname provided, or not known",
            ),
            (
                "kex_exchange_identification: Connection closed by remote host\r\nConnection closed by 100.64.0.7 port 22",
                "Connection closed by 100.64.0.7 port 22",
            ),
            ("Timeout, server devbox not responding.", "Timeout, server devbox not responding"),
            // A connection that was up, then dropped.
            ("client_loop: send disconnect: Broken pipe", "client_loop: send disconnect: Broken pipe"),
        ] {
            let failure = classify_failure(Some(255), stderr);
            assert_eq!(failure.part, FailedPart::Ssh, "{stderr}");
            assert_eq!(failure.line.as_deref(), Some(said), "{stderr}");
            assert_eq!(failure.relay_reason("devbox"), format!("relay to `devbox`: {said}"));
            assert!(!failure.ssh_worked(), "{stderr}");
        }
    }

    #[test]
    fn a_refused_sign_in_is_neither_ssh_nor_shelbi() {
        for stderr in [
            "jlong@devbox: Permission denied (publickey).",
            "Host key verification failed.\r\nConnection closed by 100.64.0.7 port 22",
            "tailscale: tailnet policy does not permit you to SSH to this node\r\nConnection closed by 100.64.0.7 port 22",
        ] {
            assert_eq!(classify_failure(Some(255), stderr).part, FailedPart::SignIn, "{stderr}");
        }
    }

    const REFUSAL: &str = "tailscale: tailnet policy does not permit you to SSH as user \"root\"";

    #[test]
    fn tailscales_refusal_is_the_reason_whatever_ssh_says_after_it() {
        for after in ["", "Connection closed by 100.64.0.7 port 22\r\n", "root@devbox: Permission denied (tailscale).\r\n"] {
            let failure = classify_failure(Some(255), &format!("{REFUSAL}\r\n{after}"));
            assert_eq!(failure.part, FailedPart::SignIn);
            assert_eq!(failure.relay_reason("devbox"), format!("relay to `devbox`: {REFUSAL}"));
        }
        // Signed in: whatever the far command prints is its own.
        let failure = classify_failure(Some(1), &format!("{REFUSAL}\nno home directory\n"));
        assert_eq!((failure.part, failure.line.as_deref()), (FailedPart::Shelbi, Some("no home directory")));
    }

    #[test]
    fn what_ssh_printed_is_never_an_approval() {
        let link = "https://login.tailscale.com/a/1";
        for said in [format!("approve the sign-in on Tailscale: {link}\n"), format!("# To authenticate, visit: {link}\n")] {
            for code in [Some(255), Some(1), None] {
                assert_eq!(classify_failure(code, &said).approval, None, "{code:?} {said}");
            }
            let killed = std::io::Error::new(std::io::ErrorKind::TimedOut, said);
            assert_eq!(ConnectionFailure::from(killed).approval, None);
        }
        let link = ApprovalLink::read(link).unwrap();
        let waits = ConnectionFailure::from(std::io::Error::from(crate::NeedsApproval(link.clone())));
        assert_eq!((waits.part, waits.ssh_worked()), (FailedPart::SignIn, false));
        assert_eq!(waits.line.unwrap(), format!("approve the sign-in on Tailscale: {link}"));
        assert_eq!(waits.approval, Some(link));
    }

    #[test]
    fn what_info_adds_is_never_the_reason() {
        let chatter = "Warning: Permanently added 'devbox' (ED25519) to the list of known hosts.\r\n\
                       # Authentication checked with Tailscale SSH.\r\n\
                       # Time since last authentication: 3h\r\n\
                       ** WARNING: connection is not using a post-quantum key exchange algorithm.\r\n\
                       Warning: remote port forwarding failed for listen path /tmp/shelbi.sock\r\n";
        // A relay that then died without a word reads as it does at ERROR.
        assert_eq!(classify_failure(Some(255), &without_chatter(chatter)), classify_failure(Some(255), ""));
        for said in [REFUSAL, "Timeout, server devbox not responding.", "mux_client_request_session: read from master failed"] {
            assert_eq!(without_chatter(&format!("{chatter}{said}\r\n")), format!("{said}\r\n"));
        }
    }

    /// Failure catalog row 34: SSH works, but the relay doesn't start.
    #[test]
    fn a_relay_failure_never_blames_ssh() {
        for (code, stderr, said) in [
            (127, "zsh:1: command not found: shelbi\n", "zsh:1: command not found: shelbi"),
            (126, "sh: /opt/shelbi: cannot execute: Exec format error", "sh: /opt/shelbi: cannot execute: Exec format error"),
            // Its own trouble reaching something else isn't SSH's, whatever the words.
            (1, "Error: hub.sock: Connection refused (os error 111)", "Error: hub.sock: Connection refused (os error 111)"),
        ] {
            let failure = classify_failure(Some(code), stderr);
            assert_eq!(failure.part, FailedPart::Shelbi, "{stderr}");
            assert!(failure.ssh_worked(), "{stderr}");
            assert_eq!(failure.relay_reason("devbox"), format!("relay to `devbox`: {said}"));
            assert_eq!(
                failure.explain("devbox"),
                format!("SSH to devbox works, but Shelbi's connection to it didn't start: {said}")
            );
        }
    }

    /// Failure catalog row 35: the shared connection breaks.
    #[test]
    fn a_broken_master_is_shelbis_failure() {
        for stderr in [
            "",
            " \r\n",
            "mux_client_request_session: read from master failed: Broken pipe",
            "Control socket connect(/h/.shelbi/ssh/abc): Connection refused",
            "ControlSocket /h/.shelbi/ssh/abc already exists, disabling multiplexing",
        ] {
            let failure = classify_failure(Some(255), stderr);
            assert_eq!(failure.part, FailedPart::Shelbi, "{stderr:?}");
            // Shelbi's, but nothing proved SSH works, so nothing says it does.
            assert!(!failure.explain("devbox").contains("works"), "{stderr:?}");
        }
    }

    #[test]
    fn a_dead_master_doesnt_hide_the_direct_connections_error() {
        let failure = classify_failure(
            Some(255),
            "Control socket connect(/h/x): Connection refused\nssh: connect to host devbox port 22: Connection refused",
        );
        assert_eq!(failure.part, FailedPart::Ssh);
        // Nor does what the far relay logged before SSH dropped.
        let failure = classify_failure(
            Some(255),
            "WARN relay: hub.sock: Permission denied (os error 13)\nTimeout, server devbox not responding.",
        );
        assert_eq!(failure.part, FailedPart::Ssh);
    }

    #[test]
    fn silence_reads_as_it_always_has() {
        for failure in [
            ConnectionFailure::silent(),
            classify_failure(Some(255), ""),
            classify_failure(Some(0), "\n\n"),
        ] {
            assert_eq!(failure.line, None);
            assert_eq!(failure.relay_reason("devbox"), "relay to `devbox` is unreachable");
            assert_eq!(failure.explain("devbox"), "`devbox` is unreachable");
        }
    }

    #[test]
    fn a_line_is_fit_for_a_table_cell() {
        assert_eq!(line("first\nlast\n\n  \r\n"), "last");
        assert_eq!(line("10%\r50%\rgave up\r"), "gave up");
        assert_eq!(line("\u{1b}[2m12:00\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m\tno\u{7} home"), "12:00 ERROR no home");
        assert_eq!(line("..."), "...");
        let long = line(&"é".repeat(5000));
        assert_eq!(long.chars().count(), LINE_MAX);
        assert!(long.ends_with('…'));
        assert_eq!(last_line(""), None);
        assert_eq!(last_line("\u{1b}[0m\n"), None);
    }

    #[test]
    fn the_tail_keeps_the_end_of_a_flood() {
        let mut flood = "é noise\n".repeat(100_000).into_bytes();
        flood.extend_from_slice("the last word\n".as_bytes());
        let (reader, mut writer) = std::io::pipe().unwrap();
        let tail = StderrTail::follow(reader);
        std::io::Write::write_all(&mut writer, &flood).unwrap();
        drop(writer);
        tail.wait_end(Duration::from_secs(10));
        assert!(tail.lock().ended);
        assert_eq!(tail.lock().bytes.len(), STDERR_KEEP);
        assert_eq!(line(&tail.text()), "the last word");
    }

    #[test]
    fn waiting_for_the_end_gives_up_on_a_held_pipe() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        std::io::Write::write_all(&mut writer, b"so far\n").unwrap();
        let tail = StderrTail::follow(reader);
        let until = Instant::now() + Duration::from_secs(10);
        while tail.text().is_empty() && Instant::now() < until {
            tail.wait_end(Duration::from_millis(5));
        }
        assert!(!tail.lock().ended);
        assert_eq!(tail.text(), "so far\n");
        drop(writer);
        tail.wait_end(Duration::from_secs(10));
        assert!(tail.lock().ended);
    }
}
