//! Pairing a phone against a real `sshd`, with a real `ssh` playing the phone:
//! what only sshd can prove about the lines Shelbi writes.
//!
//! - The code's one-time key signs in once, runs only the pairing command,
//!   and is refused afterward.
//! - The phone's key runs `shelbi relay --device` whatever it asks for: no
//!   other command, no terminal, no forwarded port.
//! - Removing the phone ends its open connection at once and its key stops
//!   working, and `authorized_keys` is left as it was, mode included.
//! - Closing the terminal `shelbi remote pair` runs in takes the code's key
//!   out at once.
//!
//! Off unless `SHELBI_TEST_REAL_SSHD=1`, since it needs an unprivileged `sshd`
//! (macOS and most Linux have one, CI's sandboxes may not). Everything is in
//! its own directory: the sshd reads its own `authorized_keys` there, `HOME`
//! and `SHELBI_ROOT` point there, and the user's `~/.ssh` and `~/.shelbi` are
//! never read or written.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use shelbi_app::phones::{authorized_keys, keys};
use shelbi_remote_api::pairing::{PairAnswer, PairingCode};

const SSHD: &str = "/usr/sbin/sshd";
const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

fn enabled() -> bool {
    std::env::var("SHELBI_TEST_REAL_SSHD").as_deref() == Ok("1") && Path::new(SSHD).exists()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A throwaway machine behind its own `sshd`.
struct Lab {
    root: PathBuf,
    port: u16,
    sshd: Child,
    children: Vec<Child>,
}

/// What `authorized_keys` holds before Shelbi touches it.
fn original_keys(root: &Path) -> String {
    let laptop = std::fs::read_to_string(root.join("laptop.pub")).unwrap();
    format!("# my own keys\n{}from=\"10.0.0.0/8\" {}", laptop, laptop)
}

impl Lab {
    fn new() -> Lab {
        static LABS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = LABS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/rpd-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home/.ssh")).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let port = free_port();
        let at = |name: &str| root.join(name).display().to_string();
        for (key, kind) in [("hostkey", "ed25519"), ("laptop", "ed25519"), ("phone", "ecdsa")] {
            let made = Command::new("ssh-keygen").args(["-q", "-t", kind, "-N", "", "-f", &at(key)]).status().unwrap();
            assert!(made.success());
        }
        let keys = root.join("home/.ssh/authorized_keys");
        std::fs::write(&keys, original_keys(&root)).unwrap();
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::write(
            at("sshd_config"),
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {host_key}\nPidFile {pid}\n\
                 AuthorizedKeysFile {keys}\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
                 StrictModes no\nAllowTcpForwarding yes\nAllowAgentForwarding yes\nPermitTTY yes\n\
                 SetEnv HOME={home}\n",
                host_key = at("hostkey"),
                pid = at("sshd.pid"),
                keys = keys.display(),
                home = at("home"),
            ),
        )
        .unwrap();
        std::fs::write(at("known_hosts"), format!("[127.0.0.1]:{port} {}", std::fs::read_to_string(at("hostkey.pub")).unwrap()))
            .unwrap();
        let sshd = Command::new(SSHD)
            .args(["-D", "-f", &at("sshd_config"), "-E", &at("sshd.log")])
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let lab = Lab { root, port, sshd, children: Vec::new() };
        settle("sshd to start", || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok());
        lab
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn keys_text(&self) -> String {
        std::fs::read_to_string(self.path("home/.ssh/authorized_keys")).unwrap()
    }

    /// `shelbi` with this lab's home, and none of the live hub's.
    fn shelbi(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("HOME", self.path("home"))
            .env("SHELBI_ROOT", self.path("sh"))
            .env_remove("SHELBI_HOME")
            .env_remove("SHELBI_HUB_SOCK")
            .env_remove("SHELBI_HUB_ADDR")
            .env_remove("SHELBI_CONTROL_SOCK");
        cmd
    }

    /// `ssh` as the phone, signing in with `key`, reading nothing of the
    /// user's own config, agent or known hosts.
    fn ssh(&self, key: &Path, options: &[&str], command: &[&str]) -> Command {
        let mut cmd = Command::new("ssh");
        cmd.args(["-F", "/dev/null", "-i"])
            .arg(key)
            .args(["-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none", "-o", "BatchMode=yes"])
            .args(["-o", "StrictHostKeyChecking=yes", "-o", "ConnectTimeout=10"])
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", self.path("known_hosts").display()))
            .args(["-p", &self.port.to_string()])
            .args(options)
            .arg(format!("{}@127.0.0.1", user()))
            .args(command);
        cmd
    }

    /// Start `shelbi remote pair` against this lab's sshd, printing the code
    /// as text, and hand back its output.
    fn start_pair(&mut self) -> BufReader<std::process::ChildStdout> {
        let port = self.port.to_string();
        let mut pair = self
            .shelbi(&["remote", "pair", "--no-tailscale", "--url", "--address", "127.0.0.1", "--port", &port])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(pair.stdout.take().unwrap());
        self.children.push(pair);
        stdout
    }

    /// [`Lab::start_pair`], its output lines on a channel.
    fn pair(&mut self) -> mpsc::Receiver<String> {
        let stdout = self.start_pair();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        lines
    }

    fn run(&self, mut cmd: Command, stdin: &str) -> Output {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = self.sshd.kill();
        let _ = self.sshd.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn user() -> String {
    let out = Command::new("id").arg("-un").output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn settle(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_phone_pairs_once_runs_only_the_relay_and_is_removed_at_once() {
    if !enabled() {
        eprintln!("set SHELBI_TEST_REAL_SSHD=1 to run against a real sshd");
        return;
    }
    let mut lab = Lab::new();
    let original = lab.keys_text();

    // The machine shows a code.
    let lines = lab.pair();
    let url = lines
        .iter()
        .find(|l| l.starts_with("shelbi-remote://"))
        .expect("pair prints the code");
    let code = PairingCode::parse(&url).unwrap();
    assert_eq!((code.addresses.clone(), code.port, code.user.clone()), (vec!["127.0.0.1".to_string()], lab.port, user()));
    let host = keys::PublicKey::parse(&std::fs::read_to_string(lab.path("hostkey.pub")).unwrap()).unwrap();
    assert_eq!(code.host_keys[0].openssh_fingerprint(), host.fingerprint(), "the code names this sshd's host key");

    // The phone rebuilds the one-time key from the code.
    let pairing_line = lab.keys_text().lines().last().unwrap().to_string();
    assert!(pairing_line.ends_with(" shelbi-pairing"), "{pairing_line}");
    let one_time_public = authorized_keys::key_of(&pairing_line).unwrap();
    let one_time = lab.path("one-time");
    std::fs::write(&one_time, keys::openssh_private_key(code.one_time_key.as_ref().unwrap(), &one_time_public).unwrap())
        .unwrap();
    std::fs::set_permissions(&one_time, std::fs::Permissions::from_mode(0o600)).unwrap();

    // It runs the pairing command and nothing else, whatever it asks for.
    let phone_public = std::fs::read_to_string(lab.path("phone.pub")).unwrap();
    let request = serde_json::json!({ "name": "Test Phone", "key": phone_public.trim() }).to_string() + "\n";
    let out = lab.run(lab.ssh(&one_time, &[], &["echo", "not-pairing"]), &request);
    let answer: PairAnswer = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {} / {}", text(&out.stdout), text(&out.stderr)));
    assert!(answer.ok, "{answer:?} {}", text(&out.stderr));
    assert_eq!((answer.device.as_str(), answer.user.as_str()), ("test-phone", user().as_str()));
    assert!(!text(&out.stdout).contains("not-pairing"));
    assert!(lines.iter().any(|l| l.starts_with("Paired Test Phone.")), "the machine says so");

    // The code is refused afterward: its key is gone.
    let again = lab.run(lab.ssh(&one_time, &[], &[]), &request);
    assert!(!again.status.success());
    assert!(text(&again.stderr).contains("Permission denied"), "{}", text(&again.stderr));

    // Everything else is as it was; the phone's line is the only new one.
    let now = lab.keys_text();
    let added = now.strip_prefix(&original).expect("the rest is untouched");
    assert!(added.starts_with("restrict,command=\"") && added.trim_end().ends_with("shelbi-phone:test-phone"), "{added}");
    assert!(added.contains(" relay --device test-phone\""), "{added}");

    // The phone's key runs the relay whatever it asks for.
    let phone = lab.path("phone");
    let used = lab.path("sh/phones/used/test-phone");
    let out = lab.run(lab.ssh(&phone, &[], &["echo", "pwned"]), "");
    assert!(!text(&out.stdout).contains("pwned"), "{}", text(&out.stdout));
    assert!(used.exists(), "the relay for test-phone ran");
    // No terminal.
    let out = lab.run(lab.ssh(&phone, &["-tt"], &[]), "");
    assert!(text(&out.stderr).contains("PTY allocation request failed"), "{}", text(&out.stderr));
    // No forwarded port.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let target = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
    let out = lab.run(lab.ssh(&phone, &["-W", &target], &[]), "");
    assert!(!out.status.success(), "a forward opened: {}", text(&out.stderr));
    assert!(listener.accept().is_err(), "nothing reached the port");

    // Removing it ends its open connection at once.
    std::fs::remove_file(&used).unwrap();
    let mut open = lab.ssh(&phone, &[], &[]);
    let open = open.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    lab.children.push(open);
    settle("the phone's relay to start", || used.exists());
    let removed = lab.shelbi(&["remote", "phones", "remove", "Test Phone"]).output().unwrap();
    assert!(removed.status.success(), "{}", text(&removed.stderr));
    assert!(text(&removed.stdout).contains("shelbi-phone:test-phone"), "it shows the line: {}", text(&removed.stdout));
    let open = lab.children.last_mut().unwrap();
    let removed_at = Instant::now();
    settle("the open connection to end", || open.try_wait().unwrap().is_some());
    assert!(removed_at.elapsed() < Duration::from_secs(3), "it took {:?}", removed_at.elapsed());

    // Its key no longer works, and the file is as it was, mode included.
    let out = lab.run(lab.ssh(&phone, &[], &[]), "");
    assert!(text(&out.stderr).contains("Permission denied"), "{}", text(&out.stderr));
    assert_eq!(lab.keys_text(), original);
    let mode = std::fs::metadata(lab.path("home/.ssh/authorized_keys")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640);
    let listed = lab.shelbi(&["remote", "phones"]).output().unwrap();
    assert!(text(&listed.stdout).starts_with("No phones are paired."), "{}", text(&listed.stdout));
}

#[test]
fn closing_the_terminal_takes_the_code_s_key_out() {
    if !enabled() {
        eprintln!("set SHELBI_TEST_REAL_SSHD=1 to run against a real sshd");
        return;
    }
    let mut lab = Lab::new();
    let original = lab.keys_text();
    let mut out = lab.start_pair();
    let mut line = String::new();
    while !line.starts_with("Waiting for the phone") {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0, "pair ended before waiting");
    }
    assert!(lab.keys_text().trim_end().ends_with(" shelbi-pairing"));

    // The terminal goes: its output is closed, so writes fail, and it gets
    // SIGHUP.
    drop(out);
    let pair = lab.children.last_mut().unwrap();
    let hup = Command::new("kill").args(["-HUP", &pair.id().to_string()]).status().unwrap();
    assert!(hup.success());
    settle("pair to end", || pair.try_wait().unwrap().is_some());
    assert_eq!(lab.keys_text(), original, "the code's key is out");
}

#[test]
fn a_relay_for_a_phone_that_isnt_paired_refuses_to_start() {
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(BIN)
        .args(["relay", "--device", "ghost"])
        .env("SHELBI_ROOT", home.path())
        .env_remove("SHELBI_HOME")
        .env_remove("SHELBI_HUB_SOCK")
        .env_remove("SHELBI_HUB_ADDR")
        .env_remove("SHELBI_CONTROL_SOCK")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("isn't paired with"), "{}", text(&out.stderr));
}
