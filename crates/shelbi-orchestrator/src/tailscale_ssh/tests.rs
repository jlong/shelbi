use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use shelbi_client::RelayChannel;
use shelbi_core::Column;
use shelbi_session::meta::Meta;
use shelbi_session::SpawnSpec;
use shelbi_ssh::failure::{classify_failure, ConnectionFailure};
use shelbi_state::test_support::write_tailscale_ssh;
use shelbi_state::{IssueFields, NewIssue};

use super::*;
use crate::remote_session::{set_test_seam, RelayHandle, RemoteSsh};

/// What `devbox` goes to: its name resolves nowhere, so it's the address.
fn tailscale() -> Connection {
    Connection::Tailscale { host_name: "100.64.0.3".into() }
}

/// Projects `s` and `t`, each with a workspace on the machine `devbox` (`delta`
/// and `echo`) and one on this computer (`local`), and an issue in todo.
struct Fixture {
    home: PathBuf,
    _home: crate::test_lock::IsolatedHome,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        set_test_seam(None);
    }
}

impl Fixture {
    fn new() -> Fixture {
        let isolated = crate::test_lock::isolated_home();
        let home = PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
        let projects = shelbi_state::projects_dir().unwrap();
        std::fs::create_dir_all(&projects).unwrap();
        for (project, workspace, issue) in [("s", "delta", "fix-login"), ("t", "echo", "add-docs")] {
            let yaml = format!(
                "name: {project}\nrepo: /nowhere\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - {{ name: hub, kind: local, work_dir: /nowhere }}\n\
                 \x20 - {{ name: far-{project}, kind: ssh, host: devbox, work_dir: /nowhere }}\n\
                 workspaces:\n  - {{ name: {workspace}, machine: far-{project}, runner: claude }}\n\
                 \x20 - {{ name: local, machine: hub, runner: claude }}\n",
            );
            std::fs::write(projects.join(format!("{project}.yaml")), yaml).unwrap();
            shelbi_state::scaffold_project_statuses(project).unwrap();
            shelbi_state::scaffold_project_workflow(project).unwrap();
            let store = shelbi_state::issue_store_for(project).unwrap();
            store.add(NewIssue::new(issue, "T", Column::todo(), "")).unwrap();
            let assigned = IssueFields { assigned_to: Some(Some(workspace.into())), ..Default::default() };
            store.set_fields(issue, assigned).unwrap();
        }
        write_tailscale_ssh(&home, "devbox", true);
        Fixture { home, _home: isolated }
    }

    /// The global switch.
    fn tailscale_ssh(&self, on: bool) {
        std::fs::write(self.home.join("config.yaml"), format!("tailscale:\n  ssh: {on}\n")).unwrap();
    }

    fn offers(&self, offers: bool) {
        write_tailscale_ssh(&self.home, "devbox", offers);
    }

    fn move_issue(&self, project: &str, issue: &str, to: Column) {
        let project = shelbi_state::load_project(project).unwrap();
        shelbi_state::issue_store_for_project(&project).unwrap().move_status(issue, &to, "test").unwrap();
    }
}

/// The shared connection to `devbox`, for a test to drop.
#[derive(Default)]
struct Fake {
    no_daemon: bool,
    open: AtomicBool,
    reopens: AtomicBool,
    tried: AtomicUsize,
    replaced: Mutex<Vec<(Connection, Connection)>>,
    /// The new connection has the reverse forward where the old one had it.
    still_reports: AtomicBool,
}

impl Fake {
    fn open() -> Fake {
        Fake { open: AtomicBool::new(true), reopens: AtomicBool::new(true), ..Fake::default() }
    }

    /// The connections that were closed, and what was opened instead.
    fn replaced(&self) -> Vec<(Connection, Connection)> {
        std::mem::take(&mut self.replaced.lock().unwrap())
    }
}

impl Over for Fake {
    fn has_daemon(&self) -> bool {
        !self.no_daemon
    }

    fn is_open(&self, _: &str) -> bool {
        self.open.load(Ordering::SeqCst)
    }

    fn reopens(&self, _: &str) -> bool {
        self.tried.fetch_add(1, Ordering::SeqCst);
        self.reopens.load(Ordering::SeqCst)
    }

    fn replaced(&self, host: &str, before: &Connection) -> bool {
        self.replaced.lock().unwrap().push((before.clone(), ssh::in_force(host)));
        self.still_reports.load(Ordering::SeqCst)
    }
}

/// `devbox` with these sessions, the way its `shelbi relay` lists them.
struct Sessions {
    root: tempfile::TempDir,
    _live: Vec<shelbi_session::lock::SessionLock>,
}

impl Sessions {
    fn install(names: &[(&str, Option<&str>)]) -> Arc<Sessions> {
        let root = tempfile::tempdir().unwrap();
        let live = names.iter().enumerate().map(|(n, (name, task))| {
            let dir = root.path().join(format!("s{n}"));
            std::fs::create_dir_all(&dir).unwrap();
            let meta = Meta {
                pane: None,
                id: format!("s{n}"),
                name: name.to_string(),
                argv: vec!["claude".into()],
                cwd: dir.clone(),
                task: task.map(Into::into),
                launched_at: "2026-12-15T00:00:00Z".into(),
                protocol_version: shelbi_proto::PROTOCOL_VERSION,
                pid: 0,
            };
            std::fs::write(dir.join("meta.json"), meta.to_json().unwrap()).unwrap();
            shelbi_session::lock::SessionLock::acquire(&dir.join("lock")).unwrap()
        });
        let live = live.collect();
        let sessions = Arc::new(Sessions { root, _live: live });
        set_test_seam(Some(sessions.clone()));
        sessions
    }
}

impl RemoteSsh for Sessions {
    fn launch(&self, _: &Host, _: &str, _: &SpawnSpec) -> Result<()> {
        Err(Error::Other("no launches here".into()))
    }

    fn open_relay(&self, _: &Host, _: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
        let root = self.root.path().to_path_buf();
        let (hub, relay) = shelbi_core::platform::ipc::UnixStream::pair().map_err(Error::Io)?;
        let relay_read = relay.try_clone().map_err(Error::Io)?;
        let server = std::thread::spawn(move || {
            let _ = shelbi_client::serve_relay(Box::new(relay_read), Box::new(relay), &root);
        });
        let channel = RelayChannel::new(Box::new(hub.try_clone().map_err(Error::Io)?), Box::new(hub))
            .map_err(|e| Error::Other(e.to_string()))?;
        Ok(RelayHandle::new(channel, Box::new(server)))
    }
}

/// A `devbox` that doesn't answer.
struct Gone;

impl RemoteSsh for Gone {
    fn launch(&self, _: &Host, _: &str, _: &SpawnSpec) -> Result<()> {
        Err(Error::Other("no launches here".into()))
    }

    fn open_relay(&self, _: &Host, _: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
        Err(classify_failure(Some(255), "ssh: connect to host devbox port 22: Operation timed out"))
    }
}

fn busy(reach: Reach) -> Option<Busy> {
    hold("devbox", reach, true).unwrap().err()
}

fn working(task: &str, workspace: &str) -> Busy {
    Busy::Working { task: Some(task.into()), workspace: workspace.into() }
}

#[test]
fn a_busy_machine_keeps_its_connection() {
    let fixture = Fixture::new();
    let over = Fake::open();
    fixture.move_issue("s", "fix-login", Column::in_progress());

    // Its own choice is refused, whichever way, and nothing is saved.
    let refused = |choice| choose_over(&over, "devbox", "devbox", choice).unwrap_err().to_string();
    assert_eq!(refused(Some(Use::On)), "fix-login is running on devbox (delta). Turn this on when it's done.");
    assert_eq!(refused(Some(Use::Off)), "fix-login is running on devbox (delta). Turn this off when it's done.");
    assert_eq!(ssh::choice("devbox"), None);

    // The global switch is saved, and the machine waits for its worker, also
    // when that is another project's.
    fixture.tailscale_ssh(true);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Waiting(working("fix-login", "delta")));
    fixture.move_issue("t", "add-docs", Column::in_progress());
    fixture.move_issue("s", "fix-login", Column::done());
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Waiting(working("add-docs", "echo")));
    assert!(over.replaced().is_empty());
    assert_eq!(ssh::in_force("devbox"), Connection::Plain);

    // Then it switches, once.
    fixture.move_issue("t", "add-docs", Column::done());
    assert_eq!(ssh::unsettled(), ["devbox"]);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Switched);
    assert_eq!(over.replaced(), [(Connection::Plain, tailscale())], "the old one is closed, the new one opened");
    assert!(ssh::unsettled().is_empty());
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::AsItWas);
    assert!(over.replaced().is_empty());

    // Off again, with a worker: the same.
    fixture.move_issue("t", "add-docs", Column::in_progress());
    fixture.tailscale_ssh(false);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Waiting(working("add-docs", "echo")));
    assert_eq!(ssh::in_force("devbox"), tailscale());
    fixture.move_issue("t", "add-docs", Column::done());
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Switched);
    assert_eq!(over.replaced(), [(tailscale(), Connection::Plain)]);
}

#[test]
fn a_peer_that_stops_offering_uses_plain_ssh() {
    let fixture = Fixture::new();
    let over = Fake::open();
    fixture.tailscale_ssh(true);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Switched);
    over.replaced();

    // With no worker it goes back at once.
    fixture.offers(false);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Switched);
    assert_eq!(over.replaced(), [(tailscale(), Connection::Plain)]);
    assert!(!ssh::machines().get("devbox").is_some_and(|m| m.cut_off));

    // With one, a connection that works is left alone, and so is one that can
    // be opened again as it was.
    fixture.offers(true);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Switched);
    over.replaced();
    fixture.move_issue("s", "fix-login", Column::in_progress());
    fixture.offers(false);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Waiting(working("fix-login", "delta")));
    assert_eq!(over.tried.load(Ordering::SeqCst), 0);
    over.open.store(false, Ordering::SeqCst);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Waiting(working("fix-login", "delta")));
    assert_eq!((over.tried.load(Ordering::SeqCst), ssh::in_force("devbox")), (1, tailscale()));
    assert!(over.replaced().is_empty());

    // One that can't is replaced, rather than lose the machine.
    over.reopens.store(false, Ordering::SeqCst);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::CutOff);
    assert_eq!(over.replaced(), [(tailscale(), Connection::Plain)]);
    let is_cut_off = || ssh::machines().get("devbox").is_some_and(|m| m.cut_off);
    assert!(is_cut_off());
    let notice = || crate::machines_model::read_machines_model("s").unwrap().machines[1].notice.clone();
    assert_eq!(notice().as_deref(), Some(shelbi_app::view::CUT_OFF_NOTICE));
    // Said once, and for as long as the worker is there.
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Waiting(working("fix-login", "delta")));
    assert!(is_cut_off() && over.replaced().is_empty());
    fixture.move_issue("s", "fix-login", Column::done());
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::AsItWas);
    assert!(!is_cut_off());
    assert_eq!(notice(), None);

    let link = &ssh::ApprovalLink::read("https://login.tailscale.com/a/123").unwrap();
    ssh::set_approval("devbox", Some(ssh::Approval::now(link, std::process::id())));
    assert_eq!(notice().unwrap(), format!("Needs approval. Approve the sign-in on Tailscale: {link}"));
}

/// A terminal with only remote projects has no daemon to do this for it.
#[test]
fn a_terminal_signs_in_the_way_the_settings_say() {
    let fixture = Fixture::new();
    let asked = AtomicUsize::new(0);
    let refresh = || {
        asked.fetch_add(1, Ordering::SeqCst);
        Ok(Refresh::Off)
    };
    let alone = Fake { no_daemon: true, ..Fake::open() };

    // Someone who doesn't use Tailscale SSH: nothing is even asked.
    settle_first(&alone, refresh, "devbox");
    assert_eq!((asked.load(Ordering::SeqCst), ssh::in_force("devbox")), (0, Connection::Plain));

    fixture.tailscale_ssh(true);
    settle_first(&Fake::open(), refresh, "devbox");
    assert_eq!((asked.load(Ordering::SeqCst), ssh::in_force("devbox")), (0, Connection::Plain), "the daemon's to do");
    settle_first(&alone, refresh, "devbox");
    assert_eq!((asked.load(Ordering::SeqCst), ssh::in_force("devbox")), (1, tailscale()));
    // And back, when the machine no longer offers it.
    fixture.offers(false);
    settle_first(&alone, refresh, "devbox");
    assert_eq!(ssh::in_force("devbox"), Connection::Plain);
}

/// Nobody is told to restart a worker that still reports.
#[test]
fn a_worker_that_still_reports_isnt_cut_off() {
    let fixture = Fixture::new();
    let over = Fake::open();
    fixture.tailscale_ssh(true);
    settle_over(&over, "devbox").unwrap();
    fixture.move_issue("s", "fix-login", Column::in_progress());
    fixture.offers(false);
    over.open.store(false, Ordering::SeqCst);
    over.reopens.store(false, Ordering::SeqCst);
    over.still_reports.store(true, Ordering::SeqCst);
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Switched);
    assert_eq!(ssh::in_force("devbox"), Connection::Plain);
    assert!(!ssh::machines()["devbox"].cut_off);
}

#[test]
fn the_ssh_choice_is_shared_across_projects() {
    let fixture = Fixture::new();
    let over = Fake::open();
    // Chosen from `s`, where the machine is called `far-s`.
    choose_over(&over, "devbox", "far-s", Some(Use::On)).unwrap();
    assert!(over.replaced().is_empty(), "that's the daemon's to do");
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Switched);
    assert_eq!(over.replaced(), [(Connection::Plain, tailscale())]);
    for id in ["s", "t"] {
        let project = shelbi_state::load_project(id).unwrap();
        let Host::Ssh { host } = project.machines[1].host() else { panic!("{id}") };
        assert_eq!((ssh::choice(&host), ssh::in_force(&host)), (Some(Use::On), tailscale()), "{id}");
        let yaml = std::fs::read_to_string(shelbi_state::projects_dir().unwrap().join(format!("{id}.yaml"))).unwrap();
        assert!(!yaml.contains("tailscale"), "no project says so");
    }
    // The choice wins over the global switch.
    fixture.tailscale_ssh(false);
    assert!(ssh::unsettled().is_empty());
}

#[test]
fn without_a_daemon_a_choice_counts_at_once() {
    let fixture = Fixture::new();
    let over = Fake { no_daemon: true, ..Fake::open() };
    // Left in progress when its project was closed: nothing runs.
    fixture.move_issue("s", "fix-login", Column::in_progress());
    choose_over(&over, "devbox", "devbox", Some(Use::On)).unwrap();
    assert_eq!(over.replaced(), [(Connection::Plain, tailscale())]);
    choose_over(&over, "devbox", "devbox", Some(Use::Off)).unwrap();
    assert_eq!(over.replaced(), [(tailscale(), Connection::Plain)]);
    // A project that is opening starts its workers again, and those count.
    let _opening = shelbi_state::lock_workspace("s", "delta").unwrap();
    assert!(choose_over(&over, "devbox", "devbox", None).is_err());
}

#[test]
fn a_dispatch_and_a_change_never_overlap() {
    let fixture = Fixture::new();
    fixture.tailscale_ssh(true);
    let over = Fake::open();

    // A dispatch was first: the change stands back, and doesn't wait.
    let dispatch = shelbi_state::lock_workspace("t", "echo").unwrap();
    let starting = Busy::Starting { workspace: "echo".into() };
    assert_eq!(settle_over(&over, "devbox").unwrap(), Settled::Waiting(starting.clone()));
    let refused = choose_over(&over, "devbox", "devbox", Some(Use::On)).unwrap_err().to_string();
    assert_eq!(refused, "echo is starting on devbox. Turn this on when it's done.");
    assert!(over.replaced().is_empty());
    // What it gave up holds nobody else up.
    assert!(shelbi_state::try_lock_workspace("s", "delta").unwrap().is_some());
    drop(dispatch);

    // The change was first: a dispatch waits until the new connection is there.
    struct Slow(Arc<AtomicBool>, Mutex<Option<std::thread::JoinHandle<bool>>>);
    impl Over for Slow {
        fn has_daemon(&self) -> bool {
            true
        }
        fn is_open(&self, _: &str) -> bool {
            true
        }
        fn reopens(&self, _: &str) -> bool {
            true
        }
        fn replaced(&self, _: &str, _: &Connection) -> bool {
            assert!(shelbi_state::try_lock_workspace("s", "delta").unwrap().is_none());
            let done = self.0.clone();
            *self.1.lock().unwrap() = Some(std::thread::spawn(move || {
                let _dispatch = shelbi_state::lock_workspace("s", "delta").unwrap();
                done.load(Ordering::SeqCst)
            }));
            std::thread::sleep(Duration::from_millis(100));
            self.0.store(true, Ordering::SeqCst);
            false
        }
    }
    let slow = Slow(Arc::default(), Mutex::default());
    assert_eq!(settle_over(&slow, "devbox").unwrap(), Settled::Switched);
    let dispatch = slow.1.lock().unwrap().take().unwrap();
    assert!(dispatch.join().unwrap(), "it went ahead with the connection still changing");
    // A workspace on this computer has nothing to do with it.
    let _local = shelbi_state::lock_workspace("s", "local").unwrap();
    assert!(busy(Reach::ThisHub).is_none());
}

#[test]
fn a_worker_that_another_hub_started_counts_for_the_machines_own_switch() {
    let _fixture = Fixture::new();
    // Nothing that is a worker: an orchestrator, a viewer beside one, a job.
    let others = [("s/orch", None), ("x/ws/kilo/diff", Some("a")), ("x/job/j1", None)];
    let _sessions = Sessions::install(&others);
    assert_eq!(busy(Reach::Everyone), None);

    let host = Host::Ssh { host: "devbox".into() };
    for (session, task, expected) in [
        ("x/ws/kilo", Some("their-issue"), "their-issue is running on devbox (kilo)"),
        ("x/review/review/agent", None, "A worker is running on devbox (review)"),
    ] {
        remote_session::drop_relay(&host);
        let _sessions = Sessions::install(&[&others[..], &[(session, task)]].concat());
        let busy = busy(Reach::Everyone).unwrap();
        assert_eq!(busy.sentence("devbox"), expected);
        // How this hub connects is none of their business.
        assert_eq!(self::busy(Reach::ThisHub), None);
    }

    // Who can't be asked may have one.
    remote_session::drop_relay(&host);
    set_test_seam(Some(Arc::new(Gone)));
    assert_eq!(
        busy(Reach::Everyone).unwrap().refusal("devbox", "Turn this on"),
        "Shelbi can't tell whether a worker is running on devbox. Turn this on once it's connected."
    );
    assert_eq!(busy(Reach::ThisHub), None);
}
