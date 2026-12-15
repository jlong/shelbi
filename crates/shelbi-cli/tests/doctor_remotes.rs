//! `shelbi doctor`'s Remotes section and `shelbi machine check`, from the real
//! binary in a home of its own. A stub `ssh` is three machines: one that is
//! well, one that refuses SSH, and one without Shelbi. A stub `tailscale` says
//! they're online and counts its pings. No daemon runs, and nothing here reaches
//! the real `ssh` or `tailscale`.

#![cfg(unix)]

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use shelbi_state::test_support::write_executable;

/// `ssh` as far as these commands use it: `… <host> -- <command>`.
const STUB_SSH: &str = r#"#!/bin/sh
case " $* " in *" -O "*) exit 255;; *" -G "*) exec /usr/bin/ssh "$@";; esac
while [ $# -gt 0 ] && [ "$1" != "--" ]; do host="$1"; shift; done
[ $# -gt 0 ] && shift
case "$host" in
  devbox) echo "ssh: connect to host devbox port 22: ${STUB_REFUSAL:-Connection refused}" >&2; exit 255;;
  silent)
    case "$*" in *shelbi*) exit 255;; esac;;
  studio)
    case "$*" in *shelbi*) echo "shelbi: command not found" >&2; exit 127;; esac;;
esac
eval "$*"
"#;

struct Sandbox {
    root: tempfile::TempDir,
}

impl Sandbox {
    fn new(machines: &[&str]) -> Sandbox {
        // Short, for the relay's sockets.
        let root = tempfile::Builder::new().prefix("dr-").tempdir_in("/tmp").unwrap();
        let sandbox = Sandbox { root };
        let repo = sandbox.path("repo");
        for dir in [&repo, &sandbox.path("bin"), &sandbox.path("home")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        write_executable(sandbox.path("bin/ssh"), STUB_SSH);
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_shelbi"), sandbox.path("bin/shelbi")).unwrap();
        let projects = shelbi_state::projects_dir_in(&sandbox.home());
        std::fs::create_dir_all(&projects).unwrap();
        let repo = repo.display();
        let remotes: String =
            machines.iter().map(|m| format!("  - {{ name: {m}, kind: ssh, host: {m}, work_dir: /srv/demo }}\n")).collect();
        let yaml = format!(
            "name: demo\nrepo: {repo}\ndefault_branch: main\norchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - {{ name: hub, kind: local, work_dir: {repo} }}\n{remotes}\
             workspaces:\n  - {{ name: alpha, machine: hub }}\n",
        );
        std::fs::write(projects.join("demo.yaml"), yaml).unwrap();
        sandbox
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.root.path().join(rest)
    }

    fn home(&self) -> PathBuf {
        self.path("sh")
    }

    /// A tailnet with all of these machines, `ohmacky` offline, whose pings take
    /// `ping_secs` and get a direct answer.
    fn with_tailscale(self, ping_secs: u32) -> Sandbox {
        let peer = |id: &str, name: &str, last: u8, os: &str, online: bool| {
            let seen = chrono::Utc::now() - chrono::TimeDelta::minutes(125);
            json!({
                "ID": id, "PublicKey": format!("nodekey:{id}"), "HostName": name,
                "DNSName": format!("{name}.tail0000.ts.net."), "OS": os, "Online": online, "LastSeen": seen,
                "TailscaleIPs": [format!("100.64.0.{last}")],
            })
        };
        let status = json!({
            "BackendState": "Running",
            "Self": peer("nMe", "mac1", 1, "macOS", true),
            "CurrentTailnet": { "Name": "t", "MagicDNSSuffix": "tail0000.ts.net", "MagicDNSEnabled": true },
            "Peer": {
                "a": peer("nMac2", "mac2", 2, "macOS", true),
                "b": peer("nDevbox", "devbox", 3, "linux", true),
                "c": peer("nStudio", "studio", 4, "macOS", true),
                "d": peer("nOhmacky", "ohmacky", 5, "linux", false),
            },
        });
        let dir = self.home();
        std::fs::write(dir.join("status.json"), status.to_string()).unwrap();
        // What `ssh -G` and the resolver would say.
        let names = "mac2 100.64.0.2\ndevbox 100.64.0.3\nstudio 100.64.0.4\nohmacky 100.64.0.5\n";
        std::fs::write(dir.join("names"), names).unwrap();
        let at = dir.display();
        write_executable(
            dir.join("tailscale"),
            format!(
                "#!/bin/sh\nif [ \"$1\" = ping ]; then echo \"$*\" >> '{at}/pings'; sleep {ping_secs}\n\
                 echo 'pong from it (100.64.0.9) via 192.0.2.3:41641 in 6ms'; else cat '{at}/status.json'; fi\n"
            ),
        );
        std::fs::write(dir.join("config.yaml"), format!("tools:\n  tailscale: {at}/tailscale\n")).unwrap();
        self
    }

    fn pings(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.home().join("pings")).unwrap_or_default();
        log.lines().map(|l| l.rsplit(' ').next().unwrap().to_string()).collect()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_shelbi"));
        cmd.args(["--project", "demo"])
            .args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.path("bin").display()))
            .env("HOME", self.path("home"))
            .env("USER", "tester")
            .env("SHELL", "/bin/sh")
            .env("SHELBI_HOME", self.home())
            .env("SHELBI_HUB_SOCK", self.home().join("hub.sock"))
            .env("SHELBI_CONTROL_SOCK", self.home().join("control.sock"))
            .env("SHELBI_ASKPASS", "never")
            .stdin(Stdio::null());
        cmd
    }

    /// The Remotes section of `doctor`, without its heading.
    fn remotes(&self) -> Option<String> {
        let out = self.command(&["doctor"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let out = String::from_utf8(out.stdout).unwrap();
        let (_, section) = out.split_once("Remotes\n")?;
        Some(section.split("\n\n").next().unwrap().to_string())
    }
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[test]
fn doctor_checks_each_part_of_each_machine() {
    let sandbox = Sandbox::new(&["mac2", "devbox", "studio", "ohmacky"]).with_tailscale(0);
    assert_eq!(
        sandbox.remotes().unwrap(),
        format!(
            "  ✓ mac2     online · direct, 6 ms · ssh ok · relay ok · shelbi {VERSION}
  ✗ devbox   online · direct, 6 ms · ssh: Connection refused
      → Nothing accepted SSH on devbox: sudo systemctl status ssh
  ✗ studio   online · ssh ok · relay: shelbi: command not found
      → SSH works. Shelbi's connection didn't start: shelbi machine setup studio
  ✗ ohmacky  offline · last seen 2h ago"
        )
    );
    let mut pinged = sandbox.pings();
    pinged.sort();
    assert_eq!(pinged, ["100.64.0.2", "100.64.0.3"], "not where SSH works and Shelbi's part failed, nor offline");
    sandbox.remotes();
    assert_eq!(sandbox.pings().len(), 2, "once in five minutes");
}

#[test]
fn doctor_without_tailscale() {
    let sandbox = Sandbox::new(&["mac2", "devbox", "studio"]);
    let without = format!(
        "  ✓ mac2    ssh ok · relay ok · shelbi {VERSION}
  ✗ devbox  ssh: Connection refused
      → Nothing accepted SSH on devbox: check that its SSH server is running
  ✗ studio  ssh ok · relay: shelbi: command not found
      → SSH works. Shelbi's connection didn't start: shelbi machine setup studio"
    );
    assert_eq!(sandbox.remotes().unwrap(), without);
    assert!(!sandbox.home().join("tailnet.json").exists());
    // Turned off is the same.
    let sandbox = sandbox.with_tailscale(0);
    let config = std::fs::read_to_string(sandbox.home().join("config.yaml")).unwrap();
    std::fs::write(sandbox.home().join("config.yaml"), config + "tailscale:\n  enabled: false\n").unwrap();
    assert_eq!((sandbox.remotes().unwrap(), sandbox.pings().len()), (without, 0));
    // And with no machines there's no section.
    assert_eq!(Sandbox::new(&[]).remotes(), None);
}

/// The error is printed while the ping still runs, and the line follows it.
#[test]
fn machine_check_shows_the_error_before_it_asks_tailscale() {
    let sandbox = Sandbox::new(&["devbox"]).with_tailscale(3);
    // What the daemon would have written.
    sandbox.command(&["tailscale"]).output().unwrap();
    let mut check = sandbox.command(&["machine", "check", "devbox"]).stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = check.stderr.take().unwrap();
    let started = Instant::now();
    let mut said = String::new();
    let mut chunk = [0; 4096];
    while !said.contains('\n') {
        let n = stderr.read(&mut chunk).unwrap();
        assert!(n > 0, "{said}");
        said.push_str(&String::from_utf8_lossy(&chunk[..n]));
    }
    let shown = started.elapsed();
    assert!(said.starts_with("Error: devbox: SSH couldn’t reach devbox: "), "{said}");
    assert!(!said.contains("Tailscale"), "{said}");
    stderr.read_to_string(&mut said).unwrap();
    assert!(started.elapsed() >= shown + Duration::from_secs(2), "it was shown well before the ping ended");
    assert!(
        said.ends_with(
            "\n\nTailscale reaches devbox directly (6 ms), but nothing accepted SSH there. \
             Check that its SSH server is running.\n"
        ),
        "{said}"
    );
    assert_eq!(check.wait().unwrap().code(), Some(1));
    assert_eq!(sandbox.pings(), ["100.64.0.3"]);
}

/// Row 34: SSH works and Shelbi's connection failed without saying why.
#[test]
fn machine_check_settles_whose_failure_it_is() {
    let sandbox = Sandbox::new(&["silent"]);
    // The check's script names shelbi, so the stub ends it without a word. The
    // plain `true` after it gets in.
    let out = sandbox.command(&["machine", "check", "silent"]).output().unwrap();
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(said.starts_with("Error: silent: "), "{said}");
    assert!(said.ends_with("\n\nSSH to silent works, but Shelbi's connection to it didn't start.\n"), "{said}");
    assert_eq!(out.status.code(), Some(1));
}
