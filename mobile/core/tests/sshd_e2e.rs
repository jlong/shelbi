//! The core against a real `sshd` and a real `shelbi relay`: pairing from a
//! code `shelbi remote pair` shows, connecting with the phone's key, a
//! changed host key, and the phone being removed on the machine.
//!
//! Off unless `SHELBI_TEST_REAL_SSHD=1` (it needs an unprivileged `sshd`, as
//! `crates/shelbi-cli/tests/remote_pairing_sshd.rs` does) and a `shelbi` built
//! from this checkout (`cargo build -p shelbi` at the root, or
//! `SHELBI_TEST_BIN`). Everything is in its own directory: the sshd reads its
//! own `authorized_keys` there, `HOME` and `SHELBI_ROOT` point there, and the
//! user's `~/.ssh`, `~/.shelbi` and hub are never read or written.

#![cfg(unix)]

mod support;

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use shelbi_mobile_core::state::ConnectionState;
use support::*;

const SSHD: &str = "/usr/sbin/sshd";

fn enabled() -> Option<PathBuf> {
    if std::env::var("SHELBI_TEST_REAL_SSHD").as_deref() != Ok("1") || !Path::new(SSHD).exists() {
        eprintln!("set SHELBI_TEST_REAL_SSHD=1 to run against a real sshd");
        return None;
    }
    let bin = shelbi_bin();
    if bin.is_none() {
        eprintln!(
            "no shelbi binary: build it at the root (cargo build -p shelbi) or set SHELBI_TEST_BIN"
        );
    }
    bin
}

/// A throwaway machine behind its own `sshd`.
struct Lab {
    root: PathBuf,
    port: u16,
    bin: PathBuf,
    sshd: Option<Child>,
    children: Vec<Child>,
}

impl Lab {
    fn new(bin: PathBuf) -> Lab {
        // Short, because session sockets live under SHELBI_ROOT.
        static LABS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = LABS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/smc-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.ssh")).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for key in ["hostkey", "hostkey2"] {
            let at = root.join(key).display().to_string();
            assert!(Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f", &at])
                .status()
                .unwrap()
                .success());
        }
        std::fs::write(root.join("home/.ssh/authorized_keys"), "# my own keys\n").unwrap();
        let mut lab = Lab {
            root,
            port: free_port(),
            bin,
            sshd: None,
            children: Vec::new(),
        };
        lab.start_sshd("hostkey");
        lab
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// (Re)start the sshd presenting the host key in `key`.
    fn start_sshd(&mut self, key: &str) {
        if let Some(mut old) = self.sshd.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        let at = |name: &str| self.path(name).display().to_string();
        std::fs::write(
            at("sshd_config"),
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {host_key}\nPidFile {pid}\n\
                 AuthorizedKeysFile {keys}\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
                 StrictModes no\nSetEnv HOME={home}\n",
                port = self.port,
                host_key = at(key),
                pid = at("sshd.pid"),
                keys = at("home/.ssh/authorized_keys"),
                home = at("home"),
            ),
        )
        .unwrap();
        let sshd = Command::new(SSHD)
            .args(["-D", "-f", &at("sshd_config"), "-E", &at("sshd.log")])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        self.sshd = Some(sshd);
        let until = Instant::now() + Duration::from_secs(20);
        while std::net::TcpStream::connect(("127.0.0.1", self.port)).is_err() {
            assert!(Instant::now() < until, "sshd didn't start");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn fingerprint(&self, key: &str) -> String {
        let out = Command::new("ssh-keygen")
            .arg("-lf")
            .arg(self.path(&format!("{key}.pub")))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string()
    }

    fn keys_text(&self) -> String {
        std::fs::read_to_string(self.path("home/.ssh/authorized_keys")).unwrap()
    }

    /// `shelbi` with this lab's home, and none of the live hub's.
    fn shelbi(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.args(args)
            .env("HOME", self.path("home"))
            .env("SHELBI_ROOT", self.path("sh"))
            .env_remove("SHELBI_HOME")
            .env_remove("SHELBI_HUB_SOCK")
            .env_remove("SHELBI_HUB_ADDR")
            .env_remove("SHELBI_CONTROL_SOCK");
        cmd
    }

    /// Show a code, as `shelbi remote pair --url` prints it.
    fn code(&mut self) -> String {
        let port = self.port.to_string();
        let mut pair = self
            .shelbi(&[
                "remote",
                "pair",
                "--no-tailscale",
                "--url",
                "--address",
                "127.0.0.1",
                "--port",
                &port,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(pair.stdout.take().unwrap());
        self.children.push(pair);
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                out.read_line(&mut line).unwrap() > 0,
                "pair ended before printing a code"
            );
            if line.starts_with("shelbi-remote://") {
                // Keep reading so its writes never block.
                std::thread::spawn(move || for _ in out.lines() {});
                return line.trim().to_string();
            }
        }
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(mut sshd) = self.sshd.take() {
            let _ = sshd.kill();
            let _ = sshd.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn pairs_connects_refuses_a_changed_host_key_and_sees_its_removal() {
    let Some(bin) = enabled() else { return };
    let mut lab = Lab::new(bin);
    let data = tempfile::tempdir().unwrap();
    let keys = Arc::new(SoftKeys::default());
    let core = core(data.path(), keys.clone());

    // The code names this sshd's host key, so nothing is asked.
    let offer = core.read_code(lab.code()).unwrap();
    assert_eq!(offer.host_key_full, lab.fingerprint("hostkey"));
    assert!(!offer.tailscale_ssh && !offer.confirm_host_key);

    // Pairing puts the phone's key on the machine, limited to the relay.
    let id = core.add(offer).unwrap();
    let added = lab.keys_text();
    let line = added.lines().last().unwrap();
    assert!(
        line.starts_with("restrict,command=") && line.contains("relay --device test-phone"),
        "{line}"
    );
    assert!(line.ends_with("shelbi-phone:test-phone"), "{line}");
    assert!(
        !added.contains("shelbi-pairing"),
        "the one-time key is gone"
    );

    // It connects with that key, through the relay and the remote API.
    let m = wait_for(&core, &id, 30, "connected", |m| {
        m.state == ConnectionState::Connected
    });
    assert_eq!((m.device.as_str(), m.port), ("test-phone", lab.port));
    let summary = m.summary.expect("a summary");
    assert!(summary.at > 0);
    assert!(m.last_answered.is_some() && m.shelbi_version.is_some());

    // What the phone keeps: the public key and the machine, no private key.
    let kept = std::fs::read_to_string(data.path().join("machines.json")).unwrap();
    assert!(
        kept.contains("ecdsa-sha2-nistp256 AAAA") && !kept.contains("PRIVATE"),
        "{kept}"
    );

    // The machine's host key changes: the connection stops, and nothing is
    // signed for it.
    core.disconnect_all();
    lab.start_sshd("hostkey2");
    let signed = keys.signed();
    core.connect_all();
    let m = wait_for(&core, &id, 30, "a wrong host key", |m| {
        matches!(m.state, ConnectionState::WrongHostKey { .. })
    });
    let ConnectionState::WrongHostKey {
        presented,
        expected,
        address,
    } = m.state
    else {
        unreachable!()
    };
    assert_eq!(
        (presented, expected, address),
        (
            lab.fingerprint("hostkey2"),
            lab.fingerprint("hostkey"),
            "127.0.0.1".to_string()
        )
    );
    assert_eq!(
        keys.signed(),
        signed,
        "nothing was signed for the wrong host"
    );

    // Back to its own key, it connects again.
    lab.start_sshd("hostkey");
    core.connect(id.clone());
    wait_for(&core, &id, 30, "connected again", |m| {
        m.state == ConnectionState::Connected
    });

    // Removed on the machine: the open connection ends, and the next sign-in
    // is refused, which reads as removed.
    let removed = lab
        .shelbi(&["remote", "phones", "remove", "Test Phone"])
        .output()
        .unwrap();
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let m = wait_for(&core, &id, 30, "removed", |m| {
        matches!(m.state, ConnectionState::Removed { .. })
    });
    assert!(
        m.summary.is_none(),
        "nothing from a machine that removed the phone is kept"
    );
    let kept = std::fs::read_to_string(data.path().join("machines.json")).unwrap();
    assert!(!kept.contains("\"summary\": {"), "{kept}");

    // Removing it from the phone deletes its key too.
    assert_eq!(keys.held(), 1);
    core.remove(id).unwrap();
    assert_eq!(keys.held(), 0);
    assert!(core.machines().is_empty());
}

#[test]
fn a_used_code_is_refused_and_its_key_is_not_kept() {
    let Some(bin) = enabled() else { return };
    let mut lab = Lab::new(bin);
    let data = tempfile::tempdir().unwrap();
    let keys = Arc::new(SoftKeys::default());
    let core = core(data.path(), keys.clone());
    let offer = core.read_code(lab.code()).unwrap();
    let id = core.add(offer.clone()).unwrap();
    core.remove(id).unwrap();
    let again = core.add(offer).unwrap_err();
    assert!(
        again.to_string().contains("turned this code away"),
        "{again}"
    );
    assert_eq!(
        keys.held(),
        0,
        "the key made for the failed pairing is deleted"
    );
}
