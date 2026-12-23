//! Shelbi's `nc` shim (`src/commands/win_shims_nc.sh`) and `shelbi __hub-send`
//! together: run through the POSIX shell with the shim first on `PATH`, the
//! hub sends agents make (`printf ... | nc -U "$SHELBI_HUB_SOCK"`, the Stop
//! hook's `nc -N -U ...`) reach a real Unix socket listener and print its reply.
//! The shim is only put on sessions' `PATH` on Windows, where Git Bash has no
//! `nc`, but it behaves the same under any `sh`.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_core::child_output::Drain;
use shelbi_core::platform::ipc::{until_ready, UnixListener};
use shelbi_core::platform::{new_process_group, posix_shell, signal, signal_group};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");
const NC_SCRIPT: &str = include_str!("../src/commands/win_shims_nc.sh");

mod common;
use common::{tmp_dir, TEST_WAIT};

/// The shim, written as `nc` into `dir`.
fn install_shim(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    shelbi_state::test_support::write_executable(dir.join("nc"), NC_SCRIPT);
}

/// Run `line` through the POSIX shell with `shims` first on `PATH`. The shell
/// traces (`-x`) each command it starts to stderr, so when it is stuck past
/// [`TEST_WAIT`] the failure shows the one it was on, and where `listener` was.
/// That is longer than `__hub-send`'s own limit, so a send that gives up gets to
/// say why.
fn sh_with_shims(shims: &Path, line: &str, sock: &Path, listener: Option<&Listener>) -> Output {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(shims.to_path_buf()).chain(std::env::split_paths(&inherited)))
        .unwrap();
    let mut cmd = Command::new(posix_shell());
    cmd.args(["-x", "-c", line])
        .env("PATH", path)
        .env("SOCK", sock)
        .env("SHELBI_BIN", BIN)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    new_process_group(&mut cmd);
    let mut child = cmd.spawn().unwrap();
    let stdout = Drain::spawn(child.stdout.take().unwrap());
    let stderr = Drain::spawn(child.stderr.take().unwrap());

    let deadline = Instant::now() + TEST_WAIT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let listener = listener.map_or("none".into(), Listener::step);
            let _ = signal_group(child.id(), signal::SIGKILL);
            let _ = child.wait();
            let grace = Instant::now() + Duration::from_secs(2);
            panic!(
                "the shell was still running after {TEST_WAIT:?}\nlistener: {listener}\nstdout:\n{}\nstderr, ending with the command it was on:\n{}",
                String::from_utf8_lossy(&stdout.finish(grace)),
                String::from_utf8_lossy(&stderr.finish(grace)),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // The shell has ended, so its output is all there unless something it left
    // running holds the pipes.
    Output { status, stdout: stdout.finish(deadline), stderr: stderr.finish(deadline) }
}

/// A stand-in for the hub: takes one connection, answers `ok\n` after the
/// client's EOF, and keeps what it sent. Every wait ends by [`TEST_WAIT`].
struct Listener {
    step: Arc<Mutex<String>>,
    thread: std::thread::JoinHandle<std::io::Result<Vec<u8>>>,
}

impl Listener {
    fn once(sock: &Path) -> Self {
        let _ = std::fs::remove_file(sock);
        let listener = UnixListener::bind(sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        let step = Arc::new(Mutex::new(String::new()));
        let at = {
            let step = Arc::clone(&step);
            move |now: String| *step.lock().unwrap() = now
        };
        at("waiting for a connection".into());
        let deadline = Some(Instant::now() + TEST_WAIT);
        let thread = std::thread::spawn(move || {
            let (mut conn, _) = until_ready(deadline, || listener.accept())?;
            // Polled, as the hub reads: Windows can lose the wakeup for the
            // client's half-close (see `platform::ipc::PeerReader`).
            conn.set_nonblocking(true)?;
            let mut got = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                at(format!("connected, waiting for the client's EOF after {} bytes", got.len()));
                match until_ready(deadline, || conn.read(&mut chunk))? {
                    0 => break,
                    n => got.extend_from_slice(&chunk[..n]),
                }
            }
            at("answering".into());
            until_ready(deadline, || conn.write_all(b"ok\n"))?;
            at("done: it answered and closed".into());
            Ok(got)
        });
        Listener { step, thread }
    }

    fn step(&self) -> String {
        self.step.lock().unwrap().clone()
    }

    /// What the client sent.
    fn received(self) -> Vec<u8> {
        let got = self.thread.join().unwrap();
        got.unwrap_or_else(|e| panic!("the listener failed ({e}) while: {}", self.step.lock().unwrap()))
    }
}

#[test]
fn nc_dash_u_sends_stdin_to_the_socket_and_prints_the_reply() {
    let dir = tempfile::tempdir().unwrap();
    let shims = dir.path().join("win-shims");
    install_shim(&shims);
    let sock = tmp_dir().join(format!("shb-nc-{}.sock", std::process::id()));
    let server = Listener::once(&sock);

    let out = sh_with_shims(&shims, r#"printf hello | nc -U "$SOCK""#, &sock, Some(&server));
    let _ = std::fs::remove_file(&sock);
    assert!(
        out.status.success(),
        "nc -U failed, with the listener at '{}':\n{}",
        server.step(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(server.received(), b"hello");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
}

#[test]
fn the_stop_hooks_flavour_probe_and_send_work() {
    let dir = tempfile::tempdir().unwrap();
    let shims = dir.path().join("win-shims");
    install_shim(&shims);
    let sock = tmp_dir().join(format!("shb-ncN-{}.sock", std::process::id()));
    let server = Listener::once(&sock);

    // The hook reads `nc -h` to choose `-N`, then sends with it.
    let line = r#"case "$(nc -h 2>&1)" in *"after EOF"*) ;; *) echo "no -N flavour" >&2; exit 9 ;; esac
printf '{"verb":"message-ack"}\n' | nc -N -U "$SOCK""#;
    let out = sh_with_shims(&shims, line, &sock, Some(&server));
    let _ = std::fs::remove_file(&sock);
    assert!(
        out.status.success(),
        "hook-style send failed, with the listener at '{}':\n{}",
        server.step(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(server.received(), b"{\"verb\":\"message-ack\"}\n");
}

#[test]
fn a_missing_socket_fails_with_a_message() {
    let dir = tempfile::tempdir().unwrap();
    let shims = dir.path().join("win-shims");
    install_shim(&shims);
    let sock = dir.path().join("none.sock");
    let out = sh_with_shims(&shims, r#"printf x | nc -U "$SOCK""#, &sock, None);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no socket"), "{}", String::from_utf8_lossy(&out.stderr));
}
