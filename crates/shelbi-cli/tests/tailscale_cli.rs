//! `shelbi tailscale`, and "off means off": with `tailscale.enabled` off, no
//! command and no daemon ever runs `tailscale` (`Plans/tailnet-machines.md`,
//! section 13). Later Tailscale work is covered here without adding to it.
//!
//! Every process runs under its own short `/tmp` root with a scrubbed
//! environment, its own `HOME`, and stubs for what reaches outside it (`ssh`,
//! `gh`, the service managers), so neither the developer's live Shelbi nor
//! their Tailscale is ever in reach. The only pids signalled are ones these
//! tests spawned, or their own sandbox's pid file names.
//!
//! Unix only: the sandbox is a `/tmp` root of `#!/bin/sh` stubs.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use shelbi_state::test_support::{write_executable, CountingTailscale};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// Programs the sandbox's commands find in place of the real ones: each fails.
const STUBS: [&str; 10] =
    ["ssh", "gh", "open", "xdg-open", "security", "launchctl", "systemctl", "loginctl", "claude", "codex"];

/// A root with one open project `p`: a workspace here and one over SSH.
struct Root {
    path: PathBuf,
}

impl Root {
    fn new(tag: &str) -> Root {
        let path = PathBuf::from(format!("/tmp/shb-ts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let root = Root { path };
        let (dir, repo) = (&root.path, root.path.join("repo"));
        for made in [dir.join("projects/p/tasks"), dir.join("bin"), repo.clone()] {
            std::fs::create_dir_all(made).unwrap();
        }
        for stub in STUBS {
            write_executable(dir.join("bin").join(stub), "#!/bin/sh\nexit 255\n");
        }
        // What a login shell started in here finds first.
        for profile in [".profile", ".zprofile", ".bash_profile"] {
            std::fs::write(dir.join(profile), format!("export PATH='{}'\n", root.search_path())).unwrap();
        }
        let repo = repo.display();
        std::fs::write(
            dir.join("projects/p.yaml"),
            format!(
                "name: p\nrepo: {repo}\ndefault_branch: main\norchestrator:\n  runner: fake\n\
                 agent_runners:\n  fake:\n    command: \"true\"\n    flags: []\n\
                 machines:\n  - {{ name: local, kind: local, work_dir: {repo} }}\n  \
                 - {{ name: devbox, kind: ssh, host: devbox, work_dir: /tmp/far }}\n\
                 workspaces:\n  - {{ name: dev, machine: local }}\n  - {{ name: far, machine: devbox }}\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join("projects/p/state.json"), br#"{"open":true}"#).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["-c", "user.name=T", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            let done = Command::new("git").current_dir(root.path.join("repo")).args(args).status().unwrap();
            assert!(done.success());
        }
        root
    }

    fn search_path(&self) -> String {
        format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.path.join("bin").display())
    }

    fn cmd(&self, args: &[String]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env_clear()
            .env("HOME", &self.path)
            .env("PATH", self.search_path())
            .env("SHELL", "/bin/sh")
            .env("USER", std::env::var_os("USER").unwrap_or_default())
            .env("SHELBI_ROOT", &self.path)
            .env("SHELBI_PROJECT", "p")
            .env("SHELBI_NO_RETIRE_UNITS", "1")
            .env("SHELBI_YES", "0")
            .current_dir(self.path.join("repo"))
            .args(args)
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        self.cmd(&args).output().expect("run shelbi")
    }

    fn says(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// Run `args` to its end, or stop it: some commands never end by
    /// themselves.
    fn run_briefly(&self, args: &[String]) {
        let mut child = self.cmd(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("run shelbi");
        let deadline = Instant::now() + Duration::from_secs(4);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                stop(&mut child);
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.path.join("config.yaml")).unwrap()
    }
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

impl Drop for Root {
    fn drop(&mut self) {
        // A daemon and the sessions a command started here, and only those:
        // each is asked for under this root. Signal 9, since a login shell
        // ignores the usual one.
        let _ = self.run(&["daemon", "stop"]);
        for session in std::fs::read_dir(self.path.join("sessions")).into_iter().flatten().flatten() {
            let _ = self.run(&["session", "kill", "--signal", "9", &session.file_name().to_string_lossy()]);
            // Its folder stays until it's gone: it's where it says so.
            let deadline = Instant::now() + Duration::from_secs(20);
            while !session.path().join("exit.json").exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Every command `--help` lists, with a value for each argument it needs.
fn every_command(root: &Root) -> Vec<Vec<String>> {
    fn walk(root: &Root, path: &[String], out: &mut Vec<Vec<String>>) {
        let mut asked = path.to_vec();
        asked.push("--help".into());
        let help = String::from_utf8(root.cmd(&asked).output().unwrap().stdout).unwrap();
        let listed = help.lines().skip_while(|l| !l.starts_with("Commands:")).skip(1);
        let subs: Vec<&str> = listed
            .take_while(|l| l.is_empty() || l.starts_with(' '))
            .filter(|l| l.starts_with("  ") && !l.starts_with("   "))
            .filter_map(|l| l.split_whitespace().next())
            .filter(|name| *name != "help")
            .collect();
        if subs.is_empty() {
            let usage = help.lines().find(|l| l.starts_with("Usage:")).unwrap_or_else(|| panic!("{path:?}: {help}"));
            let mut args = path.to_vec();
            args.extend(usage.split_whitespace().skip(2 + path.len()).filter_map(value));
            out.push(args);
        }
        for sub in subs {
            let mut path = path.to_vec();
            path.push(sub.into());
            walk(root, &path, out);
        }
    }
    let mut out = Vec::new();
    walk(root, &[], &mut out);
    out
}

/// What to say for one word of a usage line.
fn value(word: &str) -> Option<String> {
    let name = word.trim_matches(['<', '>', '.', '|']);
    if word.starts_with('[') {
        return None;
    }
    Some(match name {
        // One of several, of which the first will do.
        "--pid" => return Some("--pid=999999".into()),
        _ if name.starts_with("PID") => return None,
        "DURATION" => "1m".into(),
        "TIME" => "23:59".into(),
        "ID" | "TASK_ID" | "TASK" => "t-1".into(),
        "STATUS" | "FROM" => "todo".into(),
        "NAME" | "WORKSPACE" => "dev".into(),
        "HOST" => "devbox".into(),
        "CMD" | "COMMAND" => "true".into(),
        "THREAD" | "PR_NUMBER" => "1".into(),
        _ => name.to_string(),
    })
}

#[test]
fn it_says_what_was_found_and_changes_each_setting() {
    let root = Root::new("says");
    let tailscale = CountingTailscale::install(&root.path, true);
    // Keys a newer Shelbi, or the user, put there stay through every write.
    let kept = "# mine\nmystery: { a: 1 }\n";
    std::fs::write(root.path.join("config.yaml"), format!("{kept}tools:\n  tailscale: {}\n", tailscale.cli().display()))
        .unwrap();

    let on = root.says(&["tailscale"]);
    assert!(on.starts_with("Tailscale is running\n"), "{on}");
    let settings = "Use Tailscale for machine status: on\nConnect with Tailscale SSH: off\nShelbi tag: tag:shelbi\n";
    assert!(on.contains(settings), "{on}");
    assert!(on.contains("  mac2     online\n") && on.contains("  ohmacky  offline · last seen"), "{on}");
    assert!(!on.contains("iphone"), "only machines Shelbi can run on: {on}");
    assert_eq!(tailscale.runs().len(), 1);

    assert!(root.says(&["tailscale", "tag", "my-devices"]).contains("Shelbi tag: tag:my-devices\n"));
    assert!(root.config().contains("tag: tag:my-devices"), "{}", root.config());
    let bad = root.run(&["tailscale", "tag", "my devices"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("letters, numbers and dashes"));
    assert!(root.config().contains("tag: tag:my-devices"), "a bad tag changes nothing");

    assert!(root.says(&["tailscale", "ssh", "on"]).contains("Connect with Tailscale SSH: on\n"));
    assert!(root.config().contains("ssh: true"), "{}", root.config());
    root.says(&["tailscale", "ssh", "off"]);
    // For one machine, it has to be one that Shelbi connects to.
    let none = root.run(&["tailscale", "ssh", "iphone-14-pro", "on", "--yes"]);
    assert!(!none.status.success());
    assert!(String::from_utf8_lossy(&none.stderr).contains("isn't a machine on your tailnet that Shelbi connects to"));

    let before = tailscale.runs().len();
    let off = root.says(&["tailscale", "off"]);
    assert!(off.starts_with("Tailscale is off in Shelbi · machine status uses SSH\n"), "{off}");
    assert!(off.contains("machine status: off\n") && !off.contains("devbox"), "{off}");
    assert!(!root.path.join("tailnet.json").exists(), "what it knew is gone");
    assert_eq!(tailscale.runs().len(), before, "and turning it off asks nothing");

    root.says(&["tailscale", "on"]);
    root.says(&["tailscale", "tag", "tag:shelbi"]);
    let config = root.config();
    assert!(config.starts_with(kept) && !config.contains("enabled") && !config.contains("tag:"), "{config}");
}

#[test]
fn a_machine_added_a_moment_ago_is_looked_up() {
    let root = Root::new("added");
    let tailscale = CountingTailscale::install(&root.path, true);
    // `gpu` is `mac2` on the tailnet, and `devbox` isn't on it.
    let ssh = "#!/bin/sh\ncase \"$*\" in *gpu) echo 'hostname 100.64.0.3' ;; *) echo 'hostname 192.0.2.1' ;; esac\n";
    write_executable(root.path.join("bin/ssh"), ssh);
    let row = |host: &str| {
        let says = root.says(&["tailscale"]);
        let row = says.lines().find(|l| l.trim_start().starts_with(host)).unwrap_or_else(|| panic!("{says}"));
        row.split_whitespace().skip(1).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(row("devbox"), "not on your tailnet");
    assert_eq!(row("devbox"), "not on your tailnet");
    assert_eq!(tailscale.runs().len(), 1, "what it just found is used again");

    let project = root.path.join("projects/p.yaml");
    let yaml = std::fs::read_to_string(&project).unwrap();
    let added = "workspaces:\n".to_string();
    let machine = "  - { name: gpu, kind: ssh, host: gpu, work_dir: /tmp/far }\n";
    std::fs::write(&project, yaml.replace(&added, &format!("{machine}{added}"))).unwrap();
    assert_eq!(row("gpu"), "online");
    assert_eq!(tailscale.runs().len(), 2);
}

#[test]
fn without_tailscale_it_says_so() {
    let root = Root::new("none");
    let says = root.says(&["tailscale"]);
    assert!(says.starts_with("Tailscale not found · machine status uses SSH\n"), "{says}");
    assert!(says.contains("machine status: on\n"), "{says}");
}

#[test]
fn help_is_the_same_with_and_without_tailscale_and_never_looks_for_it() {
    let root = Root::new("help");
    let without: Vec<String> = ["--help", "-h", "help"].iter().map(|h| root.says(&[h])).collect();
    let tailscale = CountingTailscale::install(&root.path, true);
    for (help, before) in ["--help", "-h", "help"].iter().zip(&without) {
        assert_eq!(&root.says(&[help]), before, "{help}");
    }
    assert!(without.iter().all(|h| !h.to_lowercase().contains("tailscale")), "{without:?}");
    assert_eq!(tailscale.runs(), [""; 0]);
    // Named in the docs, so it explains itself.
    assert!(root.says(&["tailscale", "--help"]).contains("Settings ▸ General"));
}

#[test]
fn with_the_setting_off_no_command_runs_tailscale() {
    let root = Root::new("all");
    let mut commands = every_command(&root);
    assert!(commands.len() > 100, "{}", commands.len());
    let more: [&[&str]; 12] = [
        &["__tailnet-lease", "look"],
        &[],
        &["tailscale"],
        &["tailscale", "tag", "mine"],
        &["tailscale", "ssh", "on"],
        &["tailscale", "ssh", "devbox", "on", "--yes"],
        &["tailscale", "ssh", "devbox", "auto"],
        &["tailscale", "off"],
        &["docs", "tree"],
        &["machine", "check", "devbox"],
        &["machine", "setup", "devbox"],
        &["machine", "status", "devbox"],
    ];
    commands.extend(more.iter().map(|c| c.iter().map(|a| a.to_string()).collect()));

    let tailscale = CountingTailscale::install(&root.path, false);
    for command in &commands {
        root.run_briefly(command);
        assert_eq!(tailscale.runs(), [""; 0], "shelbi {}", command.join(" "));
        assert!(!root.path.join("tailnet.json").exists(), "shelbi {}", command.join(" "));
        if !root.config().contains("enabled: false") {
            panic!("shelbi {} turned it on", command.join(" "));
        }
    }
    // The script does count: on, the same binary runs it.
    tailscale.set(true);
    root.says(&["tailscale"]);
    assert_eq!(tailscale.runs().len(), 1);
}

#[test]
fn with_the_setting_off_a_daemon_left_running_never_runs_tailscale() {
    let root = Root::new("daemon");
    let tailscale = CountingTailscale::install(&root.path, false);
    let args = ["daemon", "run"].map(String::from);
    let mut daemon = root.cmd(&args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    // Past the longest it would wait to look at the setting again, and a few
    // polls of the project's machines.
    std::thread::sleep(Duration::from_secs(12));
    let off = tailscale.runs();

    // The same daemon runs it once it's on, and stops when it's off again.
    let file = root.path.join("tailnet.json");
    let wait_for = |published: bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while file.exists() != published && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        file.exists() == published
    };
    tailscale.set(true);
    let published = wait_for(true);
    let on = tailscale.runs().len();
    tailscale.set(false);
    let deleted = wait_for(false);
    std::thread::sleep(Duration::from_secs(3));
    let after = tailscale.runs().len();

    let running = daemon.try_wait().unwrap().is_none();
    stop(&mut daemon);
    assert!(running, "the daemon stayed up");
    assert_eq!(off, [""; 0]);
    assert!(published && on == 1, "on: {on} runs");
    assert!(deleted && after == on && !file.exists(), "off again: {after} runs");
}

/// The network, for the test below: `ssh` that says who ran it, and reaches
/// `devbox` (this computer, under a root of its own) while `up` exists.
const DEVBOX: &str = r#"#!/bin/sh
printf '%s\n' "$SHELBI_TEST_CALLER $(printf '%s' "$*" | tr '\n' ' ')" >> "$HOME/ssh.log"
case " $* " in *" -G "*) echo "hostname 100.64.0.3"; exit 0 ;; esac
[ -e "$HOME/up" ] || { echo "ssh: connect to host devbox port 22: Operation timed out" >&2; exit 255; }
case "$*" in
  *"-O check"*) exit 0 ;;
  *" -- true") exit 0 ;;
  *relay*) exec env -i HOME="$HOME/far" SHELBI_ROOT="$HOME/far" PATH="$PATH" USER="$USER" SHELL=/bin/sh "$HOME/bin/shelbi" relay ;;
esac
exit 255
"#;

/// Failure catalog row 31, across processes: a daemon and the commands run
/// beside it go by one file, so they say the same of a machine. Only the daemon
/// tries an offline one for real.
#[test]
fn every_process_agrees_on_a_machine() {
    let root = Root::new("agree");
    let home = &root.path;
    CountingTailscale::install(home, true);
    write_executable(home.join("bin/ssh"), DEVBOX);
    std::os::unix::fs::symlink(BIN, home.join("bin/shelbi")).unwrap();
    std::fs::create_dir_all(home.join("far")).unwrap();
    let status = home.join("tailscale-status.json");
    let mut says: serde_json::Value = serde_json::from_slice(&std::fs::read(&status).unwrap()).unwrap();
    for peer in says["Peer"].as_object_mut().unwrap().values_mut().filter(|p| p["ID"] == "nDevbox") {
        peer["Online"] = false.into();
        peer["LastSeen"] = (chrono::Utc::now() - chrono::TimeDelta::minutes(150)).to_rfc3339().into();
    }
    std::fs::write(&status, says.to_string()).unwrap();
    // Both were on TCP when the last daemon stopped.
    let modes = home.join("forward-modes.json");
    std::fs::write(&modes, r#"{"devbox":{"mode":"tcp","port":47100},"elsewhere":{"mode":"tcp","port":47101}}"#).unwrap();

    let ssh = |who: &str, what: &str| {
        let log = std::fs::read_to_string(home.join("ssh.log")).unwrap_or_default();
        log.lines().filter(|l| l.starts_with(who) && l.contains(what) && !l.contains(" -G ")).count()
    };
    let command = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let out = root.cmd(&args).env("SHELBI_TEST_CALLER", "cli").output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
    };
    let commands_say_offline = |when: &str| {
        let (machines, workspaces) = (command(&["tailscale"]), command(&["workspace", "list"]));
        assert!(machines.contains("devbox  offline · last seen 2h ago"), "{when}: {machines}");
        assert!(workspaces.contains("offline (devbox last seen 2h ago)"), "{when}: {workspaces}");
        assert_eq!(ssh("cli", ""), 0, "{when}: a command asked devbox");
    };
    let daemon = || {
        let args = ["daemon", "run"].map(String::from);
        let mut cmd = root.cmd(&args);
        let log = std::fs::File::options().create(true).append(true).open(home.join("daemon.log")).unwrap();
        cmd.env("SHELBI_TEST_CALLER", "daemon").stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap()
    };
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(40);
        while !done() {
            let said = |file| std::fs::read_to_string(home.join(file)).unwrap_or_default();
            assert!(
                Instant::now() < deadline,
                "{what}: {}\n{}\n{}",
                said("ssh.log"),
                said("daemon.log"),
                said("tailnet.json")
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    /// Stopped however the test ends.
    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            stop(&mut self.0);
        }
    }

    // An attempt is due, and commands leave it to the daemon.
    commands_say_offline("due");

    // It makes one, which fails.
    let running = Running(daemon());
    wait_for("the attempt", &|| ssh("daemon", " -- true") == 1);
    std::thread::sleep(Duration::from_secs(7));
    commands_say_offline("just failed");
    assert_eq!((ssh("daemon", " -- true"), ssh("daemon", "relay")), (1, 0));

    // The next daemon doesn't repeat it, and keeps how devbox is connected.
    drop(running);
    let running = Running(daemon());
    std::thread::sleep(Duration::from_secs(8));
    commands_say_offline("after a restart");
    assert_eq!(ssh("daemon", "BatchMode"), 1, "one attempt, and nothing else");
    let kept = std::fs::read_to_string(&modes).unwrap();
    assert!(kept.contains("devbox") && !kept.contains("elsewhere"), "{kept}");

    // It answers the next one: Tailscale is wrong, and everyone knows. (One
    // more daemon, since one that found `tailscale` slow may not look for
    // minutes.)
    drop(running);
    std::fs::write(home.join("up"), "").unwrap();
    let file = home.join("tailnet.json");
    let mut due: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    due["hosts"]["devbox"]["next_real_attempt"] = chrono::Utc::now().to_rfc3339().into();
    std::fs::write(&file, due.to_string()).unwrap();
    let _running = Running(daemon());
    wait_for("its relay", &|| ssh("daemon", "relay") == 1);
    let workspaces = command(&["workspace", "list"]);
    assert!(!workspaces.contains("unreachable"), "{workspaces}");
    let machines = command(&["tailscale"]);
    assert!(machines.contains("devbox  reachable"), "{machines}");
    assert_eq!(ssh("cli", " -- true"), 0);
}
