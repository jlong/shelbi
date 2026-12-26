use std::time::SystemTime;

use serde_json::json;
use shelbi_app::launch::machines::ManualClock;
use shelbi_state::tailnet::{FailedPart, Failure};

use super::*;

/// One clock for the poll, its fake Tailscale and the test.
#[derive(Clone)]
struct ByHand(Arc<ManualClock>);

impl Clock for ByHand {
    fn now(&self) -> Instant {
        self.0.now()
    }

    fn wall(&self) -> SystemTime {
        self.0.wall()
    }
}

/// What Tailscale says about a host: its state, and when it last answered
/// Shelbi.
type Says = (&'static str, &'static str, Option<DateTime<Utc>>);

/// A Tailscale that says what the test tells it, read as `refresh_if_due`
/// does.
struct Fake {
    clock: ByHand,
    enabled: bool,
    remotes: bool,
    installed: bool,
    every: u64,
    says: Vec<Says>,
    file: Option<Arc<TailnetFile>>,
    /// Every time `tailscale` ran, and whether it was for a wake.
    runs: Vec<(Instant, bool)>,
    /// How long each run takes.
    takes: Duration,
    /// How many times it was asked to try offline machines for real.
    tries: usize,
}

impl Fake {
    fn now(&self) -> DateTime<Utc> {
        self.clock.wall().into()
    }

    fn read(&self) -> TailnetFile {
        let hosts: serde_json::Map<_, _> = self
            .says
            .iter()
            .map(|(host, state, last_ssh_ok)| {
                // Tailscale last saw one that is offline when it was first asked.
                let last_seen = (*state == "offline").then(|| self.now() - chrono::TimeDelta::seconds(90));
                let is = json!({ "peer": format!("n-{host}"), "tailscale": state, "last_seen": last_seen, "last_ssh_ok": last_ssh_ok });
                (host.to_string(), is)
            })
            .collect();
        let file = json!({
            "version": 1, "checked_at": self.now(), "every_secs": self.every, "backend": "running", "hosts": hosts,
        });
        serde_json::from_value(file).unwrap()
    }
}

impl Tailnet for Fake {
    fn is_enabled(&mut self) -> bool {
        self.enabled
    }

    fn has_remotes(&mut self) -> bool {
        self.remotes
    }

    fn last_reading(&mut self) -> Option<Arc<TailnetFile>> {
        self.file.clone()
    }

    fn refresh(&mut self, woke: bool) -> shelbi_core::Result<Refresh> {
        if !self.enabled || !self.installed {
            self.file = None;
            return Ok(if self.enabled { Refresh::NotFound } else { Refresh::Off });
        }
        let now = self.now();
        let recent = |f: &&Arc<TailnetFile>| now - f.checked_at < chrono::TimeDelta::from_std(f.every()).unwrap();
        if let Some(file) = self.file.as_ref().filter(recent).filter(|_| !woke) {
            return Ok(Refresh::Recent((**file).clone()));
        }
        self.runs.push((self.clock.now(), woke));
        let file = self.read();
        self.clock.0.advance(self.takes);
        self.file = Some(Arc::new(file.clone()));
        Ok(Refresh::Ran(file))
    }

    fn try_offline(&mut self) {
        self.tries += 1;
    }
}

type FakePoll = Poll<ByHand, Fake>;

/// A poll with one remote, `devbox`, which Tailscale says is `state`.
fn watching(state: &'static str) -> FakePoll {
    let clock = ByHand(Arc::new(ManualClock::new()));
    let fake = Fake {
        clock: clock.clone(),
        enabled: true,
        remotes: true,
        installed: true,
        every: 20,
        says: vec![("devbox", state, None)],
        file: None,
        runs: Vec::new(),
        takes: Duration::ZERO,
        tries: 0,
    };
    Poll::new(clock, fake)
}

impl FakePoll {
    /// Let `secs` pass, ticking once a second.
    fn pass(&mut self, secs: u64) -> Vec<Change> {
        let mut changes = Vec::new();
        for _ in 0..secs {
            changes.extend(self.tick());
            self.clock.0.advance(TICK);
        }
        changes
    }

    /// The next reading says `devbox` is `state`.
    fn reading(&mut self, state: &'static str) -> Vec<Change> {
        self.tailnet.says[0].1 = state;
        let before = self.tailnet.runs.len();
        let mut changes = Vec::new();
        while self.tailnet.runs.len() == before {
            changes.extend(self.pass(1));
        }
        changes
    }

    fn runs(&self) -> usize {
        self.tailnet.runs.len()
    }
}

fn sides(changes: Vec<Change>) -> Vec<(String, Side)> {
    changes.into_iter().map(|c| (c.host, c.side)).collect()
}

fn devbox(side: Side) -> Vec<(String, Side)> {
    vec![("devbox".into(), side)]
}

// --- When it polls ----------------------------------------------------------

#[test]
fn it_polls_as_often_as_the_file_says() {
    let mut poll = watching("online");
    poll.pass(60);
    assert_eq!(poll.runs(), 3, "at once, then every 20 seconds");

    // A large tailnet, or one that is stopped or failing, is asked less.
    poll.tailnet.every = 60;
    poll.pass(1);
    poll.tailnet.runs.clear();
    poll.pass(59);
    assert_eq!(poll.runs(), 0);
    poll.pass(1);
    assert_eq!(poll.runs(), 1);

    // Reading takes time of its own, and the wait starts after it. Otherwise
    // every other call would come too early, and find the file still recent.
    let mut slow = watching("online");
    slow.tailnet.takes = Duration::from_secs(5);
    slow.pass(60);
    let gaps: Vec<_> = slow.tailnet.runs.windows(2).map(|w| (w[1].0 - w[0].0).as_secs()).collect();
    assert!(gaps.len() >= 2 && gaps.iter().all(|gap| *gap == 25), "{gaps:?}");
}

#[test]
fn each_reading_looks_for_an_offline_machine_to_try() {
    let mut poll = watching("offline");
    poll.pass(60);
    assert_eq!((poll.runs(), poll.tailnet.tries), (3, 3));
    // Nothing says a machine is offline, so there's nothing to try.
    poll.tailnet.enabled = false;
    poll.pass(60);
    assert_eq!(poll.tailnet.tries, 3);
}

#[test]
fn no_remotes_means_no_polling() {
    let mut poll = watching("online");
    poll.tailnet.remotes = false;
    poll.pass(600);
    assert_eq!(poll.runs(), 0);
    // A wake doesn't change that.
    poll.clock.0.sleep(Duration::from_secs(3600));
    poll.pass(60);
    assert_eq!(poll.runs(), 0);

    // The first remote is noticed within an ordinary poll.
    poll.tailnet.remotes = true;
    poll.pass(20);
    assert_eq!(poll.runs(), 1);
}

#[test]
fn a_wake_polls_at_once() {
    let mut poll = watching("online");
    poll.pass(3);
    assert_eq!(poll.tailnet.runs, [(poll.tailnet.runs[0].0, false)]);

    poll.clock.0.sleep(Duration::from_secs(2 * 3600));
    let old = poll.tailnet.file.clone().unwrap();
    assert!(!old.is_fresh(poll.tailnet.now()), "what it said before the sleep is ignored");
    poll.pass(1);
    assert_eq!(poll.runs(), 2);
    assert!(poll.tailnet.runs[1].1, "and the hosts are worked out again");

    poll.pass(40);
    assert!(!poll.tailnet.runs[2].1, "once is enough");
}

#[test]
fn a_cli_that_shows_up_is_found() {
    let mut poll = watching("online");
    poll.tailnet.installed = false;
    poll.pass(10);
    poll.tailnet.installed = true;
    poll.pass(280);
    assert_eq!(poll.runs(), 0, "it looks every five minutes");
    poll.pass(20);
    assert_eq!(poll.runs(), 1);

    // An app's picker looked first, and wrote the file.
    let mut poll = watching("online");
    poll.tailnet.installed = false;
    poll.pass(10);
    poll.tailnet.installed = true;
    poll.tailnet.file = Some(Arc::new(poll.tailnet.read()));
    poll.pass(21);
    assert_eq!(poll.runs(), 1, "it carries on from there");
}

// --- What is news -----------------------------------------------------------

#[test]
fn unreachable_becomes_offline_when_the_peer_drops() {
    let mut poll = watching("online");
    assert!(poll.reading("online").is_empty());
    // It died, and Tailscale hasn't noticed: a failed attempt says why.
    let failure = || Some(Failure { part: FailedPart::Ssh, line: Some("Connection timed out".into()), approval: None });
    let state = |poll: &FakePoll| {
        tailnet::machine_state(poll.tailnet.file.as_deref(), "devbox", failure(), poll.tailnet.now())
    };
    let MachineState::Unreachable(why) = state(&poll) else { panic!("{:?}", state(&poll)) };
    assert!(why.online);

    // The status follows the first reading that says so, the event the second.
    assert!(poll.reading("offline").is_empty());
    assert!(matches!(state(&poll), MachineState::Offline(_)));
    let changes = poll.reading("offline");
    assert!(changes[0].last_seen.is_some());
    assert_eq!(sides(changes), devbox(Side::Offline));

    assert!(poll.reading("offline").is_empty(), "once");
    assert!(poll.reading("online").is_empty());
    assert_eq!(sides(poll.reading("online")), devbox(Side::Online));
    assert!(poll.reading("online").is_empty(), "once");
}

#[test]
fn a_flapping_peer_logs_once() {
    let mut poll = watching("online");
    for _ in 0..10 {
        assert!(poll.reading("online").is_empty());
        assert!(poll.reading("offline").is_empty());
    }
    assert_eq!(sides(poll.reading("offline")), devbox(Side::Offline), "until two agree");
    // Nor does a reading that says nothing count as agreeing.
    for state in ["online", "unknown", "online", "offline", "online", "unknown"] {
        assert!(poll.reading(state).is_empty());
    }
    assert_eq!(sides(poll.pass(60)), []);
}

#[test]
fn a_machine_that_still_answers_is_no_news() {
    let mut poll = watching("online");
    poll.reading("online");
    // Tailscale lost it, and a link to it is up.
    for _ in 0..5 {
        poll.tailnet.says[0].2 = Some(poll.tailnet.now());
        assert!(poll.reading("offline").is_empty());
    }
    // The link drops too.
    poll.tailnet.says[0].2 = None;
    poll.reading("offline");
    assert_eq!(sides(poll.reading("offline")), devbox(Side::Offline));
    // Now and then it answers, as the daemon's own attempts find. It isn't back
    // until Tailscale says so, or each answer would log a return and a loss.
    for answered in [true, true, true, false, false, false] {
        poll.tailnet.says[0].2 = answered.then(|| poll.tailnet.now());
        assert!(poll.reading("offline").is_empty());
    }
}

#[test]
fn what_was_already_so_is_no_news() {
    let mut poll = watching("offline");
    assert!(poll.pass(120).is_empty(), "it was offline before anyone looked");
    poll.reading("online");
    assert_eq!(sides(poll.reading("online")), devbox(Side::Online));

    // Another machine under the same name, and one nobody uses any more.
    let online = poll.tailnet.read();
    let mut other = serde_json::to_value(&online).unwrap();
    other["hosts"]["devbox"]["peer"] = "n-other".into();
    other["hosts"]["devbox"]["tailscale"] = "offline".into();
    for minute in 1..4 {
        other["checked_at"] = json!(online.checked_at + chrono::TimeDelta::minutes(minute));
        assert!(poll.machines.observe(&serde_json::from_value(other.clone()).unwrap()).is_empty());
    }
    other["checked_at"] = json!(online.checked_at + chrono::TimeDelta::minutes(5));
    other["hosts"] = json!({});
    poll.machines.observe(&serde_json::from_value(other).unwrap());
    assert!(poll.machines.hosts.is_empty());
}

#[test]
fn a_machine_lost_between_daemons_is_news() {
    let mut first = watching("online");
    first.pass(30);
    let left = first.tailnet;
    left.clock.0.advance(Duration::from_secs(600));
    let mut second = Poll::new(left.clock.clone(), left);
    assert!(second.reading("offline").is_empty());
    assert_eq!(sides(second.reading("offline")), devbox(Side::Offline));
    // A third finds nothing new.
    let mut third = Poll::new(second.clock.clone(), second.tailnet);
    assert!(third.pass(120).is_empty());
}

#[test]
fn one_reading_counts_once() {
    let mut poll = watching("online");
    poll.reading("online");
    poll.tailnet.says[0].1 = "offline";
    let file = poll.tailnet.read();
    // Such as when an app's picker refreshed it, and this thread read that.
    for _ in 0..3 {
        assert!(poll.machines.observe(&file).is_empty());
    }
}

// --- With the real files ----------------------------------------------------

// They run `CountingTailscale`, a `#!/bin/sh` stub, which Windows can't start.
#[cfg(unix)]
mod real_files {
    use std::path::PathBuf;
    use std::sync::MutexGuard;

    use shelbi_core::{Column, Issue};
    use shelbi_state::test_support::CountingTailscale;

    use super::*;
    use crate::commands::test_support::ENV_LOCK;


    /// A Shelbi home of its own, with a `tailscale` that counts its runs.
    struct Home {
        dir: PathBuf,
        tailscale: CountingTailscale,
        _tmp: tempfile::TempDir,
        _lock: MutexGuard<'static, ()>,
    }

    impl Home {
        fn new() -> Home {
            let lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().to_path_buf();
            std::env::remove_var("SHELBI_ROOT");
            std::env::set_var("SHELBI_HOME", &dir);
            std::fs::create_dir_all(shelbi_state::projects_dir().unwrap()).unwrap();
            Home { tailscale: CountingTailscale::install(&dir, true), dir, _tmp: tmp, _lock: lock }
        }

        /// `id` reaches 100.64.0.3, the fixture's devbox, as `machine`.
        fn project(&self, id: &str, machine: &str) {
            let yaml = format!(
                "name: {id}\nrepo: /tmp/{id}\ndefault_branch: main\norchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - {{ name: local, kind: local, work_dir: /tmp/{id} }}\n  \
                 - {{ name: {machine}, kind: ssh, host: 100.64.0.3, work_dir: /tmp/{id} }}\n\
                 workspaces:\n  - {{ name: here, machine: local, runner: claude }}\n  \
                 - {{ name: one, machine: {machine}, runner: claude }}\n  \
                 - {{ name: two, machine: {machine}, runner: claude }}\n"
            );
            std::fs::write(shelbi_state::projects_dir().unwrap().join(format!("{id}.yaml")), yaml).unwrap();
        }

        fn runs(&self) -> usize {
            self.tailscale.runs().len()
        }

        fn has_file(&self) -> bool {
            self.dir.join("tailnet.json").exists()
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            std::env::remove_var("SHELBI_HOME");
        }
    }

    #[test]
    fn turning_it_off_deletes_the_file() {
        let home = Home::new();
        let clock = ByHand(Arc::new(ManualClock::new()));
        let mut poll = Poll::new(clock.clone(), Live::default());
        let mut pass = |secs: u64| {
            for _ in 0..secs {
                poll.tick();
                clock.0.advance(TICK);
            }
        };
        pass(60);
        assert!(home.runs() == 0 && !home.has_file(), "no remotes, so nothing runs");

        home.project("demo", "devbox");
        pass(21);
        assert!(home.runs() == 1 && home.has_file());

        home.tailscale.set(false);
        pass(1);
        assert!(!home.has_file(), "within a tick, not when the next poll is due");
        pass(600);
        assert_eq!(home.runs(), 1, "off is off");

        home.tailscale.set(true);
        pass(1);
        assert!(home.runs() == 2 && home.has_file(), "and on again at once");
    }

    #[test]
    fn each_project_is_told_under_its_own_name() {
        let home = Home::new();
        home.project("busy", "devbox");
        home.project("quiet", "big-box");
        home.project("elsewhere", "other");
        let path = shelbi_state::projects_dir().unwrap().join("elsewhere.yaml");
        let yaml = std::fs::read_to_string(&path).unwrap().replace("100.64.0.3", "100.64.0.9");
        std::fs::write(path, yaml).unwrap();
        let issue = |id: &str, column: Column, workspace: &str| {
            let issue = Issue {
                id: id.into(),
                title: id.into(),
                column,
                priority: 0,
                assigned_to: Some(workspace.into()),
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                params: BTreeMap::new(),
            };
            shelbi_state::save_task("busy", &issue, "").unwrap();
        };
        issue("a", Column::in_progress(), "one");
        issue("b", Column::review(), "two");
        issue("c", Column::in_progress(), "here");

        let last_seen = Some("2026-12-15T14:50:00Z".parse().unwrap());
        record(&Change { host: "100.64.0.3".into(), side: Side::Offline, last_seen });
        record(&Change { host: "100.64.0.3".into(), side: Side::Online, last_seen: None });
        let log = std::fs::read_to_string(home.dir.join("events.log")).unwrap();
        let lines: Vec<_> = log.lines().filter_map(|l| Some(l.split_once(' ')?.1)).filter(|l| l.contains("machine=")).collect();
        let seen = "state=offline source=tailscale last_seen=2026-12-15T14:50:00Z workspaces=2";
        assert_eq!(
            lines,
            [
                format!("project=busy machine=devbox {seen} active=1"),
                format!("project=quiet machine=big-box {seen} active=0"),
                "project=busy machine=devbox state=online source=tailscale".into(),
                "project=quiet machine=big-box state=online source=tailscale".into(),
            ]
        );
    }
}
