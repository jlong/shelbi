//! A fake far host for the remote window's tests (remote-window P6): a
//! fixture project in a temp Shelbi home, read by the far side's real query
//! handler (`shelbi_orchestrator::source::QueryAnswers`) across an in-process
//! relay (`serve_relay_with` over a socket pair, no `ssh`), plus a fake far
//! daemon on the relay's `control.sock` and a fake far hub on its `hub.sock`.
//!
//! The far daemon answers the hello with this build's version, takes
//! subscriptions, and applies an issue move to the far board index as the
//! real daemon would (the store write, then a `Changed` note to every
//! subscriber), recording each mutation it saw. A project-state write it
//! makes with the real daemon's own function
//! (`shelbi_orchestrator::state_write::apply`) and records too. A config save
//! it writes with the real `config_write::apply` (so a changed file is
//! refused as the real one refuses it); an app request it answers with the
//! real `shelbi_orchestrator::far::answer_with` over recording fakes (no SSH,
//! no session spawned). The relay's `drop` saves under the fixture's
//! directory. Nothing reaches the real
//! `~/.shelbi`, the real hub or a network; both "sides" share the temp home,
//! as one process.
//!
//! Split panes (`sp-desktop-restore`): the relay serves the `pane` service
//! with a fake far side ([`FarPanes`]): its load menu is canned, and an
//! ensure runs a real session host in-process (`cat`, under the shared
//! home's sessions), which the desktop attaches to through the relay's
//! `session` service as it would a far one. [`FarHost::older`] is a far
//! Shelbi from before panes (no `pane` service). The sessions it started
//! end with the fixture.
//!
//! A machine of the far project that only the far host reaches is
//! [`FarHost::other_machine`]: a stand-in for the far side's SSH to it.
//!
//! More than one far host (the machine registry's tests): [`FarHost::another`]
//! is a second host with its own relay, far daemon and hub, sharing the first
//! one's temp home and connector. Each host's link opens a fresh in-process
//! relay on every reconnect, and [`FarHost::drop_link`] /
//! [`FarHost::restore_link`] take the host off the network and back.

use std::io::{BufRead, BufReader, Read, Write};
use shelbi_core::platform::ipc::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_app::launch::link::HostLink;
use shelbi_app::launch::remote::{RemoteError, RemoteSession};
use shelbi_app::launch::{FakeRemote, RemoteConnector, RemoteListing};
use shelbi_app::panes::remote::FarPlace;
use shelbi_app::panes::{PaneId, PaneLaunch};
use shelbi_app::settings::agents::fixture::Home;
use shelbi_app::source::remote::{ChannelLink, RelayLink};
use shelbi_client::{ClientError, QueryStream, RelayChannel, RelayServices, RelayStream};
use shelbi_core::{Column, Issue};
use shelbi_proto::{RelayService, RelaySession};
use shelbi_proto::control::{
    self, ChangeNote, ClientMsg, MutationError, MutationKind, ServerMsg, StateWrite, CONTROL_PROTOCOL_VERSION,
};
use shelbi_state::IssueFile;

/// The far project.
pub const PROJECT: &str = "far";
/// The far host, as typed.
pub const HOST: &str = "devbox";
/// The far user.
pub const USER: &str = "jlong";

/// One mutation the fake far daemon took: the issue and what it was asked.
pub type Taken = (String, MutationKind);

/// The app requests the fake far daemon answered, and the editor sessions
/// it was asked to spawn (name, directory, command).
#[derive(Default)]
pub struct FarAsked {
    pub requests: Vec<shelbi_app::far::Request>,
    pub editors: Vec<(String, PathBuf, Vec<String>)>,
    /// The projects the far daemon was asked to quit, in order.
    pub quits: Vec<String>,
    /// A far Shelbi from before it could send files.
    pub no_files: bool,
    /// Its connection goes as it's asked for a file.
    pub cut_files: bool,
    /// The folder the far project's docs are in.
    pub docs: Option<PathBuf>,
}

impl FarAsked {
    /// The pieces of files asked for, in order.
    pub fn files(&self) -> Vec<shelbi_app::far_files::FileRequest> {
        let file = |r: &shelbi_app::far::Request| match r {
            shelbi_app::far::Request::File(file) => Some(file.clone()),
            _ => None,
        };
        self.requests.iter().filter_map(file).collect()
    }
}

pub struct FarHost {
    _home: Rc<Home>,
    /// The host, as typed.
    pub host: String,
    /// Its project.
    pub project: String,
    dir: PathBuf,
    /// The mutations the far daemon took, in order.
    pub taken: Arc<Mutex<Vec<Taken>>>,
    /// The project-state writes the far daemon made, in order.
    pub writes: Arc<Mutex<Vec<StateWrite>>>,
    /// The far daemon's change subscribers (for a pushed `Changed`).
    subscribers: Arc<Mutex<Vec<UnixStream>>>,
    /// The app requests the far daemon answered.
    pub asked: Arc<Mutex<FarAsked>>,
    /// The host's link, already up, over the in-process relay.
    pub link: Arc<HostLink>,
    pub remote: Arc<FakeRemote>,
    /// Whether the host answers: while it doesn't, the link opens no channel.
    reachable: Arc<AtomicBool>,
    /// The channel the link has now (its liveness), for [`Self::drop_link`].
    current: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    /// The near end of the channel the link has now, for [`Self::cut_link`].
    socket: Arc<Mutex<Option<UnixStream>>>,
    /// The far panes (`None`: an older far Shelbi, with no `pane` service).
    pub panes: Option<Arc<FarPanes>>,
    sims: FarSims,
    /// How many times its relay was asked about simulators, or for one.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub sims_asked: Arc<AtomicUsize>,
}

/// What the far relay's `simulator` service is.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))] // The tests with simulators are Unix's.
pub enum FarSims {
    /// None: the host runs no simulators.
    None,
    /// The real one (`shelbi_orchestrator::sim_far`), over the shared home's
    /// store. The simulators in it are the test's.
    Real,
    /// A relay from before the service, which nobody may ask for it.
    Older,
}

/// The fake far side of the relay's `pane` service. See the module docs.
#[derive(Default)]
pub struct FarPanes {
    /// Each session an ensure started: its name and socket.
    pub started: Mutex<Vec<(String, PathBuf)>>,
    /// Each place a shell asked for, with its project (empty for none).
    pub placed: Mutex<Vec<(String, FarPlace)>>,
    /// What each started session was asked to run, and in which folder.
    pub launched: Mutex<Vec<(PaneId, PaneLaunch)>>,
    /// The far folders that are gone.
    pub gone: Mutex<Vec<PathBuf>>,
    /// A far Shelbi from before remote shells: it doesn't know a place.
    pub placeless: AtomicBool,
}

/// The far user's home folder.
pub const FAR_HOME: &str = "/home/jlong";
/// The far project's folder.
pub const FAR_CHECKOUT: &str = "/home/jlong/Workspaces/far";

/// Whether the project says its workspace `name` is on another machine.
fn elsewhere(project: &str, name: &str) -> bool {
    let project = shelbi_state::load_project(project).expect("the fixture's project");
    shelbi_app::panes::WorkspacePlace::of(&project, name).is_ok_and(|place| place.machine.is_some())
}

impl FarPanes {
    /// The relay's handler over these panes.
    fn handler(self: &Arc<Self>) -> shelbi_client::PaneHandler {
        use shelbi_app::panes::remote::{FarProbe, PaneReply, PaneRequest, PlacedShell, UNKNOWN_REQUEST};
        use shelbi_app::session::{pane_session_name, probe_pane, PaneProbe};
        let me = self.clone();
        Arc::new(move |project: &str, payload: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
            let root = shelbi_state::sessions_dir().expect("the fixture's home");
            let answer = match serde_json::from_slice::<PaneRequest>(payload) {
                Ok(PaneRequest::Menu) => PaneReply::Menu {
                    menu: far_menu(),
                    home: Some(FAR_HOME.into()),
                    checkout: (!project.is_empty()).then(|| FAR_CHECKOUT.into()),
                },
                Ok(PaneRequest::Place { .. }) if me.placeless.load(Ordering::SeqCst) => {
                    PaneReply::Failed { message: UNKNOWN_REQUEST.into() }
                }
                Ok(PaneRequest::Place { place }) => {
                    me.placed.lock().unwrap().push((project.to_string(), place.clone()));
                    let at = |label: &str, dir: String| PaneReply::Placed {
                        shell: PlacedShell { label: label.into(), dir: dir.into() },
                    };
                    match place {
                        FarPlace::Home => at("bash", FAR_HOME.into()),
                        FarPlace::Project => at("bash · Far", FAR_CHECKOUT.into()),
                        FarPlace::Workspace { name } if name == "gone" => {
                            PaneReply::Failed { message: "There's no workspace named gone.".into() }
                        }
                        FarPlace::Workspace { name } if elsewhere(project, &name) => PaneReply::Failed {
                            message: format!("{name}'s worktree is on another machine."),
                        },
                        FarPlace::Workspace { name } => {
                            at(&format!("bash · {name}"), format!("{FAR_CHECKOUT}/.shelbi/wt/{name}"))
                        }
                        FarPlace::Folder { dirs } => {
                            let gone = me.gone.lock().unwrap();
                            let dir = dirs.into_iter().find(|d| !gone.contains(d)).unwrap_or(FAR_HOME.into());
                            at("bash", dir.to_string_lossy().into_owned())
                        }
                    }
                }
                Ok(PaneRequest::Probe { id }) => PaneReply::Probed {
                    probe: FarProbe::from(probe_pane(&root, &pane_session_name(project, &id))),
                },
                Ok(PaneRequest::Ensure { id, cols, rows, launch }) => {
                    let name = pane_session_name(project, &id);
                    if matches!(probe_pane(&root, &name), PaneProbe::Live(_)) {
                        PaneReply::Ensured { name, spawned: false }
                    } else {
                        match run_session(&root, &name, cols, rows) {
                            Ok(sock) => {
                                me.started.lock().unwrap().push((name.clone(), sock));
                                me.launched.lock().unwrap().push((id, launch));
                                PaneReply::Ensured { name, spawned: true }
                            }
                            Err(message) => {
                                // Its pane's card may only say "not found".
                                eprintln!("{message}");
                                PaneReply::Failed { message }
                            }
                        }
                    }
                }
                // Another of the project's machines: the far side's real way
                // there, over the seam [`FarHost::other_machine`] sets.
                Ok(PaneRequest::On { machine, request }) => {
                    shelbi_orchestrator::machine_panes::answer(project, &machine, *request)
                }
                Ok(PaneRequest::Unknown) | Err(_) => PaneReply::Failed { message: "unknown".into() },
            };
            reply(serde_json::to_vec(&answer).unwrap());
        })
    }

    /// A shell pane the app there opened itself: its session, `cols` wide.
    pub fn open_there(&self, id: &PaneId, cols: u16) -> shelbi_client::Connection {
        let root = shelbi_state::sessions_dir().expect("the fixture's home");
        let name = shelbi_app::session::pane_session_name("", id);
        let sock = run_session(&root, &name, cols, 30).expect("the far shell");
        self.started.lock().unwrap().push((name, sock.clone()));
        shelbi_client::Connection::open(&sock, None, shelbi_proto::capability::ALL).expect("it answers").0
    }

    /// The names of the sessions started, in order.
    pub fn names(&self) -> Vec<String> {
        self.started.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
    }

    /// The names of the sessions running now, in the order they started.
    pub fn running(&self) -> Vec<String> {
        use shelbi_app::session::{probe_pane, PaneProbe};
        let root = shelbi_state::sessions_dir().expect("the fixture's home");
        self.names().into_iter().filter(|n| matches!(probe_pane(&root, n), PaneProbe::Live(_))).collect()
    }

    /// The folder each started session was asked to open in, in order.
    pub fn dirs(&self) -> Vec<PathBuf> {
        self.launched.lock().unwrap().iter().map(|(_, l)| l.dir.clone()).collect()
    }

    /// End session `name`, as its machine restarting would.
    pub fn kill(&self, name: &str) {
        let sock = self.started.lock().unwrap().iter().rev().find(|(n, _)| n == name).map(|(_, s)| s.clone());
        if let Ok((conn, _)) = shelbi_client::Connection::open(&sock.expect("started"), None, shelbi_proto::capability::ALL) {
            let _ = conn.kill(None);
        }
    }

    /// End every session started (the fixture is done with them).
    fn end_all(&self) {
        for (_, sock) in self.started.lock().unwrap().drain(..) {
            if let Ok((conn, _)) = shelbi_client::Connection::open(&sock, None, shelbi_proto::capability::ALL) {
                let _ = conn.kill(None);
            }
        }
    }
}

/// The far project's machine only its host reaches: what `ssh` from there
/// would do, in this process. It is gone when this is dropped.
pub struct OtherMachine(Arc<Other>);

struct Other {
    host: String,
    up: AtomicBool,
    /// Each session started there: its name, its command, its socket.
    started: Mutex<Vec<(String, String, PathBuf)>>,
    /// Its relay serves simulators, from the same home's store as the host's.
    sims: bool,
}

struct OtherSsh(Arc<Other>);

impl Other {
    fn reach(&self, host: &shelbi_core::Host) -> Result<(), shelbi_core::Error> {
        assert_eq!(host, &shelbi_core::Host::Ssh { host: self.host.clone() }, "only its own machine");
        match self.up.load(Ordering::SeqCst) {
            true => Ok(()),
            false => Err(shelbi_core::Error::Other(format!("ssh: connect to host {}: Network is unreachable", self.host))),
        }
    }
}

impl shelbi_orchestrator::remote_session::RemoteSsh for OtherSsh {
    fn launch(&self, host: &shelbi_core::Host, _: &str, spec: &shelbi_session::SpawnSpec) -> shelbi_core::Result<()> {
        self.0.reach(host)?;
        let root = shelbi_state::sessions_dir().expect("the fixture's home");
        let sock = run_session(&root, &spec.name, spec.cols, spec.rows).map_err(shelbi_core::Error::Other)?;
        self.0.started.lock().unwrap().push((spec.name.clone(), spec.child_argv.join(" "), sock));
        Ok(())
    }

    fn open_relay(
        &self,
        host: &shelbi_core::Host,
        _: &str,
    ) -> Result<shelbi_orchestrator::remote_session::RelayHandle, shelbi_ssh::failure::ConnectionFailure> {
        self.0.reach(host)?;
        let (near, far) = UnixStream::pair().unwrap();
        let (near_read, far_read) = (near.try_clone().unwrap(), far.try_clone().unwrap());
        let root = shelbi_state::sessions_dir().expect("the fixture's home");
        let simulator = self.0.sims.then(shelbi_orchestrator::sim_far::services);
        std::thread::spawn(move || {
            let services = RelayServices { simulator, ..RelayServices::default() };
            let _ = shelbi_client::serve_relay_with(Box::new(far_read), Box::new(far), &root, services);
        });
        let channel = RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap();
        Ok(shelbi_orchestrator::remote_session::RelayHandle::new(channel, Box::new(())))
    }
}

impl OtherMachine {
    /// It answers, or it's away: every channel to it is cut too.
    pub fn up(&self, up: bool) {
        self.0.up.store(up, Ordering::SeqCst);
        shelbi_orchestrator::remote_session::reset_relays();
    }

    /// The names of the sessions started there, in order.
    pub fn launched(&self) -> Vec<String> {
        self.0.started.lock().unwrap().iter().map(|(name, ..)| name.clone()).collect()
    }

    /// The command each was started with.
    pub fn scripts(&self) -> Vec<String> {
        self.0.started.lock().unwrap().iter().map(|(_, script, _)| script.clone()).collect()
    }

    /// How many of them still run.
    pub fn running(&self) -> usize {
        self.0.started.lock().unwrap().iter().filter(|(.., sock)| takes_connections(sock)).count()
    }
}

impl Drop for Other {
    fn drop(&mut self) {
        for (.., sock) in self.started.get_mut().unwrap().drain(..) {
            if let Ok((conn, _)) = shelbi_client::Connection::open(&sock, None, shelbi_proto::capability::ALL) {
                let _ = conn.kill(None);
            }
        }
    }
}

impl Drop for OtherMachine {
    fn drop(&mut self) {
        shelbi_orchestrator::remote_session::set_test_seam(None);
    }
}

/// The far load menu: a shell, an editor, nothing else.
fn far_menu() -> shelbi_app::panes::facts::MenuFacts {
    use shelbi_app::panes::facts::{EditorFact, MenuFacts};
    MenuFacts {
        has_project: true,
        shell: Some("bash".into()),
        editor: EditorFact {
            detail: "Vim".into(),
            available: shelbi_app::panes::launch::Availability::Ready,
        },
        runners: Vec::new(),
        agents: Vec::new(),
    }
}

/// How long a session host has to start taking connections.
const SESSION_WAIT: Duration = Duration::from_secs(30);

/// A session host for `name` in this process, running `cat`, under `root`:
/// its socket, once it takes connections. The real far side answers an
/// ensure no sooner (`PaneConnector::ensure`), and the desktop relies on it:
/// a pane whose first attach is refused shows its can't-attach card and
/// doesn't try again.
fn run_session(root: &Path, name: &str, cols: u16, rows: u16) -> Result<PathBuf, String> {
    use shelbi_session::layout::SessionPaths;
    let id = shelbi_session::layout::derive_id_now(name);
    let paths = SessionPaths::new(root, &id);
    let args = shelbi_session::RunArgs {
        colors: None,
        env: Vec::new(),
        pane: None,
        id,
        name: name.to_string(),
        cwd: std::env::temp_dir(),
        cols: cols.max(1),
        rows: rows.max(1),
        task: None,
        raw_output_log: false,
        child_argv: far_cat(),
        manage_daemon: false,
    };
    let sock = paths.sock();
    // macOS's `sun_path`: past it the session never binds, and a test only
    // sees a pane that never attaches.
    let len = sock.as_os_str().len();
    assert!(!cfg!(unix) || len < 104, "a {len} byte socket path: give the FarHost a shorter tag ({})", sock.display());
    let session = std::thread::spawn(move || shelbi_session::run(args));
    let deadline = Instant::now() + SESSION_WAIT;
    while !takes_connections(&sock) {
        if session.is_finished() {
            let why = match session.join() {
                Ok(Ok(())) => "its program ended".to_string(),
                Ok(Err(e)) => format!("{e:#}"),
                Err(_) => "it panicked".to_string(),
            };
            return Err(format!("the far session `{name}` never came up: {why}"));
        }
        if Instant::now() >= deadline {
            return Err(format!("the far session `{name}` took no connection in {SESSION_WAIT:?}"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(sock)
}

/// Whether a session listens on `sock`. The file alone doesn't say so: it
/// appears when the socket is bound, before it listens, and a connection
/// made in between is refused.
fn takes_connections(sock: &Path) -> bool {
    UnixStream::connect(sock).is_ok()
}

/// The far pane's program: `cat`. Windows has no `/bin/cat`; Git's `sh.exe`
/// puts its own `cat` on `PATH`.
fn far_cat() -> Vec<String> {
    if cfg!(windows) {
        let sh = shelbi_core::platform::posix_shell().to_string_lossy().into_owned();
        vec![sh, "-c".into(), "exec cat".into()]
    } else {
        vec!["/bin/cat".into()]
    }
}

/// An open issue on the far board.
pub fn issue(id: &str, status: &str) -> IssueFile {
    let at = chrono::DateTime::parse_from_rfc3339("2026-10-01T10:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    IssueFile {
        task: Issue {
            id: id.into(),
            title: format!("Far issue {id}"),
            column: Column::from_status_id(status),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: at,
            updated_at: at,
            params: Default::default(),
        },
        body: format!("Body of {id}"),
        tracker_assignees: Vec::new(),
        home: shelbi_state::IssueHome::Local,
    }
}

impl FarHost {
    /// The far host, its project's board holding `t-1` (To Do) and `t-2`
    /// (Backlog), its event log a few lines.
    pub fn new(tag: &str) -> FarHost {
        FarHost::on(tag, HOST, PROJECT)
    }

    /// [`Self::new`] for `host` and its project `project`.
    pub fn on(tag: &str, host: &str, project: &str) -> FarHost {
        FarHost::on_with(tag, host, project, true, FarSims::None)
    }

    /// [`Self::new`] on a far Shelbi from before panes: its relay has no
    /// `pane` service.
    pub fn older(tag: &str) -> FarHost {
        FarHost::on_with(tag, HOST, PROJECT, false, FarSims::None)
    }

    /// [`Self::new`] with simulators, as `sims` says.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn with_sims(tag: &str, sims: FarSims) -> FarHost {
        FarHost::on_with(tag, HOST, PROJECT, true, sims)
    }

    fn on_with(tag: &str, host: &str, project: &str, panes: bool, sims: FarSims) -> FarHost {
        // The real hub's sockets stay out of it.
        for var in ["SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
            std::env::remove_var(var);
        }
        let home = Home::new(tag, project, crate::test_env::lock());
        for (id, status) in [("t-1", "in-progress"), ("t-2", "backlog")] {
            let issue = issue(id, status);
            shelbi_state::save_task(project, &issue.task, &issue.body).unwrap();
        }
        std::fs::write(
            home.root.join("events.log"),
            format!(
                "2026-11-02T10:00:00Z project={project} workspace=alpha task=t-1 -> working\n\
                 2026-11-02T10:05:00Z project={project} workspace=alpha task=t-1 -> awaiting_input\n"
            ),
        )
        .unwrap();
        let remote = Arc::new(FakeRemote::new().with_host(host, USER, &[(project, "~/Workspaces/far")]));
        // Open in the app there: what a window that goes there shows.
        remote.set_far_open(host, project, true);
        let panes = panes.then(Arc::default);
        FarHost::serve(Rc::new(home), tag, host, project, remote, panes, sims)
    }

    /// A second far host, `host` with its project `project`: its own relay,
    /// far daemon and hub, the same temp home (both sides are one process)
    /// and the same connector, which lists it too.
    pub fn another(&self, tag: &str, host: &str, project: &str) -> FarHost {
        if project != self.project {
            self._home.add_project(project);
        }
        self.remote.add_host(host, USER, &[(project, "~/Workspaces/far")]);
        self.remote.set_far_open(host, project, true);
        FarHost::serve(self._home.clone(), tag, host, project, self.remote.clone(), Some(Arc::default()), self.sims)
    }

    fn serve(
        home: Rc<Home>,
        tag: &str,
        host: &str,
        project: &str,
        remote: Arc<FakeRemote>,
        panes: Option<Arc<FarPanes>>,
        sims: FarSims,
    ) -> FarHost {
        // Short: sockets live here (macOS caps socket paths).
        let dir = std::env::temp_dir().join(format!("rwf-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        let taken: Arc<Mutex<Vec<Taken>>> = Arc::default();
        let writes: Arc<Mutex<Vec<StateWrite>>> = Arc::default();
        let subscribers: Arc<Mutex<Vec<UnixStream>>> = Arc::default();
        let asked: Arc<Mutex<FarAsked>> = Arc::default();
        serve_hub(UnixListener::bind(dir.join("hub.sock")).unwrap());
        serve_daemon(
            UnixListener::bind(dir.join("control.sock")).unwrap(),
            Took {
                taken: taken.clone(),
                writes: writes.clone(),
                services: far_services(asked.clone()),
                asked: asked.clone(),
            },
            subscribers.clone(),
        );

        // Every (re)open is a fresh in-process relay, while the host answers.
        let reachable = Arc::new(AtomicBool::new(true));
        let current: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::default();
        let socket: Arc<Mutex<Option<UnixStream>>> = Arc::default();
        let sims_asked = Arc::new(AtomicUsize::new(0));
        let link = Arc::new(
            HostLink::new(host, {
                let (dir, reachable, current) = (dir.clone(), reachable.clone(), current.clone());
                let socket = socket.clone();
                let pane = panes.as_ref().map(|p| p.handler());
                let sims_asked = sims_asked.clone();
                move |host: &str| -> Result<Arc<dyn RelayLink>, RemoteError> {
                    if !reachable.load(Ordering::SeqCst) {
                        return Err(RemoteError::Unreachable {
                            host: host.to_string(),
                            reason: "ssh: connect to host: Network is unreachable".into(),
                        });
                    }
                    let alive = Arc::new(AtomicBool::new(true));
                    *current.lock().unwrap() = Some(alive.clone());
                    let simulator = (sims == FarSims::Real).then(|| counted(sims_asked.clone()));
                    let (inner, near) = relay(&dir, host, pane.clone(), simulator);
                    *socket.lock().unwrap() = Some(near);
                    Ok(Arc::new(Droppable { inner, alive, older: sims == FarSims::Older }))
                }
            })
            .with_pause(Duration::ZERO),
        );
        link.connect(&|| Ok(())).expect("the in-process relay is up");
        FarHost {
            _home: home,
            host: host.to_string(),
            project: project.to_string(),
            dir,
            taken,
            writes,
            subscribers,
            asked,
            link,
            remote,
            reachable,
            current,
            socket,
            panes,
            sims,
            sims_asked,
        }
    }

    /// Job `id`, called `label` and started from `place`, runs there: in the
    /// project's store, its session up. The job is `cat`.
    #[cfg(unix)]
    pub fn run_job(&self, id: &str, label: &str, place: shelbi_state::awareness::JobPlace) -> FarJob {
        use shelbi_state::awareness::{job_session_name, update_awareness, Job, JobKind};
        let root = shelbi_state::sessions_dir().expect("the fixture's home");
        let sock = run_session(&root, &job_session_name(&self.project, id), 80, 24).expect("the far job");
        // The relay's sessions are in a folder of their own here.
        let dir = sock.parent().expect("a session's folder");
        std::os::unix::fs::symlink(dir, self.dir.join("sessions").join(dir.file_name().unwrap())).unwrap();
        let job = Job {
            id: id.into(),
            kind: JobKind::Command,
            target: "cat".into(),
            label: Some(label.into()),
            started_at: chrono::Utc::now(),
            runner_pid: None,
            estimate: None,
            next_alert_at: None,
            started_by: None,
            started_in: Some(place),
            remote: None,
        };
        update_awareness(&self.project, |s| {
            s.jobs.push(job.clone());
            Ok(())
        })
        .unwrap();
        let (conn, _events) = shelbi_client::Connection::open(&sock, None, shelbi_proto::capability::ALL).unwrap();
        FarJob { project: self.project.clone(), job, conn, _events }
    }

    /// Give the project another machine, `name`, with `workspace` on it.
    pub fn other_machine(&self, name: &str, workspace: &str) -> OtherMachine {
        use shelbi_state::machine_state::{save_machine_record, MachineRecord, SOURCE_PATH};
        let config = shelbi_state::projects_dir().unwrap().join(format!("{}.yaml", self.project));
        let text = std::fs::read_to_string(&config).unwrap();
        let machine = format!("  - name: {name}\n    kind: ssh\n    host: {name}\n    work_dir: /srv/far\nworkspaces:\n");
        let text = text.replace("workspaces:\n", &machine) + &format!("  - name: {workspace}\n    machine: {name}\n");
        std::fs::write(config, text).unwrap();
        let record = MachineRecord {
            path: "shelbi".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            compatible: true,
            source: SOURCE_PATH.into(),
            checked_at: chrono::Utc::now(),
            host: None,
        };
        save_machine_record(name, Some(record)).unwrap();
        let other = Arc::new(Other {
            host: name.into(),
            up: AtomicBool::new(true),
            started: Mutex::default(),
            sims: self.sims == FarSims::Real,
        });
        shelbi_orchestrator::remote_session::set_test_seam(Some(Arc::new(OtherSsh(other.clone()))));
        OtherMachine(other)
    }

    /// The host drops off the network: its relay goes quiet (the link reads
    /// down) and no new one opens until [`Self::restore_link`].
    pub fn drop_link(&self) {
        self.reachable.store(false, Ordering::SeqCst);
        if let Some(alive) = self.current.lock().unwrap().as_ref() {
            alive.store(false, Ordering::SeqCst);
        }
    }

    /// [`Self::drop_link`], and the channel itself breaks: every stream open
    /// on it (an attached session's) ends, as a dropped connection's do.
    pub fn cut_link(&self) {
        self.drop_link();
        if let Some(near) = self.socket.lock().unwrap().take() {
            let _ = near.shutdown(std::net::Shutdown::Both);
        }
    }

    /// The host answers again: the link's next reconnect opens a fresh relay.
    pub fn restore_link(&self) {
        self.reachable.store(true, Ordering::SeqCst);
    }

    /// The Shelbi home both sides share.
    pub fn home(&self) -> &Path {
        &self._home.root
    }

    /// Where the relay's `drop` saves dropped files.
    pub fn drops(&self) -> PathBuf {
        self.dir.join("drops")
    }

    /// The far host's listing, as the Connect dialog's probe reads it.
    pub fn listing(&self) -> RemoteListing {
        self.remote.listing(&self.host).unwrap()
    }

    /// The session the Connect dialog would open.
    pub fn session(&self) -> RemoteSession {
        self.remote.find_sessions(&self.host).unwrap().1.remove(0)
    }

    /// The far side moves `id` to `status` on its own (another client there),
    /// and its daemon says so.
    pub fn far_move(&self, id: &str, status: &str) {
        move_on_board(id, status);
        push_changed(&self.subscribers, id, status);
    }
}

/// A job running on the far host ([`FarHost::run_job`]), until it is
/// finished or dropped.
#[cfg(unix)]
pub struct FarJob {
    project: String,
    job: shelbi_state::awareness::Job,
    conn: shelbi_client::Connection,
    _events: shelbi_client::SessionEvents,
}

#[cfg(unix)]
impl FarJob {
    /// It prints `text`.
    pub fn print(&self, text: &str) {
        self.conn.input(text.as_bytes()).expect("the job's session");
    }

    /// It exits with `code`, and the hub there writes that down.
    pub fn finish(&self, code: i32) {
        use shelbi_state::awareness::{record_finished_jobs, remove_job, JobRecord, JobStatus};
        let _ = self.conn.kill(None);
        let now = chrono::Utc::now();
        let status = if code == 0 { JobStatus::Ok } else { JobStatus::Failed };
        remove_job(&self.project, &self.job.id).unwrap();
        let record = JobRecord { exit_code: Some(code), ..JobRecord::finished(&self.job, status, now) };
        record_finished_jobs(&self.project, vec![record], now).unwrap();
    }
}

#[cfg(unix)]
impl Drop for FarJob {
    fn drop(&mut self) {
        let _ = self.conn.kill(None);
    }
}

impl Drop for FarHost {
    fn drop(&mut self) {
        if let Some(panes) = &self.panes {
            panes.end_all();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The machine's real `simulator` service, counting each thing asked of it.
fn counted(asked: Arc<AtomicUsize>) -> shelbi_client::SimServices {
    let real = shelbi_orchestrator::sim_far::services();
    let (answer, host, route) = (real.answer, real.host, real.route.expect("it reaches its other machines"));
    let (on_host, on_route) = (asked.clone(), asked.clone());
    shelbi_client::SimServices {
        answer: Arc::new(move |project, payload, reply| {
            asked.fetch_add(1, Ordering::SeqCst);
            answer(project, payload, reply)
        }),
        host: Arc::new(move |project, id| {
            on_host.fetch_add(1, Ordering::SeqCst);
            host(project, id)
        }),
        route: Some(Arc::new(move |project, machine, attach| {
            on_route.fetch_add(1, Ordering::SeqCst);
            route(project, machine, attach)
        })),
    }
}

/// A relay serving the far side: the query handler, and the far sockets.
fn relay(
    dir: &Path,
    host: &str,
    pane: Option<shelbi_client::PaneHandler>,
    simulator: Option<shelbi_client::SimServices>,
) -> (ChannelLink, UnixStream) {
    let (near, far) = UnixStream::pair().unwrap();
    let far_read = far.try_clone().unwrap();
    let services = RelayServices {
        query: Some(shelbi_orchestrator::source::QueryAnswers::default().handler()),
        hub_socket: Some(dir.join("hub.sock")),
        control_socket: Some(dir.join("control.sock")),
        drop_dir: Some(dir.join("drops")),
        drop_log: None,
        drop: Some(shelbi_orchestrator::session_connect::relay_drops()),
        // The far side's real opener, as `shelbi relay` injects it.
        session: Some(shelbi_orchestrator::session_connect::relay_opener()),
        // The fake far panes (none: an older far Shelbi).
        pane,
        simulator,
        remote: None,
        refuse_local_sessions: false,
    };
    let root = dir.join("sessions");
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(far_read), Box::new(far), &root, services);
    });
    let near_read = near.try_clone().unwrap();
    let kept = near.try_clone().unwrap();
    (ChannelLink::new(host, RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap()), kept)
}

/// A relay channel the fixture can take off the network ([`FarHost::drop_link`]).
struct Droppable {
    inner: ChannelLink,
    alive: Arc<AtomicBool>,
    /// Its relay is from before simulators ([`FarSims::Older`]).
    older: bool,
}

impl RelayLink for Droppable {
    fn host(&self) -> &str {
        self.inner.host()
    }
    fn is_reachable(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && self.inner.is_reachable()
    }
    /// While it's up it just answered: how long the channel has really been
    /// quiet depends on how busy this computer is.
    fn silent_for(&self) -> Option<std::time::Duration> {
        self.up().ok()?;
        self.inner.silent_for().map(|_| std::time::Duration::ZERO)
    }
    fn open_query(&self) -> Result<QueryStream, ClientError> {
        self.up()?;
        self.inner.open_query()
    }
    fn open_service(&self, service: RelayService) -> Result<RelayStream, ClientError> {
        self.up()?;
        if self.older && matches!(service, RelayService::Simulator { .. }) {
            // As a channel on the relay's last protocol without it says.
            return Err(ClientError::RelaySimulatorsUnsupported { version: 3 });
        }
        self.inner.open_service(service)
    }
    fn list_sessions(&self) -> Result<Vec<RelaySession>, ClientError> {
        self.up()?;
        self.inner.list_sessions()
    }
    fn open_session(&self, short_id: &str) -> Result<RelayStream, ClientError> {
        self.up()?;
        self.inner.open_session(short_id)
    }
}

impl Droppable {
    fn up(&self) -> Result<(), ClientError> {
        if self.alive.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(ClientError::RelayUnreachable)
        }
    }
}

/// The far hub: takes each subscriber's line and keeps it open.
fn serve_hub(listener: UnixListener) {
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
            held.push(stream);
        }
    });
}

/// The far side's app request services: the machine and workspace changes
/// answer as the real ones would for the fixture's machine, a check is
/// ready, an editor session is recorded rather than spawned.
fn far_services(asked: Arc<Mutex<FarAsked>>) -> shelbi_orchestrator::far::FarServices {
    use shelbi_app::settings::machine_check::{samples, CheckOutcome, ReadinessService};
    use shelbi_app::settings::machine_form::MachineService;
    use shelbi_app::settings::workspace_form::PoolService;
    use shelbi_core::pool::{MachineChange, PoolError};
    let machine = |fields: &shelbi_core::pool::MachineFields| MachineChange {
        machine: shelbi_core::Machine {
            name: fields.name.clone(),
            kind: fields.kind,
            host: fields.host.clone(),
            work_dir: PathBuf::from(&fields.work_dir),
            tags: fields.tags.clone(),
            forward: None,
        },
        previous_name: None,
        workspaces: Vec::new(),
    };
    let moved = Arc::new(std::sync::atomic::AtomicBool::new(false));
    shelbi_orchestrator::far::FarServices {
        pool: PoolService {
            add: Arc::new(|_, _| Err(PoolError::Unsafe("not in the fixture".into()))),
            update: Arc::new(|_, _| Err(PoolError::Unsafe("not in the fixture".into()))),
            remove: Arc::new(|_, _| Err(PoolError::Unsafe("not in the fixture".into()))),
        },
        machines: MachineService {
            add: Arc::new(move |_, fields| Ok(machine(fields))),
            update: Arc::new(move |_, req| Ok(machine(&req.fields))),
        },
        readiness: ReadinessService {
            check: Arc::new(|_, _| CheckOutcome::Checked(samples::ready())),
            record: Arc::new(|_| {}),
        },
        // No agent's session in the fixture: a send says so, as a dead one would.
        agent_send: Arc::new(|target, _| Err(format!("no agent is running on `{}`", target.workspace))),
        github: Arc::new(shelbi_app::github_setup::fixture::answer),
        import_preview: Arc::new(|_, choice| shelbi_app::tracker_connect::fixture::answer(choice.clone())),
        // The board's issues move (nothing is written), and then a switch
        // goes through; without a move it's refused, as the real one would
        // be with issues on the local board (before it runs `gh`).
        move_issues: Arc::new({
            let moved = moved.clone();
            move |_, _| {
                moved.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(shelbi_app::tracker_connect::Moved {
                    moved: vec![shelbi_app::tracker_connect::MovedIssue { id: "a".into(), title: "A".into() }],
                    already: 1,
                    comments: 0,
                    staying: 0,
                })
            }
        }),
        connect: Arc::new(move |project, req| {
            use shelbi_app::tracker_connect::{ConnectError, Connected, StatusSync};
            if !req.force && !moved.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(ConnectError::NotEmpty {
                    from: shelbi_core::IssueTrackerBackend::FileSystem,
                    to: req.choice.backend(),
                    issues: shelbi_orchestrator::tracker_connect::local_issues(project).moving,
                    message: "the local board has issues".into(),
                });
            }
            Ok(Connected {
                backend: req.choice.backend(),
                previous: shelbi_core::IssueTrackerBackend::FileSystem,
                file: format!("{project}.yaml"),
                summary: "the tracker".into(),
                statuses: StatusSync::NotNeeded,
            })
        }),
        spawn_editor: Arc::new(move |name, cwd, argv| {
            asked
                .lock()
                .unwrap()
                .editors
                .push((name.to_string(), cwd.to_path_buf(), argv));
            Ok(())
        }),
    }
}

/// What the far daemon records.
#[derive(Clone)]
struct Took {
    taken: Arc<Mutex<Vec<Taken>>>,
    writes: Arc<Mutex<Vec<StateWrite>>>,
    /// Answers app requests (and records what they asked).
    services: shelbi_orchestrator::far::FarServices,
    asked: Arc<Mutex<FarAsked>>,
}

/// The far daemon: one thread per connection.
fn serve_daemon(listener: UnixListener, took: Took, subscribers: Arc<Mutex<Vec<UnixStream>>>) {
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (took, subscribers) = (took.clone(), subscribers.clone());
            std::thread::spawn(move || serve_connection(stream, &took, &subscribers));
        }
    });
}

fn serve_connection(mut stream: UnixStream, took: &Took, subscribers: &Arc<Mutex<Vec<UnixStream>>>) {
    let mut buf = Vec::new();
    while let Some(msg) = read_frame::<ClientMsg>(&mut stream, &mut buf) {
        let reply = match msg {
            ClientMsg::Hello { .. } => Some(ServerMsg::Hello {
                protocol: CONTROL_PROTOCOL_VERSION,
                daemon_version: shelbi_state::CLIENT_VERSION.to_string(),
            }),
            ClientMsg::Subscribe { .. } => {
                subscribers.lock().unwrap().push(stream.try_clone().unwrap());
                None
            }
            ClientMsg::Mutate(req) => {
                if let MutationKind::Move { to, .. } = &req.kind {
                    move_on_board(&req.id, to);
                }
                took.taken.lock().unwrap().push((req.id.clone(), req.kind.clone()));
                let done = ServerMsg::Done {
                    request_id: req.request_id,
                    state: None,
                    id: None,
                };
                let _ = stream.write_all(&control::encode(&done).unwrap());
                if let MutationKind::Move { to, .. } = &req.kind {
                    push_changed(subscribers, &req.id, to);
                }
                None
            }
            ClientMsg::WriteState(req) => {
                let result = shelbi_orchestrator::state_write::apply(&req.project, &req.write);
                took.writes.lock().unwrap().push(req.write);
                Some(match result {
                    Ok(()) => ServerMsg::Done {
                        request_id: req.request_id,
                        state: None,
                        id: None,
                    },
                    Err(message) => ServerMsg::Failed {
                        request_id: req.request_id,
                        error: MutationError::Backend { message },
                    },
                })
            }
            ClientMsg::SaveConfig(req) => {
                use shelbi_state::config_write::{self, WriteError};
                let plan: config_write::Plan = serde_json::from_value(req.plan).unwrap();
                Some(match config_write::apply(&req.project, &plan) {
                    Ok(()) => ServerMsg::Done {
                        request_id: req.request_id,
                        state: None,
                        id: None,
                    },
                    Err(WriteError::Changed(paths)) => ServerMsg::Failed {
                        request_id: req.request_id,
                        error: control::MutationError::ConfigChanged {
                            paths: paths.iter().map(|p| p.display().to_string()).collect(),
                        },
                    },
                    Err(e) => ServerMsg::Failed {
                        request_id: req.request_id,
                        error: control::MutationError::Backend { message: e.to_string() },
                    },
                })
            }
            ClientMsg::QuitProject { request_id, project } => {
                took.asked.lock().unwrap().quits.push(project);
                Some(ServerMsg::Done {
                    request_id,
                    state: None,
                    id: None,
                })
            }
            ClientMsg::AppRequest(req) => {
                let request: shelbi_app::far::Request = serde_json::from_value(req.body).unwrap();
                took.asked.lock().unwrap().requests.push(request.clone());
                let (no_files, docs) = {
                    let asked = took.asked.lock().unwrap();
                    if asked.cut_files && matches!(request, shelbi_app::far::Request::File(_)) {
                        return;
                    }
                    (asked.no_files, asked.docs.clone())
                };
                use shelbi_app::far::{Reply, Request};
                let reply = match (request, docs) {
                    // As the real daemon refuses a request from a newer client.
                    (Request::File(_), _) if no_files => Err(MutationError::Backend {
                        message: "a request this daemon can't read: unknown variant `file`, expected one of `docs`".into(),
                    }),
                    // The docs' service needs a repository: its folder stands in.
                    (Request::File(file), Some(root)) => {
                        let read = |doc: &str| {
                            let text = std::fs::read_to_string(root.join(doc)).map_err(|e| e.to_string())?;
                            Ok((root.clone(), text))
                        };
                        Ok(Reply::File(shelbi_app::far_files::answer(&req.project, &file, &read)))
                    }
                    (request, _) => Ok(shelbi_orchestrator::far::answer_with(&took.services, &req.project, request)),
                };
                Some(match reply {
                    Ok(reply) => ServerMsg::Reply {
                        request_id: req.request_id,
                        body: serde_json::to_value(reply).unwrap(),
                    },
                    Err(error) => ServerMsg::Failed { request_id: req.request_id, error },
                })
            }
            _ => None,
        };
        if let Some(reply) = reply {
            if stream.write_all(&control::encode(&reply).unwrap()).is_err() {
                return;
            }
        }
    }
}

/// The far store's write: `id` now sits in `status` on the far board.
fn move_on_board(id: &str, status: &str) {
    let mut moved = issue(id, status);
    moved.task.updated_at = chrono::Utc::now();
    shelbi_state::save_task(PROJECT, &moved.task, &moved.body).unwrap();
}

/// Where `id` sits on the far board (its task file).
pub fn far_column(id: &str) -> Option<Column> {
    shelbi_state::read_board(PROJECT)
        .ok()?
        .into_issues()
        .into_iter()
        .find(|i| i.task.id == id)
        .map(|i| i.task.column)
}

/// Tell every far subscriber `id` moved to `status`.
fn push_changed(subscribers: &Mutex<Vec<UnixStream>>, id: &str, status: &str) {
    let note = ServerMsg::Changed(ChangeNote {
        project: PROJECT.into(),
        id: id.into(),
        verb: "move".into(),
        status: status.into(),
        updated_at: String::new(),
    });
    let frame = control::encode(&note).unwrap();
    subscribers.lock().unwrap().retain_mut(|s| s.write_all(&frame).is_ok());
}

/// One control frame, or `None` once the peer hangs up.
fn read_frame<T: serde::de::DeserializeOwned>(stream: &mut UnixStream, buf: &mut Vec<u8>) -> Option<T> {
    loop {
        match control::decode::<T>(buf) {
            Ok((msg, used)) => {
                buf.drain(..used);
                return Some(msg);
            }
            Err(shelbi_proto::ProtoError::Incomplete { .. }) => {
                let mut chunk = [0u8; 4096];
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => return None,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            Err(_) => return None,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A socket file that refuses connections, as a session's does between
    /// its bind and its listen.
    #[test]
    fn a_socket_file_alone_is_not_a_session_to_attach_to() {
        let dir = std::env::temp_dir().join(format!("rwf-listen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("sock");
        assert!(!takes_connections(&sock), "no file yet");
        drop(UnixListener::bind(&sock).unwrap());
        assert!(sock.exists(), "a closed listener leaves its file");
        assert!(!takes_connections(&sock));
        std::fs::remove_file(&sock).unwrap();
        let _listener = UnixListener::bind(&sock).unwrap();
        assert!(takes_connections(&sock));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
