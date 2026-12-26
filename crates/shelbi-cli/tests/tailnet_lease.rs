//! Turning a machine's Tailscale SSH server on and off
//! (`Plans/tailnet-machines.md`, section 10, and rows 26 and 38 to 40 of its
//! failure catalog), with the real `shelbi` on both sides.
//!
//! The machine is `devbox`, a Shelbi home of its own on this computer. A fake
//! `ssh` runs commands in it, and a fake `tailscale` in each home says whether
//! its SSH server is on. While that is on, the fake `ssh` plays Tailscale's
//! server, and every connection from before it changed hangs, as the real ones
//! do. Neither the real `tailscale` nor a real machine is ever in reach.
//!
//! The times are short, so a lease here is seconds. That a real one is 60
//! seconds, and 10 minutes at most, is in `shelbi-state`'s own tests.
#![cfg(unix)]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use shelbi_orchestrator::tailscale_ssh::turn::{check_with, turn_with, Now, Progress, Stopped, Timing, Turn, Why};
use shelbi_app::settings::tailscale_ssh::Again;
use shelbi_orchestrator::tailscale_ssh::Busy;
use shelbi_state::tailnet::lease::{last_answer, say, Answer, Cannot, Message, Reply, Request, Word};
use shelbi_state::tailnet::policy::Suggestion;
use shelbi_state::tailnet::ssh::{self, Connection, Use, WhyNot};
use shelbi_state::test_support::write_executable;

/// How long a wait lasts at most. Each ends as soon as what it waits for happens, so only
/// a stuck test gets there.
const TEST_WAIT: Duration = Duration::from_secs(60);

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");
const HOST: &str = "devbox";
const NAME: &str = "devbox.tail0000.ts.net";
const LINK: &str = "https://login.tailscale.com/a/123";

/// `serves` is whether the machine's Tailscale SSH server is on, `policy` what
/// that says to a sign-in, and `keys` that the user's key works without it.
const FAKE_SSH: &str = r#"#!/bin/sh
state=@ROOT@/state far=@ROOT@/far
mode=plain info=
for arg in "$@"; do
  case "$arg" in
    HostName=*) mode=tailscale ;;
    LogLevel=INFO) info=1 ;;
    --) break ;;
  esac
done
case " $* " in
  *" -G "*) echo 'hostname 127.0.0.1'; echo 'port 22'; exit 0 ;;
  *" -O check "*) [ -e "$state/up-$mode" ]; exit $? ;;
  *" -O exit "*) rm -f "$state/up-$mode"; exit 0 ;;
esac
if [ ! -e "$state/up-$mode" ]; then
  serves=$(cat "$state/serves")
  if [ "$serves" = true ]; then
    if [ "$(cat "$state/policy")" = refuse ]; then
      [ -n "$info" ] && echo 'tailscale: tailnet policy does not permit you to SSH to this node' >&2
      exit 255
    fi
    if [ "$(cat "$state/policy")" = check ]; then
      [ -n "$info" ] && echo '# To authenticate, visit: @LINK@' >&2
      while [ "$(cat "$state/policy")" = check ] && [ "$(cat "$state/serves")" = true ]; do sleep 0.05; done
      [ "$(cat "$state/serves")" = true ] || exit 255
    fi
  elif [ "$mode" = tailscale ] || [ ! -e "$state/keys" ]; then
    echo 'jlong@devbox: Permission denied (publickey).' >&2
    exit 255
  fi
  printf %s "$serves" > "$state/up-$mode"
fi
# Port 22 changed hands under it.
[ "$(cat "$state/up-$mode")" = "$(cat "$state/serves")" ] || exec sleep 60
while [ "$1" != -- ]; do shift; done
shift
cd "$far" || exit 1
exec env -i HOME="$far" SHELBI_HOME="$far" SHELL=/bin/sh USER=jlong PATH="$far/bin:/usr/bin:/bin" sh -c "$*"
"#;

/// The machine's `tailscale`.
const FAR_TAILSCALE: &str = r#"#!/bin/sh
state=@ROOT@/state
echo "$*" >> "$state/far-ran"
case "$1 $2" in
  "status --json") cat '@ROOT@/far/status.json' ;;
  "get ssh") cat "$state/serves" ;;
  "set --ssh"*)
    if [ -e "$state/needs-sudo" ]; then
      printf 'Access denied: prefs write access denied\n\nUse '"'sudo tailscale $*'"'.\nTo not require root, use '"'sudo tailscale set --operator=\$USER'"' once.\n' >&2
      exit 1
    fi
    on=true; [ "$2" = --ssh=false ] && on=false
    if [ "$on" = true ] && [ -e "$state/synology" ]; then
      echo 'The Tailscale SSH server does not run on Synology.' >&2; exit 1
    fi
    if [ "$(cat "$state/serves")" != "$on" ] && [ "$3" != --accept-risk=lose-ssh ]; then
      echo 'aborted, no changes made' >&2; exit 1
    fi
    printf %s "$on" > "$state/serves.new"; mv "$state/serves.new" "$state/serves" ;;
  *) exit 1 ;;
esac
"#;

/// This computer's, which sees the machine offer Tailscale SSH once it does.
const HUB_TAILSCALE: &str = r#"#!/bin/sh
[ "$*" = "status --json" ] || exit 1
cat "@ROOT@/hub/status-$(cat '@ROOT@/state/serves').json"
"#;

struct World {
    root: PathBuf,
    /// Where the machine's own SSH server answers.
    sshd: SocketAddr,
    _guard: MutexGuard<'static, ()>,
}

impl World {
    fn new(tag: &str) -> World {
        static LOCK: Mutex<()> = Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let root = PathBuf::from(format!("/tmp/shtl-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["state", "bin", "hub/ssh", "hub/projects", "far/bin", "far/projects"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let put = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
        let script = |path: &str, text: &str| {
            let text = text.replace("@ROOT@", &root.display().to_string()).replace("@LINK@", LINK);
            write_executable(root.join(path), text);
        };
        script("bin/ssh", FAKE_SSH);
        script("far/tailscale", FAR_TAILSCALE);
        script("hub/tailscale", HUB_TAILSCALE);
        for side in ["far", "hub"] {
            let tailscale = root.join(side).join("tailscale");
            put(&format!("{side}/config.yaml"), &format!("tools:\n  tailscale: {}\n", tailscale.display()));
        }
        symlink(BIN, root.join("far/bin/shelbi")).unwrap();
        put("state/serves", "false");
        put("state/policy", "accept");
        put("state/keys", "");
        put("hub/recent-remotes.json", r#"{ "machines": [{ "host": "devbox" }] }"#);
        put("hub/status-false.json", &tailnet(false).to_string());
        put("hub/status-true.json", &tailnet(true).to_string());
        let me = json!({ "ID": "nDevbox", "DNSName": format!("{NAME}."), "TailscaleIPs": ["127.0.0.1"], "Online": true });
        put("far/status.json", &json!({ "BackendState": "Running", "Self": me }).to_string());

        use_home(&root);
        World { root, sshd: own_ssh_server(), _guard: guard }
    }

    fn set(&self, file: &str, text: &str) {
        std::fs::write(self.root.join("state").join(file), text).unwrap();
    }

    fn clear(&self, file: &str) {
        std::fs::remove_file(self.root.join("state").join(file)).unwrap();
    }

    fn serves(&self) -> bool {
        std::fs::read_to_string(self.root.join("state/serves")).unwrap() == "true"
    }

    /// Every `tailscale set` on the machine.
    fn sets(&self) -> Vec<String> {
        self.ran().into_iter().filter(|line| line.starts_with("set")).collect()
    }

    fn ran(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.root.join("state/far-ran")).unwrap_or_default();
        text.lines().map(str::to_string).collect()
    }

    fn timing(&self) -> Timing {
        Timing {
            lease: Duration::from_secs(3),
            most: Duration::from_secs(60),
            keep: Duration::from_millis(500),
            shown: Duration::from_secs(10),
            sign_in: Duration::from_secs(2),
            one_try: Duration::from_secs(5),
            again: Duration::from_millis(100),
            refusals: 3,
            ssh_port: self.sshd.port(),
        }
    }

    fn turn(&self, turn: Turn) -> Result<(), Box<Stopped>> {
        turn_with(&self.timing(), HOST, HOST, turn, &|_| {}, &AtomicBool::new(false))
    }

    fn turn_on(&self) -> Box<Stopped> {
        self.turn(Turn::On).expect_err("it can't be turned on")
    }

    /// A command on the machine, over no `ssh`.
    fn far(&self, what: &str) -> Command {
        let far = self.root.join("far");
        let mut command = Command::new(BIN);
        command.args(["__tailnet-lease", what]).env_clear();
        command.env("SHELBI_HOME", &far).env("HOME", &far).env("PATH", "/usr/bin:/bin").env("SHELL", "/bin/sh");
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        command
    }

    /// A holder that this test started itself, so that it may end it.
    fn holder(&self, request: &Request) -> (Child, SocketAddr) {
        let held = json!({ "request": request, "cli": self.root.join("far/tailscale"), "address": "127.0.0.1" });
        let mut child = self.far("hold").spawn().unwrap();
        child.stdin.take().unwrap().write_all(held.to_string().as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        match last_answer(&line) {
            Some(Answer::Ready { address }) => (child, address),
            other => panic!("{other:?}: {line}"),
        }
    }

    fn request(&self, turn: Turn) -> Request {
        let timing = self.timing();
        Request::new(turn, timing.lease, timing.most, timing.ssh_port).unwrap()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // Ends an `ssh` that still waits, and then any holder by itself.
        let _ = std::fs::write(self.root.join("state/policy"), "refuse");
        shelbi_orchestrator::remote_session::reset_relays();
        std::thread::sleep(Duration::from_millis(100));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Have this process be the hub whose home is in `root`.
fn use_home(root: &Path) {
    static USUAL_PATH: OnceLock<String> = OnceLock::new();
    let usual = USUAL_PATH.get_or_init(|| std::env::var("PATH").unwrap_or_default());
    for var in ["SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK", "SHELBI_SSH_LOG_LEVEL", "SHELBI_ROOT"] {
        std::env::remove_var(var);
    }
    std::env::set_var("SHELBI_HOME", root.join("hub"));
    std::env::set_var("PATH", format!("{}:{usual}", root.join("bin").display()));
}

/// What this computer's Tailscale says: five devices with one tag, a phone
/// among them.
fn tailnet(devbox_serves: bool) -> Value {
    let mut status: Value =
        serde_json::from_str(include_str!("../../shelbi-state/tests/fixtures/tailnet/tagged.json")).unwrap();
    let peers = status["Peer"].as_object_mut().unwrap();
    for peer in peers.values_mut() {
        peer["Tags"] = json!(["tag:my-devices"]);
    }
    let devbox = peers.values_mut().find(|p| p["DNSName"] == format!("{NAME}.")).expect("devbox is in the fixture");
    devbox["TailscaleIPs"] = json!(["127.0.0.1"]);
    devbox["Online"] = json!(true);
    devbox.as_object_mut().unwrap().remove("sshHostKeys");
    if devbox_serves {
        devbox["sshHostKeys"] = json!(["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA=="]);
    }
    status
}

/// Something that greets like the machine's own SSH server.
fn own_ssh_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.write_all(b"SSH-2.0-OpenSSH_10.2\r\n");
        }
    });
    at
}

fn wait_for(what: &str, is_so: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !is_so() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

const CHECK: &str = "set --ssh=false";
const ON: &str = "set --ssh --accept-risk=lose-ssh";
const OFF: &str = "set --ssh=false --accept-risk=lose-ssh";

#[test]
fn it_turns_on_and_off_again() {
    let world = World::new("on");
    let heard = RefCell::new(Vec::new());
    let hear = |progress| heard.borrow_mut().push(progress);
    turn_with(&world.timing(), HOST, HOST, Turn::On, &hear, &AtomicBool::new(false)).unwrap();

    assert_eq!(heard.take(), [Progress::Checking, Progress::Changing, Progress::SigningIn]);
    assert_eq!(world.sets(), [CHECK, ON], "the undo is tried first, while it changes nothing");
    assert!(ssh::in_force(HOST).is_tailscale());
    assert_eq!(ssh::choice(HOST), Some(Use::On));
    assert!(ssh::turned_on_by_shelbi(HOST).is_some());
    std::thread::sleep(world.timing().lease + Duration::from_secs(1));
    assert!(world.serves(), "nothing undoes it once it worked");

    // Again: there's nothing to change there.
    world.turn(Turn::On).unwrap();
    assert_eq!(world.sets().len(), 2);

    world.turn(Turn::Off).unwrap();
    assert!(!world.serves());
    assert_eq!(world.sets()[2..], ["set --ssh", OFF]);
    assert_eq!((ssh::in_force(HOST), ssh::choice(HOST)), (Connection::Plain, None));
    assert_eq!(ssh::turned_on_by_shelbi(HOST), None);

    // What someone else turned on isn't Shelbi's to turn off.
    world.set("serves", "true");
    assert_eq!(world.turn(Turn::Off).unwrap_err().why, Why::NotOurs);
    assert_eq!(world.sets().len(), 4);
}

#[test]
fn turning_off_without_a_key_that_works_turns_it_back_on() {
    let world = World::new("nokey");
    world.turn(Turn::On).unwrap();
    world.clear("keys");

    let stopped = world.turn(Turn::Off).unwrap_err();
    assert_eq!(stopped.now, Now::ChangedBack);
    assert_eq!(
        stopped.message(),
        "Shelbi couldn't sign in to devbox with Tailscale SSH off: jlong@devbox: Permission denied (publickey). \
         devbox turned Tailscale SSH back on."
    );
    assert!(world.serves() && ssh::in_force(HOST).is_tailscale());
    assert!(ssh::turned_on_by_shelbi(HOST).is_some(), "so it can be tried again");
}

#[test]
fn a_refused_sign_in_shows_the_rule() {
    let world = World::new("rule");
    world.set("policy", "refuse");
    let stopped = world.turn_on();

    assert!(matches!(stopped.why, Why::Refused(_)), "{stopped:?}");
    assert_eq!(
        stopped.message(),
        "Your tailnet policy doesn't let this computer sign in to devbox. devbox turned Tailscale SSH back off."
    );
    let Some(Suggestion::Add { rule, narrower: Some(narrower) }) = &stopped.policy else {
        panic!("{:?}", stopped.policy);
    };
    // The shared tag is fine as a source, with every device it lets in named.
    assert!(rule.text.contains(r#""src":    ["tag:my-devices"]"#), "{}", rule.text);
    for device in ["devbox", "iphone-14-pro", "mac1", "mac2", "ohmacky"] {
        assert!(rule.allows.contains(device) && rule.lets_in.iter().any(|d| d == device), "{device}: {}", rule.allows);
    }
    assert!(narrower.text.contains(r#""src":    ["tag:shelbi-hub"]"#) && narrower.lets_in == ["mac1"]);
    assert!(stopped.steps("Check").is_empty(), "it's back as it was");
}

#[test]
fn turning_on_without_a_rule_undoes_itself() {
    // Told to, at once.
    let world = World::new("norule");
    world.set("policy", "refuse");
    let long = Timing { lease: Duration::from_secs(60), ..world.timing() };
    let started = Instant::now();
    let stopped = turn_with(&long, HOST, HOST, Turn::On, &|_| {}, &AtomicBool::new(false)).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(45), "it didn't wait for the lease to run out");
    assert_eq!(stopped.now, Now::ChangedBack);
    assert_eq!(world.sets(), [CHECK, ON, OFF]);
    assert!(!world.serves());
    assert_eq!((ssh::in_force(HOST), ssh::choice(HOST)), (Connection::Plain, None));
    assert_eq!(ssh::turned_on_by_shelbi(HOST), None);
    assert!(shelbi_orchestrator::remote_session::try_host(&shelbi_core::Host::Ssh { host: HOST.into() }).is_ok());
}

#[test]
fn a_pending_approval_holds_the_undo() {
    let world = World::new("approve");
    world.set("policy", "check");
    let waited = world.timing().lease * 3;
    let approved = std::thread::scope(|scope| {
        let links = Mutex::new(Vec::new());
        let hear = |progress| {
            if let Progress::NeedsApproval { link } = progress {
                links.lock().unwrap().push((link, Instant::now()));
                scope.spawn(|| {
                    // As long as 5 minutes are to a real lease, and more.
                    std::thread::sleep(waited);
                    assert!(world.serves(), "it went on waiting");
                    world.set("policy", "accept");
                });
            }
        };
        let turned = turn_with(&world.timing(), HOST, HOST, Turn::On, &hear, &AtomicBool::new(false));
        let links = links.into_inner().unwrap();
        assert_eq!(links.len(), 1, "one link is told once");
        assert_eq!(links[0].0.to_open(), Some(LINK));
        assert!(links[0].1.elapsed() >= waited);
        turned
    });
    approved.unwrap();
    assert!(world.serves() && ssh::in_force(HOST).is_tailscale());
    assert_eq!(world.sets(), [CHECK, ON]);
}

#[test]
fn an_approval_that_never_comes_undoes_it() {
    let world = World::new("never");
    world.set("policy", "check");
    let short = Timing { most: Duration::from_secs(5), ..world.timing() };
    let stopped = turn_with(&short, HOST, HOST, Turn::On, &|_| {}, &AtomicBool::new(false)).unwrap_err();
    // The machine's own limit and the hub's run out together.
    assert!(matches!(stopped.why, Why::NotApproved | Why::TooLate), "{stopped:?}");
    assert_eq!(stopped.now, Now::ChangedBack);
    assert!(!world.serves() && ssh::in_force(HOST) == Connection::Plain);
    assert_eq!(ssh::needing_approval(), Default::default());
}

#[test]
fn cancelling_undoes_it() {
    let world = World::new("cancel");
    world.set("policy", "check");
    let cancel = AtomicBool::new(false);
    let hear = |progress| {
        if matches!(progress, Progress::NeedsApproval { .. }) {
            cancel.store(true, Ordering::SeqCst);
        }
    };
    let stopped = turn_with(&world.timing(), HOST, HOST, Turn::On, &hear, &cancel).unwrap_err();
    assert_eq!((stopped.why, stopped.now), (Why::Cancelled, Now::ChangedBack));
    assert!(!world.serves());
}

/// The hub that `silence_undoes_it` kills. It never ends by itself.
#[test]
#[ignore = "only silence_undoes_it runs it, as a process of its own"]
fn a_hub_that_waits_for_an_approval() {
    let Some(root) = std::env::var_os("SHELBI_TEST_LEASE_ROOT").map(PathBuf::from) else { return };
    use_home(&root);
    let port = std::env::var("SHELBI_TEST_LEASE_PORT").unwrap().parse().unwrap();
    let timing = Timing {
        lease: Duration::from_secs(3),
        keep: Duration::from_millis(500),
        again: Duration::from_millis(100),
        ssh_port: port,
        ..Timing::default()
    };
    let _ = turn_with(&timing, HOST, HOST, Turn::On, &|_| {}, &AtomicBool::new(false));
}

#[test]
fn silence_undoes_it() {
    let world = World::new("silence");
    world.set("policy", "check");
    let mut hub = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_hub_that_waits_for_an_approval", "--ignored"])
        .env("SHELBI_TEST_LEASE_ROOT", &world.root)
        .env("SHELBI_TEST_LEASE_PORT", world.sshd.port().to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the sign-in waits for an approval", || ssh::waiting_approval(HOST).is_some());
    std::thread::sleep(world.timing().lease + Duration::from_secs(1));
    let was_held = world.serves();
    hub.kill().unwrap();
    hub.wait().unwrap();
    let silent = Instant::now();
    assert!(was_held, "the hub kept it");

    wait_for("the machine undoes it", || !world.serves());
    assert!(silent.elapsed() > Duration::from_secs(1), "{:?}", silent.elapsed());
    assert_eq!(world.sets(), [CHECK, ON, OFF]);

    // A hub that comes back connects the old way again.
    assert!(ssh::in_force(HOST).is_tailscale());
    shelbi_state::tailnet::refresh_if_older_than(Duration::ZERO).unwrap();
    shelbi_orchestrator::tailscale_ssh::settle(HOST).unwrap();
    assert_eq!(ssh::in_force(HOST), Connection::Plain);
}

#[test]
fn a_holder_that_is_told_to_end_undoes_it_first() {
    let world = World::new("term");
    let request = world.request(Turn::On);
    let long = Request::new(Turn::On, Duration::from_secs(60), Duration::from_secs(60), 22).unwrap();
    let say_to = |address, token: &str, word| say(address, &Message { token: token.into(), word }, TEST_WAIT);

    let (mut holder, address) = world.holder(&long);
    // Another hub can't start one meanwhile, and nobody else is listened to.
    let mut second = world.far("start").spawn().unwrap();
    second.stdin.take().unwrap().write_all(&serde_json::to_vec(&request).unwrap()).unwrap();
    let said = String::from_utf8(second.wait_with_output().unwrap().stdout).unwrap();
    assert_eq!(last_answer(&said), Some(Answer::Cannot(Cannot::UnderWay)), "{said}");
    assert!(say_to(address, &request.token, Word::Change).is_err());
    assert!(!world.serves());

    assert_eq!(say_to(address, &long.token, Word::Hello).unwrap(), Reply::Ok);
    assert_eq!(say_to(address, &long.token, Word::Change).unwrap(), Reply::Ok);
    assert!(world.serves());
    // SAFETY: signals this test's own child, which hasn't been waited for.
    unsafe { libc::kill(holder.id() as libc::pid_t, libc::SIGTERM) };
    assert!(holder.wait().unwrap().success());
    assert!(!world.serves());
    assert_eq!(world.sets(), [CHECK, ON, OFF]);
}

#[test]
fn without_an_undo_nothing_is_run() {
    let world = World::new("noundo");
    let by_hand = |stopped: &Stopped| {
        assert_eq!(stopped.now, Now::NothingChanged);
        let copies: Vec<_> = stopped.steps("Check").iter().map(|s| s.copy).collect();
        assert_eq!(copies, [None, Some("sudo tailscale set --ssh"), Some("sudo tailscale set --ssh=false")]);
        assert!(matches!(stopped.policy, Some(Suggestion::Add { .. })), "the rule goes first: {stopped:?}");
        assert!(!world.serves());
    };

    world.set("needs-sudo", "");
    let sudo = world.turn_on();
    assert_eq!(sudo.why, Why::Cannot(Cannot::NeedsSudo));
    by_hand(&sudo);
    world.clear("needs-sudo");

    // Its own SSH server is off: nothing to go back to.
    let nobody = Timing { ssh_port: 1, ..world.timing() };
    let no_server = turn_with(&nobody, HOST, HOST, Turn::On, &|_| {}, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(no_server.why, Why::Cannot(Cannot::NoSshServer));
    by_hand(&no_server);

    // What would undo it runs, but nothing gets through to it.
    let shelbi = world.root.join("far/bin/shelbi");
    let only = |case: &str| {
        std::fs::remove_file(&shelbi).unwrap();
        write_executable(&shelbi, format!("#!/bin/sh\ncase \"$2\" in {case} esac\nexec '{BIN}' \"$@\"\n"));
    };
    only(r#"start) echo '{"is":"ready","address":"127.0.0.1:1"}'; exit ;;"#);
    let unheard = world.turn_on();
    assert_eq!(unheard.why, Why::NoUndo);
    by_hand(&unheard);
    // Nor is another machine's address trusted.
    only(r#"start) echo '{"is":"ready","address":"192.0.2.1:9"}'; exit ;;"#);
    assert_eq!(world.turn_on().why, Why::NoUndo);

    only("look) echo \"error: unrecognized subcommand '__tailnet-lease'\" >&2; exit 2 ;;");
    let old = world.turn_on();
    assert!(old.why == Why::OldShelbi && old.offers_setup());
    by_hand(&old);

    std::fs::remove_file(&shelbi).unwrap();
    let none = world.turn_on();
    assert!(none.why == Why::NoShelbi && none.offers_setup());
    by_hand(&none);

    assert!(world.sets().iter().all(|set| set == CHECK), "{:?}", world.sets());
    assert_eq!(ssh::in_force(HOST), Connection::Plain);
}

#[test]
fn a_mac_with_the_tailscale_app_is_left_alone() {
    let world = World::new("app");
    let app = world.root.join("far/Tailscale.app/Contents/MacOS/Tailscale");
    std::fs::create_dir_all(app.parent().unwrap()).unwrap();
    write_executable(&app, std::fs::read(world.root.join("far/tailscale")).unwrap());
    let config = format!("tools:\n  tailscale: {}\n", app.display());
    std::fs::write(world.root.join("far/config.yaml"), config).unwrap();

    let stopped = world.turn_on();
    assert_eq!(
        stopped.message(),
        "devbox uses the Tailscale app, which can't accept Tailscale SSH. Shelbi keeps using your SSH keys."
    );
    assert!(stopped.now == Now::NothingChanged && stopped.steps("Check").is_empty() && stopped.policy.is_none());
    assert_eq!(world.ran(), [""; 0], "running the app's CLI can start the app");
    assert_eq!(ssh::cannot_serve(HOST).map(|c| c.why), Some(WhyNot::App));
}

#[test]
fn a_nas_gives_tailscales_own_reason() {
    let world = World::new("nas");
    world.set("synology", "");
    let stopped = world.turn_on();
    assert_eq!(
        stopped.message(),
        "devbox can't accept Tailscale SSH. Tailscale says: The Tailscale SSH server does not run on Synology."
    );
    assert!(stopped.now == Now::NothingChanged && stopped.steps("Check").is_empty());
    assert_eq!(ssh::cannot_serve(HOST).map(|c| c.why), Some(WhyNot::Unsupported));
    assert!(!world.serves() && ssh::in_force(HOST) == Connection::Plain);
}

#[test]
fn turning_it_on_with_a_worker_running_is_refused() {
    let world = World::new("busy");
    // One that another hub started, which only the machine knows about.
    let session = world.root.join("far/sessions/s0");
    std::fs::create_dir_all(&session).unwrap();
    let meta = shelbi_session::meta::Meta {
        pane: None,
        id: "s0".into(),
        name: "site/ws/echo".into(),
        argv: vec!["claude".into()],
        cwd: session.clone(),
        task: Some("add-docs".into()),
        launched_at: "2026-12-15T00:00:00Z".into(),
        protocol_version: shelbi_proto::PROTOCOL_VERSION,
        pid: 0,
    };
    std::fs::write(session.join("meta.json"), meta.to_json().unwrap()).unwrap();
    let live = shelbi_session::lock::SessionLock::acquire(&session.join("lock")).unwrap();

    for turn in [Turn::On, Turn::Off] {
        if turn == Turn::Off {
            world.set("serves", "true");
            world.clear("up-plain");
            ssh::note_turned(HOST, true).unwrap();
        }
        let stopped = world.turn(turn).unwrap_err();
        let this = if turn.is_on() { "Turn this on" } else { "Turn this off" };
        assert_eq!(stopped.message(), format!("add-docs is running on devbox (echo). {this} when it's done."));
        assert_eq!(stopped.now, Now::NothingChanged);
    }
    assert_eq!(world.sets(), [""; 0], "not even the check that changes nothing");
    drop(live);

    // Nor do two changes of one machine overlap.
    world.set("serves", "false");
    world.clear("up-plain");
    let other = ssh::try_lock_change(HOST).unwrap().unwrap();
    assert_eq!(world.turn_on().why, Why::Busy(Busy::Changing));
    assert_eq!(world.sets(), [""; 0]);
    drop(other);
    world.turn(Turn::On).unwrap();
}

#[test]
fn check_again_after_the_steps_by_hand_only_signs_in() {
    let world = World::new("byhand");
    world.set("serves", "true");
    world.set("policy", "refuse");
    let refused = world.turn_on();
    assert!(matches!(refused.why, Why::Refused(_)), "{refused:?}");
    assert!(refused.now == Now::NothingChanged && refused.policy.is_some());
    let copies: Vec<_> = refused.steps("Check").iter().map(|s| s.copy).collect();
    assert_eq!(copies, [Some("sudo tailscale set --ssh=false")], "there's no undo, so it says how");

    world.set("policy", "accept");
    world.turn(Turn::On).unwrap();
    assert!(ssh::in_force(HOST).is_tailscale() && ssh::choice(HOST) == Some(Use::On));
    assert_eq!(ssh::turned_on_by_shelbi(HOST), None, "Shelbi didn't");
    assert_eq!(world.sets(), [""; 0]);
}

/// After the steps by hand on a machine without Shelbi, which couldn't be asked
/// whether it's on.
#[test]
fn check_again_needs_no_shelbi_there() {
    let world = World::new("check");
    std::fs::remove_file(world.root.join("far/bin/shelbi")).unwrap();
    let timing = Timing { one_try: Duration::from_secs(2), ..world.timing() };
    let check = || check_with(&timing, HOST, HOST, &|_| {}, &AtomicBool::new(false));

    let not_on = check().unwrap_err();
    assert_eq!((&not_on.why, not_on.now), (&Why::NotOnYet, Now::NothingChanged));
    assert_eq!(not_on.message(), "Tailscale doesn't say that Tailscale SSH is on at devbox.");
    assert!(not_on.steps("Check").len() == 3 && not_on.policy.is_some() && not_on.again() == Again::Check);

    // Turned on by hand, before the rule was added.
    world.set("serves", "true");
    world.set("policy", "refuse");
    let refused = check().unwrap_err();
    assert!(matches!(refused.why, Why::Refused(_)) && refused.policy.is_some(), "{refused:?}");
    assert_eq!(refused.again(), Again::Check);
    let copies: Vec<_> = refused.steps("Check").iter().map(|s| s.copy).collect();
    assert_eq!(copies, [Some("sudo tailscale set --ssh=false")]);

    world.set("policy", "accept");
    check().unwrap();
    assert!(ssh::in_force(HOST).is_tailscale() && ssh::choice(HOST) == Some(Use::On));
    assert_eq!(ssh::turned_on_by_shelbi(HOST), None);
    assert_eq!(world.ran(), [""; 0], "nothing ran its tailscale");
}

/// The command asks first, and without a terminal it needs `--yes`.
#[test]
fn the_command_changes_nothing_before_the_user_agrees() {
    let world = World::new("command");
    let run = |args: &[&str]| {
        let mut command = Command::new(BIN);
        command.args(["tailscale", "ssh"]).args(args).stdin(Stdio::null());
        command.env("HOME", world.root.join("hub"));
        let out = command.output().unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (out.status.success(), text(&out.stdout) + &text(&out.stderr))
    };

    let (went, said) = run(&["devbox", "on"]);
    assert!(!went, "{said}");
    for part in ["Turn on Tailscale SSH on devbox?", "tailscale set --ssh\n", "will hang", "--yes"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert_eq!(world.ran(), [""; 0], "it didn't even ask the machine");
    assert!(!world.serves() && ssh::choice(HOST).is_none());

    let (went, said) = run(&["nowhere", "on"]);
    assert!(!went && said.contains("nowhere isn't a machine on your tailnet that Shelbi connects to"), "{said}");

    // It offers it already, so there is nothing to agree to.
    world.set("serves", "true");
    let (went, said) = run(&["devbox", "on"]);
    assert!(went && said.contains("Shelbi signs in to devbox with Tailscale SSH now."), "{said}");
    assert!(ssh::in_force(HOST).is_tailscale());
    assert!(world.sets().is_empty());

    // Someone else turned it on there, so off is only about this computer.
    let (went, said) = run(&["devbox", "off"]);
    assert!(went && said.contains("devbox: off"), "{said}");
    assert_eq!((ssh::choice(HOST), ssh::in_force(HOST)), (Some(Use::Off), Connection::Plain));
    assert!(world.serves() && world.sets().is_empty());

    let (went, said) = run(&["on"]);
    assert!(went && said.contains("Connect with Tailscale SSH: on"), "{said}");
    let (went, said) = run(&["devbox", "auto"]);
    assert!(went && said.contains("devbox: automatic"), "{said}");
    assert!(ssh::in_force(HOST).is_tailscale(), "as the switch says");
}

#[test]
fn when_the_undo_isnt_known_to_have_run_it_says_how_to_do_it_there() {
    let stopped = |turn| {
        let why = Why::NoSignIn("Operation timed out".into());
        Stopped { turn, name: HOST.into(), why, now: Now::Unknown, policy: None }
    };
    assert_eq!(
        stopped(Turn::On).message(),
        "Shelbi couldn't sign in to devbox with Tailscale SSH on: Operation timed out. Shelbi can't tell whether \
         devbox turned Tailscale SSH back off."
    );
    let steps = |turn| stopped(turn).steps("Check").into_iter().map(|s| (s.text, s.copy)).collect::<Vec<_>>();
    let back = |to: &str| format!("At devbox itself, run this to turn it back {to}.");
    assert_eq!(steps(Turn::On), [(back("off"), Some("sudo tailscale set --ssh=false"))]);
    assert_eq!(steps(Turn::Off), [(back("on"), Some("sudo tailscale set --ssh"))]);
}
