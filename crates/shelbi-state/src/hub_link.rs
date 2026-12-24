//! A Shelbi command's line to the hub daemon its pane belongs to.
//!
//! A worker's environment names the hub: `SHELBI_HUB_ADDR` (scheme-tagged,
//! `unix:<path>` or `tcp:<host>:<port>`, set for a session on another machine)
//! or the plain `SHELBI_HUB_SOCK` path (set for every session on the hub, and
//! beside the address wherever the hub's socket is forwarded as one). A command
//! whose state lives on the hub asks there ([`HubAddr::ask`]) instead of
//! reading this machine's store, which may belong to another project of the
//! same name, or not exist.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use shelbi_core::platform::ipc::{PeerReader, UnixStream};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

/// The variable naming the hub of a session on another machine.
pub const HUB_ADDR_ENV: &str = "SHELBI_HUB_ADDR";

const HUB_SOCK_ENV: &str = "SHELBI_HUB_SOCK";

/// Where a pane's hub daemon listens, as [`HUB_ADDR_ENV`] spells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubAddr(String);

/// Why the hub gave no answer.
#[derive(Debug)]
pub enum AskError {
    /// Nothing accepts connections at the address.
    Unreachable(std::io::Error),
    /// It took the connection and gave no answer this command understands: a
    /// daemon older than the verb, or a forward whose far end is gone.
    NoAnswer(String),
}

impl std::fmt::Display for AskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AskError::Unreachable(e) => write!(f, "the hub can't be reached: {e}"),
            AskError::NoAnswer(why) => write!(f, "the hub didn't answer: {why}"),
        }
    }
}

impl std::error::Error for AskError {}

impl HubAddr {
    /// `addr` as [`HUB_ADDR_ENV`] spells it; a bare path is a Unix socket.
    pub fn new(addr: impl Into<String>) -> Self {
        Self(addr.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The hub this pane's environment names, wherever it is.
    pub fn from_env() -> Option<Self> {
        named_addr().or_else(|| own_sock_var().map(|s| Self(format!("unix:{s}"))))
    }

    /// The hub on **another machine** this pane belongs to, with whether the
    /// environment settles that. `None` when the pane's hub is this machine's
    /// (its `SHELBI_HUB_SOCK` is this Shelbi home's own socket, whatever address
    /// it inherited) or it names none.
    ///
    /// Only a launch on another machine sets [`HUB_ADDR_ENV`], so with one the
    /// answer is sure. A lone `SHELBI_HUB_SOCK` somewhere else may also be this
    /// machine's hub under a custom socket path: not sure, so the caller lets
    /// the hub say.
    pub fn elsewhere() -> Option<(Self, bool)> {
        let sock = own_sock_var();
        if sock.as_deref().is_some_and(|s| is_own_socket(Path::new(s))) {
            return None;
        }
        match named_addr() {
            Some(addr) => Some((addr, true)),
            None => sock.map(|s| (Self(format!("unix:{s}")), false)),
        }
    }

    /// Whether anything accepts connections there.
    pub fn accepts(&self) -> bool {
        match self.0.strip_prefix("tcp:") {
            Some(hostport) => TcpStream::connect(hostport).is_ok(),
            None => UnixStream::connect(self.0.strip_prefix("unix:").unwrap_or(&self.0)).is_ok(),
        }
    }

    /// Send `message` as one line and return the hub's JSON answer (the line
    /// carrying an `ok` field), waiting up to `wait` for it.
    pub fn ask(&self, message: &Value, wait: Duration) -> Result<Value, AskError> {
        self.ask_with_body(message, &[], wait)
    }

    /// [`ask`](Self::ask), with `body` right after the message's line, for a
    /// verb that takes more than the hub reads as one line.
    pub fn ask_with_body(&self, message: &Value, body: &[u8], wait: Duration) -> Result<Value, AskError> {
        let mut sent = message.to_string().into_bytes();
        sent.push(b'\n');
        sent.extend_from_slice(body);
        let text = if let Some(hostport) = self.0.strip_prefix("tcp:") {
            let stream = TcpStream::connect(hostport).map_err(AskError::Unreachable)?;
            let _ = stream.set_read_timeout(Some(wait));
            let _ = stream.set_write_timeout(Some(wait));
            (&stream)
                .write_all(&sent)
                .and_then(|()| stream.shutdown(Shutdown::Write))
                .and_then(|()| hear_out(&stream))
        } else {
            let path = self.0.strip_prefix("unix:").unwrap_or(&self.0);
            let stream = UnixStream::connect(path).map_err(AskError::Unreachable)?;
            let _ = stream.set_read_timeout(Some(wait));
            let _ = stream.set_write_timeout(Some(wait));
            (&stream)
                .write_all(&sent)
                .and_then(|()| stream.shutdown(Shutdown::Write))
                .and_then(|()| hear_out(PeerReader(&stream)))
        };
        parse_answer(&text.map_err(|e| {
            AskError::NoAnswer(match e.kind() {
                ErrorKind::WouldBlock | ErrorKind::TimedOut => format!("nothing came back within {}s", wait.as_secs()),
                _ => e.to_string(),
            })
        })?)
    }
}

fn named_addr() -> Option<HubAddr> {
    std::env::var(HUB_ADDR_ENV).ok().filter(|a| !a.is_empty()).map(HubAddr)
}

/// `SHELBI_HUB_SOCK`, which a test binary never reads as the live hub's.
fn own_sock_var() -> Option<String> {
    crate::root::socket_override(HUB_SOCK_ENV)
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
}

/// Whether `sock` is the socket this Shelbi home's own daemon listens on.
fn is_own_socket(sock: &Path) -> bool {
    let Ok(home) = crate::shelbi_home() else {
        return false;
    };
    if sock == home.join("hub.sock") {
        return true;
    }
    let same_dir = match (sock.parent().map(Path::canonicalize), home.canonicalize()) {
        (Some(Ok(a)), Ok(b)) => a == b,
        _ => false,
    };
    same_dir && sock.file_name() == Some("hub.sock".as_ref())
}

/// Everything the hub says until it closes. Once its answer is in, a close that
/// goes wrong doesn't matter: Windows can lose one, or report it as a reset.
fn hear_out(mut from: impl Read) -> std::io::Result<String> {
    let mut said = Vec::new();
    let closed = from.read_to_end(&mut said);
    let said = String::from_utf8(said).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;
    match closed {
        Err(e) if parse_answer(&said).is_err() => Err(e),
        _ => Ok(said),
    }
}

/// The answer line. The daemon may lead with a hello.
fn parse_answer(text: &str) -> Result<Value, AskError> {
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v.get("ok").is_some())
        .ok_or_else(|| {
            AskError::NoAnswer(
                "it may be older than this shelbi (run `shelbi reload` there), or the connection to it is down".into(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_found_past_a_hello_line() {
        let answer = parse_answer("{\"daemon\":\"hello\"}\n{\"ok\":true}\n").unwrap();
        assert_eq!(answer["ok"], true);
        assert!(parse_answer("ok\n").unwrap_err().to_string().contains("didn't answer"));
        assert!(parse_answer("").unwrap_err().to_string().contains("shelbi reload"));
    }

    #[test]
    fn an_answer_outlives_a_close_that_goes_wrong() {
        /// Says its piece, then fails as a reset or a timed-out read does.
        struct Cut(&'static [u8]);
        impl Read for Cut {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                match std::mem::take(&mut self.0) {
                    [] => Err(ErrorKind::ConnectionReset.into()),
                    said => (&*said).read(buf),
                }
            }
        }
        assert_eq!(hear_out(Cut(b"{\"ok\":true}\n")).unwrap(), "{\"ok\":true}\n");
        // Half an answer, or only a hello, is still a failure.
        for said in [&b""[..], b"{\"ok\":tr", b"{\"daemon\":\"hello\"}\n"] {
            assert_eq!(hear_out(Cut(said)).unwrap_err().kind(), ErrorKind::ConnectionReset);
        }
    }

    #[test]
    fn a_pane_s_hub_is_elsewhere_unless_its_socket_is_this_home_s() {
        let _lock = crate::test_lock::LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!("shelbi-hub-link-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let _sock = crate::test_lock::SockGuard::unset();
        let vars = ["SHELBI_HOME", HUB_ADDR_ENV];
        let saved: Vec<_> = vars.iter().map(std::env::var_os).collect();
        std::env::set_var("SHELBI_HOME", &home);
        let with = |addr: Option<&str>, sock: Option<&str>| {
            for (var, value) in [(HUB_ADDR_ENV, addr), (HUB_SOCK_ENV, sock)] {
                match value {
                    Some(v) => std::env::set_var(var, v),
                    None => std::env::remove_var(var),
                }
            }
            HubAddr::elsewhere().map(|(a, sure)| (a.0, sure))
        };
        let own = home.join("hub.sock");
        let own = own.to_str().unwrap();
        let got = [
            with(None, None),
            // On the hub, even with an address inherited from a daemon that
            // another hub started over SSH.
            with(None, Some(own)),
            with(Some("unix:/tmp/shelbi-hub-1.sock"), Some(own)),
            // Another machine: a forwarded socket, or a TCP loopback.
            with(Some("unix:/tmp/shelbi-hub-1.sock"), Some("/tmp/shelbi-hub-1.sock")),
            with(Some("tcp:127.0.0.1:4100"), None),
            // Only the socket: perhaps this machine's, under a custom path.
            with(None, Some("/tmp/shelbi-hub-1.sock")),
        ];
        for (var, value) in vars.iter().zip(saved) {
            match value {
                Some(v) => std::env::set_var(var, v),
                None => std::env::remove_var(var),
            }
        }
        let _ = std::fs::remove_dir_all(&home);
        let unix = || "unix:/tmp/shelbi-hub-1.sock".to_string();
        assert_eq!(
            got,
            [
                None,
                None,
                None,
                Some((unix(), true)),
                Some(("tcp:127.0.0.1:4100".into(), true)),
                Some((unix(), false)),
            ]
        );
    }
}
