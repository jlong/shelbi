//! Shelbi's `nc` shim (`src/commands/win_shims_nc.sh`) and `shelbi __hub-send`
//! together: run through the POSIX shell with the shim first on `PATH`, the
//! hub sends agents make (`printf ... | nc -U "$SHELBI_HUB_SOCK"`, the Stop
//! hook's `nc -N -U ...`) reach a real Unix socket listener and print its reply.
//! The shim is only put on sessions' `PATH` on Windows, where Git Bash has no
//! `nc`, but it behaves the same under any `sh`.

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use shelbi_core::platform::ipc::UnixListener;

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");
const NC_SCRIPT: &str = include_str!("../src/commands/win_shims_nc.sh");

mod common;
use common::tmp_dir;

/// The shim, written as `nc` into `dir`.
fn install_shim(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    shelbi_state::test_support::write_executable(dir.join("nc"), NC_SCRIPT);
}

/// Run `line` through the POSIX shell with `shims` first on `PATH`.
fn sh_with_shims(shims: &Path, line: &str, sock: &Path) -> std::process::Output {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(shims.to_path_buf()).chain(std::env::split_paths(&inherited)))
        .unwrap();
    Command::new(shelbi_core::platform::posix_shell())
        .arg("-c")
        .arg(line)
        .env("PATH", path)
        .env("SOCK", sock)
        .env("SHELBI_BIN", BIN)
        .output()
        .unwrap()
}

/// Accept one connection on `sock`, answer `ok\n` after the client's EOF, and
/// hand back what it sent.
fn listen_once(sock: &Path) -> std::thread::JoinHandle<Vec<u8>> {
    let _ = std::fs::remove_file(sock);
    let listener = UnixListener::bind(sock).unwrap();
    std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut got = Vec::new();
        conn.read_to_end(&mut got).unwrap();
        conn.write_all(b"ok\n").unwrap();
        got
    })
}

#[test]
fn nc_dash_u_sends_stdin_to_the_socket_and_prints_the_reply() {
    let dir = tempfile::tempdir().unwrap();
    let shims = dir.path().join("win-shims");
    install_shim(&shims);
    let sock = tmp_dir().join(format!("shb-nc-{}.sock", std::process::id()));
    let server = listen_once(&sock);

    let out = sh_with_shims(&shims, r#"printf hello | nc -U "$SOCK""#, &sock);
    let _ = std::fs::remove_file(&sock);
    assert!(out.status.success(), "nc -U failed: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(server.join().unwrap(), b"hello");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
}

#[test]
fn the_stop_hooks_flavour_probe_and_send_work() {
    let dir = tempfile::tempdir().unwrap();
    let shims = dir.path().join("win-shims");
    install_shim(&shims);
    let sock = tmp_dir().join(format!("shb-ncN-{}.sock", std::process::id()));
    let server = listen_once(&sock);

    // The hook reads `nc -h` to choose `-N`, then sends with it.
    let line = r#"case "$(nc -h 2>&1)" in *"after EOF"*) ;; *) echo "no -N flavour" >&2; exit 9 ;; esac
printf '{"verb":"message-ack"}\n' | nc -N -U "$SOCK""#;
    let out = sh_with_shims(&shims, line, &sock);
    let _ = std::fs::remove_file(&sock);
    assert!(out.status.success(), "hook-style send failed: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(server.join().unwrap(), b"{\"verb\":\"message-ack\"}\n");
}

#[test]
fn a_missing_socket_fails_with_a_message() {
    let dir = tempfile::tempdir().unwrap();
    let shims = dir.path().join("win-shims");
    install_shim(&shims);
    let sock = dir.path().join("none.sock");
    let out = sh_with_shims(&shims, r#"printf x | nc -U "$SOCK""#, &sock);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no socket"), "{}", String::from_utf8_lossy(&out.stderr));
}
