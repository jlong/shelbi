//! `shelbi __hub-send <socket>`: what `nc -U <socket>` does for Shelbi's hub
//! clients, for hosts with no `nc` that speaks AF_UNIX.
//!
//! Agents ack messages and post events to the hub with
//! `printf '<json>' | nc -U "$SHELBI_HUB_SOCK"` (their instructions and the
//! Stop hook say so, and projects keep their own copies of those). Git Bash,
//! which runs an agent's shell commands on Windows, ships no `nc`, so there the
//! session's `PATH` leads with a small `nc` script ([`super::win_shims`]) that
//! hands the `-U` form to this verb. It works the same on every platform.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use shelbi_core::platform::ipc::{until_ready, UnixStream};

/// How long a send may take, from connecting to the hub's close. The hub
/// answers in milliseconds; this is for one that is stuck, or that a machine
/// under heavy load is slow to run.
const LIMIT: Duration = Duration::from_secs(30);

/// Send all of stdin to the socket at `sock`, half-close, and copy whatever the
/// peer answers to stdout. Like `nc`, it reads stdin for as long as the caller
/// keeps it open; from there on it ends within [`LIMIT`].
pub fn run(sock: &Path) -> Result<()> {
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).context("reading stdin")?;
    let reply = send(sock, &input, LIMIT)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&reply)?;
    out.flush()?;
    Ok(())
}

/// One exchange: `input` out, the write side closed so the peer sees EOF, then
/// everything the peer writes until it closes. It ends within `limit`: with
/// what the peer has answered by then, or, when that is nothing, with an error
/// that names the step it was on.
///
/// The socket is polled rather than read with a timeout, because Windows can
/// lose the wakeup for a peer's close (see
/// [`PeerReader`](shelbi_core::platform::ipc::PeerReader)).
fn send(sock: &Path, input: &[u8], limit: Duration) -> Result<Vec<u8>> {
    // On Windows a connect to a missing path doesn't fail as NotFound.
    if std::fs::symlink_metadata(sock).is_err() {
        bail!("no socket at {}", sock.display());
    }
    let deadline = Instant::now() + limit;
    let failed = |doing: &str, e: io::Error| {
        if e.kind() == io::ErrorKind::TimedOut {
            anyhow!("gave up after {limit:?} {doing} {}", sock.display())
        } else {
            anyhow::Error::new(e).context(format!("{doing} {}", sock.display()))
        }
    };

    let mut stream = connect(sock, limit).map_err(|e| failed("connecting to", e))?;
    stream.set_nonblocking(true).map_err(|e| failed("connecting to", e))?;
    let mut unsent = input;
    while !unsent.is_empty() {
        match until_ready(Some(deadline), || stream.write(unsent)) {
            Ok(0) => return Err(failed("writing to", io::ErrorKind::WriteZero.into())),
            Ok(n) => unsent = &unsent[n..],
            Err(e) => return Err(failed("writing to", e)),
        }
    }
    stream.shutdown(Shutdown::Write).map_err(|e| failed("closing for writing", e))?;

    let mut reply = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match until_ready(Some(deadline), || stream.read(&mut chunk)) {
            Ok(0) => return Ok(reply),
            Ok(n) => reply.extend_from_slice(&chunk[..n]),
            // The peer answered, then didn't close in time, or closed in the way
            // Windows sometimes reports as a reset. The answer stands.
            Err(e) if !reply.is_empty() && (e.kind() == io::ErrorKind::TimedOut || is_close(&e)) => return Ok(reply),
            Err(e) => return Err(failed("waiting for an answer from", e)),
        }
    }
}

fn is_close(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted)
}

/// Connect within `limit`, on a thread: a connect can block while the peer's
/// backlog is full, and takes no timeout.
fn connect(sock: &Path, limit: Duration) -> io::Result<UnixStream> {
    let (tx, rx) = mpsc::channel();
    let path = sock.to_path_buf();
    std::thread::spawn(move || tx.send(UnixStream::connect(path)));
    rx.recv_timeout(limit).unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TEST_WAIT;
    use shelbi_core::platform::ipc::{accept_within, PeerReader, UnixListener};

    /// A listener that takes one connection and hands it to `serve`.
    fn listening<T: Send + 'static>(
        serve: impl FnOnce(UnixStream) -> T + Send + 'static,
    ) -> (tempfile::TempDir, std::path::PathBuf, std::thread::JoinHandle<T>) {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("hub.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || serve(accept_within(&listener, TEST_WAIT).unwrap()));
        (dir, sock, server)
    }

    #[test]
    fn sends_everything_and_returns_the_reply() {
        // More than a socket buffer holds, so the write has to wait for the reader.
        let sent = vec![b'x'; 4 << 20];
        let (_dir, sock, server) = listening(|mut conn| {
            let mut got = Vec::new();
            PeerReader(&conn).read_to_end(&mut got).unwrap();
            conn.write_all(b"ok\n").unwrap();
            got.len()
        });
        assert_eq!(send(&sock, &sent, TEST_WAIT).unwrap(), b"ok\n");
        assert_eq!(server.join().unwrap(), sent.len());
    }

    #[test]
    fn a_hub_that_never_answers_is_an_error_naming_the_step() {
        let (hang_up, held) = mpsc::channel::<()>();
        let (_dir, sock, server) = listening(move |conn| {
            let _ = held.recv();
            drop(conn);
        });
        let err = send(&sock, b"{}\n", Duration::from_millis(200)).unwrap_err().to_string();
        assert!(err.contains("gave up after 200ms waiting for an answer from"), "{err}");
        drop(hang_up);
        server.join().unwrap();
    }

    #[test]
    fn a_hub_that_answers_and_never_closes_still_delivers_its_answer() {
        let (hang_up, held) = mpsc::channel::<()>();
        let (_dir, sock, server) = listening(move |mut conn| {
            conn.write_all(b"ok\n").unwrap();
            let _ = held.recv();
        });
        assert_eq!(send(&sock, b"{}\n", Duration::from_secs(2)).unwrap(), b"ok\n");
        drop(hang_up);
        server.join().unwrap();
    }

    #[test]
    fn a_missing_socket_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = send(&dir.path().join("none.sock"), b"x", TEST_WAIT).unwrap_err();
        assert!(err.to_string().contains("no socket"), "{err}");
    }
}
