//! `shelbi __hub-send <socket>`: what `nc -U <socket>` does for Shelbi's hub
//! clients, for hosts with no `nc` that speaks AF_UNIX.
//!
//! Agents ack messages and post events to the hub with
//! `printf '<json>' | nc -U "$SHELBI_HUB_SOCK"` (their instructions and the
//! Stop hook say so, and projects keep their own copies of those). Git Bash,
//! which runs an agent's shell commands on Windows, ships no `nc`, so there the
//! session's `PATH` leads with a small `nc` script ([`super::win_shims`]) that
//! hands the `-U` form to this verb. It works the same on every platform.

use std::io::{Read, Write};
use std::net::Shutdown;
use std::path::Path;

use anyhow::{bail, Context, Result};
use shelbi_core::platform::ipc::UnixStream;

/// Send all of stdin to the socket at `sock`, half-close, and copy whatever the
/// peer answers to stdout.
pub fn run(sock: &Path) -> Result<()> {
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).context("reading stdin")?;
    let reply = send(sock, &input)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&reply)?;
    out.flush()?;
    Ok(())
}

/// One exchange: `input` out, the write side closed so the peer sees EOF, then
/// everything the peer writes until it closes.
pub fn send(sock: &Path, input: &[u8]) -> Result<Vec<u8>> {
    // On Windows a connect to a missing path doesn't fail as NotFound.
    if std::fs::symlink_metadata(sock).is_err() {
        bail!("no socket at {}", sock.display());
    }
    let mut stream = UnixStream::connect(sock).with_context(|| format!("connecting to {}", sock.display()))?;
    stream.write_all(input).with_context(|| format!("writing to {}", sock.display()))?;
    stream.shutdown(Shutdown::Write).with_context(|| format!("closing {} for writing", sock.display()))?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).with_context(|| format!("reading from {}", sock.display()))?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::platform::ipc::UnixListener;

    #[test]
    fn sends_everything_and_returns_the_reply() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("hub.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            conn.read_to_end(&mut got).unwrap();
            conn.write_all(b"ok\n").unwrap();
            got
        });
        let reply = send(&sock, b"{\"verb\":\"event\"}\n").unwrap();
        assert_eq!(reply, b"ok\n");
        assert_eq!(server.join().unwrap(), b"{\"verb\":\"event\"}\n");
    }

    #[test]
    fn a_missing_socket_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let err = send(&dir.path().join("none.sock"), b"x").unwrap_err();
        assert!(err.to_string().contains("no socket"), "{err}");
    }
}
