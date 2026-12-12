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
//! no session spawned). The relay's `put` saves under the fixture's
//! directory. Nothing reaches the real
//! `~/.shelbi`, the real hub or a network; both "sides" share the temp home,
//! as one process.
//!
//! More than one far host (the machine registry's tests): [`FarHost::another`]
//! is a second host with its own relay, far daemon and hub, sharing the first
//! one's temp home and connector. Each host's link opens a fresh in-process
//! relay on every reconnect, and [`FarHost::drop_link`] /
//! [`FarHost::restore_link`] take the host off the network and back.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use shelbi_app::launch::link::HostLink;
use shelbi_app::launch::remote::{RemoteError, RemoteSession};
use shelbi_app::launch::{FakeRemote, RemoteConnector, RemoteListing};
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
        FarHost::serve(Rc::new(home), tag, host, project, remote)
    }

    /// A second far host, `host` with its project `project`: its own relay,
    /// far daemon and hub, the same temp home (both sides are one process)
    /// and the same connector, which lists it too.
    pub fn another(&self, tag: &str, host: &str, project: &str) -> FarHost {
        if project != self.project {
            self._home.add_project(project);
        }
        self.remote.add_host(host, USER, &[(project, "~/Workspaces/far")]);
        FarHost::serve(self._home.clone(), tag, host, project, self.remote.clone())
    }

    fn serve(home: Rc<Home>, tag: &str, host: &str, project: &str, remote: Arc<FakeRemote>) -> FarHost {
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
        let link = Arc::new(
            HostLink::new(host, {
                let (dir, reachable, current) = (dir.clone(), reachable.clone(), current.clone());
                move |host: &str| -> Result<Arc<dyn RelayLink>, RemoteError> {
                    if !reachable.load(Ordering::SeqCst) {
                        return Err(RemoteError::Unreachable {
                            host: host.to_string(),
                            reason: "ssh: connect to host: Network is unreachable".into(),
                        });
                    }
                    let alive = Arc::new(AtomicBool::new(true));
                    *current.lock().unwrap() = Some(alive.clone());
                    Ok(Arc::new(Droppable {
                        inner: relay(&dir, host),
                        alive,
                    }))
                }
            })
            .with_pause(std::time::Duration::ZERO),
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
        }
    }

    /// The host drops off the network: its relay goes quiet (the link reads
    /// down) and no new one opens until [`Self::restore_link`].
    pub fn drop_link(&self) {
        self.reachable.store(false, Ordering::SeqCst);
        if let Some(alive) = self.current.lock().unwrap().as_ref() {
            alive.store(false, Ordering::SeqCst);
        }
    }

    /// The host answers again: the link's next reconnect opens a fresh relay.
    pub fn restore_link(&self) {
        self.reachable.store(true, Ordering::SeqCst);
    }

    /// Where the relay's `put` saves dropped files.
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

impl Drop for FarHost {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A relay serving the far side: the query handler, and the far sockets.
fn relay(dir: &Path, host: &str) -> ChannelLink {
    let (near, far) = UnixStream::pair().unwrap();
    let far_read = far.try_clone().unwrap();
    let services = RelayServices {
        query: Some(shelbi_orchestrator::source::QueryAnswers::default().handler()),
        hub_socket: Some(dir.join("hub.sock")),
        control_socket: Some(dir.join("control.sock")),
        put_dir: Some(dir.join("drops")),
        // The far side's real opener, as `shelbi relay` injects it.
        session: Some(shelbi_orchestrator::session_connect::relay_opener()),
        // No `pane` service yet: spawning a far pane needs a `shelbi` binary
        // (this is the test binary), which `sp-desktop-restore` wires in
        // with the desktop's remote panes.
        pane: None,
    };
    let root = dir.join("sessions");
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(far_read), Box::new(far), &root, services);
    });
    let near_read = near.try_clone().unwrap();
    ChannelLink::new(host, RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap())
}

/// A relay channel the fixture can take off the network ([`FarHost::drop_link`]).
struct Droppable {
    inner: ChannelLink,
    alive: Arc<AtomicBool>,
}

impl RelayLink for Droppable {
    fn host(&self) -> &str {
        self.inner.host()
    }
    fn is_reachable(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && self.inner.is_reachable()
    }
    fn open_query(&self) -> Result<QueryStream, ClientError> {
        self.up()?;
        self.inner.open_query()
    }
    fn open_service(&self, service: RelayService) -> Result<RelayStream, ClientError> {
        self.up()?;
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
                let reply = shelbi_orchestrator::far::answer_with(&took.services, &req.project, request);
                Some(ServerMsg::Reply {
                    request_id: req.request_id,
                    body: serde_json::to_value(reply).unwrap(),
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
