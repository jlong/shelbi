//! Signing in through Tailscale's SSH server, against a fake `ssh` on `PATH`:
//! what each command is given, and what happens while Tailscale waits for an
//! approval. In its own test binary because `PATH` and `SHELBI_HOME` are
//! process-wide.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use shelbi_core::Host;
use shelbi_ssh::{
    approval_of, build_command, close_shared, connection_opts, ensure_reverse_forward, master_alive, run,
    run_fresh_with_deadline, run_with_deadline, sign_in, SignInError,
};
use shelbi_state::tailnet::ssh::{set_connection, waiting_approval, ApprovalLink, Connection};
use shelbi_state::test_support::{write_executable, write_tailscale_ssh};

/// How long a wait lasts at most. Each ends as soon as what it waits for happens, so only
/// a stuck test gets there.
const TEST_WAIT: Duration = Duration::from_secs(60);

/// Plays the machine. `up-<HostName>` is a shared connection to it, and a
/// command that carries `-R` opens one. While `check` exists, opening one
/// prints the link in it, as Tailscale does, and waits for the file to go. `refuses` is what it
/// says instead of signing in, at `INFO` only, as a real one does. `far-says` is
/// what the login shell there prints once signed in, before it fails.
const FAKE_SSH: &str = r##"#!/bin/sh
state=$FAKE_SSH_STATE
printf '%s\n' "$*" >> "$state/log"
name=alias forwards= info= first=
for arg in "$@"; do
  case "$arg" in
    HostName=*) name=${arg#HostName=} ;;
    -R) forwards=1 ;;
    LogLevel=*) [ -z "$first" ] && first=1 && [ "$arg" = LogLevel=INFO ] && info=1 ;;
  esac
done
case " $* " in
  *" -O check "*) [ -e "$state/up-$name" ]; exit $? ;;
  *" -O exit "*) rm -f "$state/up-$name"; exit 0 ;;
esac
case " $* " in *" ControlPath=none "*) fresh=1 ;; *) fresh= ;; esac
if [ -e "$state/refuses" ] && { [ -n "$fresh" ] || [ -n "$forwards" -a ! -e "$state/up-$name" ]; }; then
  [ -n "$info" ] && cat "$state/refuses" >&2
  exit 255
fi
if [ -n "$forwards" ] && [ ! -e "$state/up-$name" ]; then
  if [ -e "$state/check" ]; then
    if [ -n "$info" ]; then
      echo '# Tailscale SSH requires an additional check.' >&2
      printf '# To authenticate, visit: %s\n' "$(cat "$state/check")" >&2
    fi
    while [ -e "$state/check" ]; do sleep 0.02; done
    [ -n "$info" ] && echo '# Authentication checked with Tailscale SSH.' >&2
  fi
  touch "$state/up-$name"
fi
if [ -e "$state/far-says" ]; then
  cat "$state/far-says" >&2
  sleep 0.3
  exit 255
fi
case " $* " in *" echo hi"*) echo hi ;; esac
exit 0
"##;

const HOST: &str = "devbox";
const NAME: &str = "devbox.tail0000.ts.net";
const LINK: &str = "https://login.tailscale.com/a/123";

struct World {
    state: PathBuf,
    home: PathBuf,
    _guard: MutexGuard<'static, ()>,
}

fn world(tag: &str) -> World {
    static LOCK: Mutex<()> = Mutex::new(());
    static PATH_ONCE: OnceLock<()> = OnceLock::new();
    let guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let root = PathBuf::from(format!("/tmp/shts-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (state, home) = (root.join("state"), root.join("home"));
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(home.join("ssh")).unwrap();
    PATH_ONCE.get_or_init(|| {
        let bin = PathBuf::from(format!("/tmp/shts-{}-bin", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        write_executable(bin.join("ssh"), FAKE_SSH);
        std::env::set_var("PATH", format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default()));
        std::env::set_var("SHELBI_FORWARD_RETRY_ATTEMPTS", "2");
        std::env::set_var("SHELBI_FORWARD_RETRY_BACKOFF_MS", "0");
        for var in ["SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK", "SHELBI_SSH_LOG_LEVEL", "SHELBI_ROOT"] {
            std::env::remove_var(var);
        }
    });
    std::env::set_var("FAKE_SSH_STATE", &state);
    std::env::set_var("SHELBI_HOME", &home);
    World { state, home, _guard: guard }
}

impl World {
    /// `devbox` offers Tailscale SSH.
    fn offers(&self) {
        write_tailscale_ssh(&self.home, HOST, true);
    }
    fn with_tailscale(&self) {
        self.offers();
        set_connection(HOST, &over_tailscale(), false).unwrap();
    }
    fn set(&self, file: &str, text: &str) {
        std::fs::write(self.state.join(file), text).unwrap();
    }
    fn clear(&self, file: &str) {
        std::fs::remove_file(self.state.join(file)).unwrap();
    }
    fn log(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.state.join("log")).unwrap_or_default();
        let _ = std::fs::remove_file(self.state.join("log"));
        log.lines().map(str::to_string).collect()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // Lets go of an `ssh` that still waits.
        let _ = std::fs::remove_file(self.state.join("check"));
        std::thread::sleep(Duration::from_millis(60));
        let _ = std::fs::remove_dir_all(self.state.parent().unwrap_or(Path::new("/nonexistent")));
    }
}

fn devbox() -> Host {
    Host::Ssh { host: HOST.into() }
}

fn over_tailscale() -> Connection {
    Connection::Tailscale { host_name: NAME.into() }
}

fn args(cmd: &Command) -> Vec<String> {
    cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
}

/// The planned options, for a home.
fn planned(home: &Path) -> Vec<String> {
    let keys = home.join("ssh/tailnet_known_hosts");
    [
        format!("HostName={NAME}"),
        "PubkeyAuthentication=no".into(),
        format!("UserKnownHostsFile={}", keys.display()),
        "GlobalKnownHostsFile=/dev/null".into(),
        "StrictHostKeyChecking=yes".into(),
        "UpdateHostKeys=no".into(),
    ]
    .into_iter()
    .flat_map(|option| ["-o".to_string(), option])
    .collect()
}

#[test]
fn every_command_that_shares_the_connection_passes_the_same_options() {
    let world = world("same");
    let plain = args(&build_command(&devbox(), ["true"]));
    world.offers();
    assert_eq!(args(&build_command(&devbox(), ["true"])), plain, "offering it isn't using it");

    world.with_tailscale();
    let planned = planned(&world.home);
    assert_eq!(connection_opts(HOST), planned);
    assert_eq!(args(&build_command(&devbox(), ["true"])), [planned.clone(), plain].concat());
    assert_eq!(connection_opts("mac2"), Vec::<String>::new());

    // Opened, used, checked, repaired and closed.
    assert!(run(&devbox(), ["true"]).unwrap().status.success());
    assert!(master_alive(HOST));
    world.clear(&format!("up-{NAME}"));
    ensure_reverse_forward(&devbox(), None).unwrap();
    run_with_deadline(&devbox(), ["true"], TEST_WAIT).unwrap();
    run_fresh_with_deadline(HOST, ["true"], TEST_WAIT, None).unwrap();
    close_shared(HOST, &over_tailscale());
    let log = world.log();
    assert!(log.iter().any(|l| l.contains("StreamLocalBindUnlink")) && log.iter().any(|l| l.contains("-O exit")));
    for line in log {
        assert!(line.contains(&planned.join(" ")), "{line}");
    }
}

#[test]
fn unknown_tailscale_uses_todays_arguments() {
    let world = world("unknown");
    let today = args(&build_command(&devbox(), ["echo", "hi"]));
    assert!(!today.iter().any(|a| a.starts_with("HostName") || a.starts_with("PubkeyAuth")));
    run(&devbox(), ["echo", "hi"]).unwrap();
    assert_eq!(world.log(), [today.join(" ")], "and nothing but the command itself runs");

    // Back on the keys after Tailscale stopped, with a choice still on file.
    set_connection(HOST, &over_tailscale(), false).unwrap();
    set_connection(HOST, &Connection::Plain, true).unwrap();
    assert_eq!(args(&build_command(&devbox(), ["echo", "hi"])), today);
    // A file that doesn't read is no file.
    std::fs::write(world.home.join("tailscale-ssh.json"), "{").unwrap();
    assert_eq!(args(&build_command(&devbox(), ["echo", "hi"])), today);
}

#[test]
fn a_change_closes_the_connection_that_was_open() {
    let world = world("close");
    world.offers();
    run(&devbox(), ["true"]).unwrap();
    assert!(world.state.join("up-alias").exists());
    set_connection(HOST, &over_tailscale(), false).unwrap();
    assert!(!master_alive(HOST), "the new one isn't open yet");
    close_shared(HOST, &Connection::Plain);
    assert!(!world.state.join("up-alias").exists());
}

#[test]
fn a_check_prompt_is_shown_not_hung() {
    for over in [Connection::Plain, over_tailscale()] {
        let world = world(if over.is_tailscale() { "check-ts" } else { "check" });
        world.offers();
        set_connection(HOST, &over, false).unwrap();
        world.set("check", LINK);
        let started = Instant::now();
        let waits = run(&devbox(), ["echo", "hi"]).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5));
        let link = ApprovalLink::read(LINK).unwrap();
        assert_eq!(approval_of(&waits), Some(&link));
        assert_eq!(waits.to_string(), format!("approve the sign-in on Tailscale: {LINK}"));
        let failure = shelbi_ssh::failure::ConnectionFailure::from(waits);
        assert_eq!(failure.part, shelbi_ssh::failure::FailedPart::SignIn);
        assert_eq!(failure.approval, Some(link.clone()));

        // Everything else says so without making another link.
        world.log();
        assert_eq!(sign_in(&devbox(), None, TEST_WAIT), Err(SignInError::NeedsApproval(link)));
        assert!(ensure_reverse_forward(&devbox(), None).is_err());
        assert!(run(&devbox(), ["true"]).is_err());
        let dials: Vec<String> = world.log().into_iter().filter(|l| l.ends_with(" -- true")).collect();
        assert_eq!(dials, [""; 0]);

        // Approved: the `ssh` that waited is the shared connection.
        world.clear("check");
        let until = Instant::now() + Duration::from_secs(10);
        while waiting_approval(HOST).is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(master_alive(HOST));
        world.log();
        let out = run(&devbox(), ["echo", "hi"]).unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "hi\n");
        assert_eq!(world.log().len(), 2, "a look at the connection, and the command");
    }
}

/// Only what comes before the sign-in is Tailscale's. After it, whatever is
/// printed is the machine's own.
#[test]
fn what_the_machine_prints_is_never_an_approval() {
    for (at, said) in [
        format!("# To authenticate, visit: {LINK}\n"),
        format!("approve the sign-in on Tailscale: {LINK}\n"),
    ]
    .iter()
    .enumerate()
    {
        let world = world(&format!("far-{at}"));
        world.with_tailscale();
        world.set("far-says", said);
        let result = sign_in(&devbox(), None, TEST_WAIT);
        assert!(matches!(result, Err(SignInError::Unreachable(_))), "{said}: {result:?}");
        assert_eq!(waiting_approval(HOST), None, "{said}");
    }
}

/// The `ssh` that asked ends right after, as when the machine hangs up.
#[test]
fn a_connection_that_ends_isnt_waiting() {
    let world = world("hangs-up");
    world.with_tailscale();
    world.set("refuses", &format!("# To authenticate, visit: {LINK}\n"));
    assert!(matches!(sign_in(&devbox(), None, TEST_WAIT), Err(SignInError::Unreachable(_))));
    assert_eq!(waiting_approval(HOST), None);
}

#[test]
fn a_link_that_isnt_tailscales_is_no_approval() {
    let world = world("other-link");
    world.with_tailscale();
    for link in ["https://login.tailscale.com.example.com/a/1", "http://login.tailscale.com/a/1", "file:///a/1"] {
        world.set("check", link);
        let result = sign_in(&devbox(), None, Duration::from_secs(1));
        assert_eq!(result, Err(SignInError::Unreachable("no answer after 1s".into())), "{link}");
        assert_eq!(waiting_approval(HOST), None, "{link}");
    }
}

#[test]
fn the_tailnets_own_control_server_can_ask() {
    let world = world("control");
    world.with_tailscale();
    let cli = world.home.join("tailscale");
    write_executable(&cli, "#!/bin/sh\necho '{\"ControlURL\": \"https://hs.example.com\"}'\n");
    std::fs::write(world.home.join("config.yaml"), format!("tools:\n  tailscale: {}\n", cli.display())).unwrap();
    world.set("check", "https://hs.example.com/ssh/check/1");
    let Err(SignInError::NeedsApproval(link)) = sign_in(&devbox(), None, TEST_WAIT) else { panic!() };
    assert_eq!(link.to_open(), Some("https://hs.example.com/ssh/check/1"));
    assert_eq!(waiting_approval(HOST).unwrap().link, link);
}

#[test]
fn a_refusal_reaches_every_command() {
    let world = world("refused");
    world.with_tailscale();
    let refusal = "tailscale: tailnet policy does not permit you to SSH as user \"jlong\"";
    world.set("refuses", &format!("Warning: chatter\n{refusal}\n"));
    let out = run(&devbox(), ["true"]).unwrap();
    assert_eq!(String::from_utf8(out.stderr).unwrap(), format!("{refusal}\n"));
    assert_eq!(sign_in(&devbox(), None, TEST_WAIT), Err(SignInError::Auth(refusal.into())));
    // And the plain `ssh` that says whose failure it is, also with the user's keys.
    for connection in [over_tailscale(), Connection::Plain] {
        set_connection(HOST, &connection, false).unwrap();
        let out = run_fresh_with_deadline(HOST, ["true"], TEST_WAIT, None).unwrap();
        assert_eq!(String::from_utf8(out.stderr).unwrap(), format!("{refusal}\n"), "{connection:?}");
    }
}

/// What the system's `ssh` makes of the options, over a config for the alias.
#[test]
fn the_alias_keeps_its_own_options() {
    let world = world("alias");
    world.with_tailscale();
    let config = world.home.join("ssh_config");
    std::fs::write(
        &config,
        "Host devbox\n  HostName 192.0.2.1\n  User someone\n  ForwardAgent yes\n  IdentityAgent /tmp/agent.sock\n  StrictHostKeyChecking no\n",
    )
    .unwrap();
    let out = Command::new("/usr/bin/ssh").arg("-F").arg(&config).args(connection_opts(HOST)).args(["-G", HOST]).output().unwrap();
    let printed = String::from_utf8(out.stdout).unwrap();
    let is = |key: &str| printed.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).unwrap_or_default();
    assert_eq!((is("hostname"), is("user"), is("port")), (NAME, "someone", "22"));
    assert_eq!((is("forwardagent"), is("identityagent")), ("yes", "/tmp/agent.sock"));
    assert!(["no", "false"].contains(&is("pubkeyauthentication")));
    // A key that isn't in the tailnet's file is refused, whatever the config says.
    assert!(["yes", "true"].contains(&is("stricthostkeychecking")));
    assert!(is("userknownhostsfile").ends_with("ssh/tailnet_known_hosts"));
    assert_eq!(is("globalknownhostsfile"), "/dev/null");
}
