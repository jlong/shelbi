use std::path::PathBuf;
use std::sync::MutexGuard;

use shelbi_orchestrator::tailscale_ssh::Busy;
use shelbi_state::tailnet::ssh::{Approval, ApprovalLink, Connection};
use shelbi_state::test_support::write_tailscale_ssh;

use super::*;
use crate::commands::test_support::ENV_LOCK;

/// A Shelbi home where Tailscale SSH is on and `devbox`, which project `api`
/// uses, offers it.
struct Home {
    dir: PathBuf,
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
        let projects = shelbi_state::projects_dir().unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        let yaml = "name: api\nrepo: /tmp/api\ndefault_branch: main\norchestrator:\n  runner: claude\n\
                    agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                    machines:\n  - { name: Build server, kind: ssh, host: devbox, work_dir: /tmp/api }\n\
                    workspaces:\n  - { name: one, machine: Build server, runner: claude }\n";
        std::fs::write(projects.join("api.yaml"), yaml).unwrap();
        std::fs::write(dir.join("config.yaml"), "tailscale:\n  ssh: true\n").unwrap();
        write_tailscale_ssh(&dir, "devbox", true);
        Home { dir, _tmp: tmp, _lock: lock }
    }

    /// What `events.log` says, without the times, since the last call.
    fn events(&self) -> Vec<String> {
        let path = shelbi_state::events_log_path().unwrap();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(path);
        text.lines().map(|l| l.split_once(' ').unwrap().1.to_string()).collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        std::env::remove_var("SHELBI_HOME");
    }
}

/// Connections whose machines settle as `answers` says, one after the other.
fn answering(answers: Vec<Result<Settled>>) -> (Connections, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (seen, answers) = (asked.clone(), Mutex::new(answers.into_iter()));
    let settle = move |host: &str| {
        seen.lock().unwrap().push(host.to_string());
        answers.lock().unwrap().next().expect("another answer")
    };
    (Connections::over(Arc::new(settle)), asked)
}

impl Connections {
    /// Tick at `now` and wait for what that started.
    fn tick_and_wait(&mut self, now: Instant) {
        self.tick(now);
        while self.due.lock().unwrap().values().any(Option::is_none) {
            thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn a_machine_is_looked_at_until_its_workers_finish() {
    let _home = Home::new();
    let waiting = || Ok(Settled::Waiting(Busy::Starting { workspace: "one".into() }));
    let (mut connections, asked) = answering(vec![waiting(), waiting(), Ok(Settled::Switched)]);
    let start = Instant::now();
    let asked = || asked.lock().unwrap().len();
    connections.tick_and_wait(start);
    connections.tick_and_wait(start + Duration::from_secs(1));
    assert_eq!(asked(), 1, "not every second");
    connections.tick_and_wait(Instant::now() + RETRY);
    connections.tick_and_wait(Instant::now() + RETRY);
    assert_eq!(asked(), 3);
    // Once it is the way it should be, nothing is started for it.
    let over = Connection::Tailscale { host_name: "100.64.0.3".into() };
    ssh::set_connection("devbox", &over, false).unwrap();
    connections.tick_and_wait(Instant::now() + FAILED_RETRY);
    assert_eq!(asked(), 3);
    assert!(connections.due.lock().unwrap().is_empty());
}

#[test]
fn one_machine_is_never_settled_twice_at_once() {
    let _home = Home::new();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let (gate, count) = (Mutex::new(gate), Arc::new(Mutex::new(0)));
    let counted = count.clone();
    let mut connections = Connections::over(Arc::new(move |_| {
        *counted.lock().unwrap() += 1;
        let _ = gate.lock().unwrap().recv();
        Ok(Settled::Switched)
    }));
    let later = Instant::now() + Duration::from_secs(600);
    connections.tick(later);
    connections.tick(later + Duration::from_secs(600));
    go.send(()).unwrap();
    connections.tick_and_wait(Instant::now());
    assert_eq!(*count.lock().unwrap(), 1);
}

#[test]
fn workers_that_were_cut_off_are_told_once() {
    let home = Home::new();
    let waiting = Ok(Settled::Waiting(Busy::Unknown));
    let (mut connections, _) = answering(vec![Ok(Settled::CutOff), waiting]);
    connections.tick_and_wait(Instant::now());
    connections.tick_and_wait(Instant::now() + RETRY);
    assert_eq!(
        home.events(),
        ["project=api machine=\"Build server\" state=cut-off source=tailscale workspaces=1 active=0 \
          note=\"Workers there can't report back. Restart them when you can.\""]
    );
}

#[test]
fn an_approval_is_told_once_however_often_its_link_changes() {
    let home = Home::new();
    ssh::set_connection("devbox", &Connection::Tailscale { host_name: "100.64.0.3".into() }, false).unwrap();
    let link = |n: u32| ApprovalLink::read(&format!("https://login.tailscale.com/a/{n}")).unwrap();
    let asks = |n| ssh::set_approval("devbox", Some(Approval::now(&link(n), std::process::id())));
    let (mut connections, _) = answering(Vec::new());
    connections.tick_and_wait(Instant::now());
    assert!(home.events().is_empty());

    let told = |n| {
        let link = link(n);
        format!("project=api machine=\"Build server\" state=needs-approval source=tailscale workspaces=1 active=0 link=\"{link}\"")
    };
    asks(1);
    connections.tick_and_wait(Instant::now());
    assert_eq!(home.events(), [told(1)]);
    // Nobody came, and it asked again.
    asks(2);
    connections.tick_and_wait(Instant::now());
    // Nor does the next daemon repeat it.
    let (mut next, _) = answering(Vec::new());
    next.tick_and_wait(Instant::now());
    assert!(home.events().is_empty());

    // Signed in, and 12 hours later it's asked for again.
    ssh::set_approval("devbox", None);
    connections.tick_and_wait(Instant::now());
    asks(3);
    connections.tick_and_wait(Instant::now());
    assert_eq!(home.events(), [told(3)]);
}

#[test]
fn someone_without_tailscale_has_nothing_to_settle() {
    let home = Home::new();
    std::fs::remove_file(home.dir.join("tailnet.json")).unwrap();
    let (mut connections, asked) = answering(Vec::new());
    connections.tick_and_wait(Instant::now());
    assert!(asked.lock().unwrap().is_empty());
    assert!(home.events().is_empty() && !home.dir.join("tailscale-ssh.json").exists());
}
