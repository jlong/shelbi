//! A pretend hub for the remote API's tests: an in-memory board behind a
//! [`RemoteBackend`], and in-memory pipes between [`serve`] and the real
//! client, so the tests run both ends as they ship with no project, daemon or
//! relay.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use shelbi_client::{RemoteClient, RemoteConn, RemoteEvent, RemoteOpenError, RemoteOutbox};
use shelbi_orchestrator::remote_api::{serve, FeaturePolicy, HubConfig, RemoteBackend};
use shelbi_proto::SessionTarget;
use shelbi_remote_api::*;

/// One issue on the pretend board.
#[derive(Debug, Clone)]
pub struct FakeIssue {
    pub title: String,
    pub body: String,
    pub status: String,
    pub rev: u32,
    /// Its branch's head commit.
    pub head: String,
}

impl FakeIssue {
    pub fn revision(&self) -> IssueRevision {
        IssueRevision {
            status: self.status.clone(),
            updated_at: format!("2027-01-01T00:00:{:02}+00:00", self.rev),
        }
    }
}

/// The pretend hub's state and what it was asked.
#[derive(Default)]
pub struct FakeState {
    pub issues: BTreeMap<String, FakeIssue>,
    pub zen: ZenState,
    pub calls: Vec<Call>,
    pub next_id: u32,
    /// How many files a review's diff has: 1 unless a test wants a big one.
    pub diff_files: usize,
}

/// A backend over [`FakeState`], deterministic so its answers can be
/// recorded.
#[derive(Clone)]
pub struct FakeBackend {
    pub state: Arc<Mutex<FakeState>>,
    pub notes: Arc<Mutex<Vec<Sender<ChangeNote>>>>,
}

pub const PROJECT: &str = "web";

impl FakeBackend {
    pub fn new() -> Self {
        let mut issues = BTreeMap::new();
        let issue = |title: &str, status: &str| FakeIssue {
            title: title.into(),
            body: format!("{title}, in detail."),
            status: status.into(),
            rev: 1,
            head: format!("{:040x}", title.len()),
        };
        issues.insert("web-1".into(), issue("Fix the find field", "review"));
        issues.insert("web-2".into(), issue("Idle CPU", "in-progress"));
        issues.insert("web-3".into(), issue("Remote clipboard", "backlog"));
        FakeBackend {
            state: Arc::new(Mutex::new(FakeState {
                issues,
                next_id: 4,
                diff_files: 1,
                ..FakeState::default()
            })),
            notes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// What the backend was asked, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    /// Tell every watcher about `note`.
    pub fn change(&self, note: ChangeNote) {
        self.notes.lock().unwrap().retain(|tx| tx.send(note.clone()).is_ok());
    }

    pub fn revision(&self, id: &str) -> IssueRevision {
        self.state.lock().unwrap().issues[id].revision()
    }

    pub fn head(&self, id: &str) -> String {
        self.state.lock().unwrap().issues[id].head.clone()
    }

    pub fn title(&self, id: &str) -> String {
        self.state.lock().unwrap().issues[id].title.clone()
    }

    fn card(id: &str, issue: &FakeIssue) -> IssueCard {
        IssueCard {
            id: id.into(),
            title: issue.title.clone(),
            revision: issue.revision(),
            workspace: (issue.status == "in-progress").then(|| "alpha".to_string()),
            number: None,
        }
    }
}

fn not_found(what: &str) -> RemoteError {
    RemoteError::new(ErrorKind::NotFound, format!("There's no {what}."))
}

impl RemoteBackend for FakeBackend {
    fn call(&self, call: &Call) -> Result<Answer, RemoteError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(call.clone());
        if let Some(project) = call.project() {
            if project != PROJECT {
                return Err(not_found(&format!("project `{project}`")));
            }
        }
        // A write checks the state it names first.
        let check = |id: &str, expected: &IssueRevision| -> Result<(), RemoteError> {
            let issue = state.issues.get(id).ok_or_else(|| not_found(&format!("issue `{id}`")))?;
            if issue.revision() != *expected {
                return Err(RemoteError::stale_issue(id, expected.clone(), issue.revision()));
            }
            Ok(())
        };
        match call {
            Call::Move { id, expected, .. }
            | Call::Accept { id, expected, .. }
            | Call::SendBack { id, expected, .. }
            | Call::Edit { id, expected, .. }
            | Call::Start { id, expected, .. } => check(id, expected)?,
            _ => {}
        }
        // An accept names the commit it reviewed; an edit, the text it replaces.
        if let Call::Accept { id, head, .. } = call {
            let now = &state.issues[id].head;
            if now != head {
                return Err(RemoteError::stale_head(id, head, now));
            }
        }
        if let Call::Edit { id, title, body, expect_title, expect_body, .. } = call {
            if title.is_some() != expect_title.is_some() || body.is_some() != expect_body.is_some() {
                return Err(RemoteError::new(ErrorKind::BadRequest, "Say which text you're changing."));
            }
            let issue = &state.issues[id];
            let moved = expect_title.as_ref().is_some_and(|t| *t != issue.title)
                || expect_body.as_ref().is_some_and(|b| *b != issue.body);
            if moved {
                return Err(RemoteError::stale_issue(id, issue.revision(), issue.revision()));
            }
        }
        let written = |state: &mut FakeState, id: &str, status: Option<&str>| {
            let issue = state.issues.get_mut(id).unwrap();
            if let Some(status) = status {
                issue.status = status.to_string();
            }
            issue.rev += 1;
            Answer::Written {
                revision: Some(issue.revision()),
            }
        };
        Ok(match call {
            Call::MachineSummary => Answer::MachineSummary(MachineSummary {
                machine: "devbox".into(),
                shelbi_version: "recorded".into(),
                daemon_running: true,
                projects: 1,
                working: 1,
                needs_you: 2,
            }),
            Call::Projects => Answer::Projects {
                projects: vec![ProjectInfo {
                    name: PROJECT.into(),
                    label: "Web".into(),
                    zen: state.zen,
                    working: 1,
                    needs_you: 2,
                    in_review: 1,
                    running_jobs: 1,
                    error: None,
                }],
            },
            Call::NeedsYou { .. } => Answer::NeedsYou {
                items: vec![
                    NeedsYouItem {
                        project: PROJECT.into(),
                        project_label: "Web".into(),
                        kind: NeedsYouKind::Question,
                        target: NeedsYouTarget::Orchestrator,
                        title: "The orchestrator is waiting for you".into(),
                        body: "Web: it finished a turn and may need an answer.".into(),
                        issue: None,
                    },
                    NeedsYouItem {
                        project: PROJECT.into(),
                        project_label: "Web".into(),
                        kind: NeedsYouKind::Review,
                        target: NeedsYouTarget::Review { id: "web-1".into() },
                        title: "Ready for review: Fix the find field".into(),
                        body: "Web: web-1 reached review.".into(),
                        issue: Some("web-1".into()),
                    },
                ],
                unread: Vec::new(),
            },
            Call::Board { project } => {
                let columns = ["backlog", "in-progress", "review"]
                    .iter()
                    .map(|status| BoardColumn {
                        id: status.to_string(),
                        label: status.replace('-', " "),
                        issues: state
                            .issues
                            .iter()
                            .filter(|(_, i)| i.status == *status)
                            .map(|(id, i)| Self::card(id, i))
                            .collect(),
                    })
                    .collect();
                Answer::Board(Board {
                    project: project.clone(),
                    columns,
                    banner: None,
                })
            }
            Call::Issue { id, .. } => {
                let issue = state.issues.get(id).ok_or_else(|| not_found(&format!("issue `{id}`")))?;
                Answer::Issue(IssueDetail {
                    card: Self::card(id, issue),
                    status_label: issue.status.clone(),
                    body: issue.body.clone(),
                    workflow: None,
                    branch: Some(format!("jlong/{id}")),
                    depends_on: Vec::new(),
                    pr: None,
                })
            }
            Call::Sessions { .. } => Answer::Sessions {
                sessions: vec![
                    SessionInfo {
                        kind: SessionKind::Orchestrator,
                        name: "Orchestrator".into(),
                        state: AgentState::AwaitingInput,
                        issue: None,
                        machine: String::new(),
                        detail: None,
                        attach: SessionTarget::Orchestrator,
                    },
                    SessionInfo {
                        kind: SessionKind::Workspace,
                        name: "alpha".into(),
                        state: AgentState::Working,
                        issue: Some("web-2".into()),
                        machine: "local".into(),
                        detail: None,
                        attach: SessionTarget::Workspace {
                            workspace: "alpha".into(),
                        },
                    },
                ],
            },
            Call::Jobs { .. } => Answer::Jobs {
                jobs: vec![JobInfo {
                    id: "j7".into(),
                    label: "cargo test".into(),
                    state: JobState::Running,
                    started_at: "2027-01-01T00:00:00+00:00".into(),
                    finished_at: None,
                    estimate_secs: Some(300),
                    exit_code: None,
                    last_line: Some("test result: ok".into()),
                    workspace: Some("alpha".into()),
                }],
            },
            Call::Review { id, .. } => {
                let issue = state.issues.get(id).ok_or_else(|| not_found(&format!("issue `{id}`")))?;
                Answer::Review(Review {
                    card: Self::card(id, issue),
                    outcome: ReviewOutcome::Done,
                    summary: "The heading lands under the find field.".into(),
                    branch: format!("jlong/{id}"),
                    pr: Some(PullRequest {
                        number: 3180,
                        url: "https://example.invalid/pull/3180".into(),
                    }),
                    files: vec![ChangedFile {
                        path: "src/find.rs".into(),
                        old_path: None,
                        change: FileChange::Modified,
                        added: 1,
                        removed: 1,
                        binary: false,
                    }],
                    files_error: None,
                    head: issue.head.clone(),
                })
            }
            Call::ReviewDiff { id, .. } => Answer::ReviewDiff(ReviewDiff {
                id: id.clone(),
                head: state.issues.get(id).map(|i| i.head.clone()).unwrap_or_default(),
                note: None,
                files: (0..state.diff_files).map(|n| FileDiff {
                    file: ChangedFile {
                        path: if n == 0 { "src/find.rs".into() } else { format!("src/more_{n}.rs") },
                        old_path: None,
                        change: FileChange::Modified,
                        added: 1,
                        removed: 1,
                        binary: false,
                    },
                    hunks: vec![DiffHunk {
                        header: "@@ -1,2 +1,2 @@".into(),
                        lines: vec![
                            DiffLine {
                                kind: LineKind::Context,
                                text: "fn find() {".into(),
                            },
                            DiffLine {
                                kind: LineKind::Removed,
                                text: "    above();".into(),
                            },
                            DiffLine {
                                kind: LineKind::Added,
                                text: "    below();".into(),
                            },
                        ],
                    }],
                }).collect(),
                omitted: Vec::new(),
            }),
            Call::Move { id, to, .. } => written(&mut state, id, Some(to)),
            Call::Accept { id, .. } => written(&mut state, id, Some("done")),
            Call::SendBack { id, .. } => written(&mut state, id, Some("in-progress")),
            Call::Edit { id, title, body, .. } => {
                let issue = state.issues.get_mut(id).unwrap();
                if let Some(title) = title {
                    issue.title = title.clone();
                }
                if let Some(body) = body {
                    issue.body = body.clone();
                }
                written(&mut state, id, None)
            }
            Call::Start { id, .. } => written(&mut state, id, Some("in-progress")),
            Call::Add { title, status, .. } => {
                let id = format!("web-{}", state.next_id);
                state.next_id += 1;
                state.issues.insert(
                    id.clone(),
                    FakeIssue {
                        title: title.clone(),
                        body: title.clone(),
                        status: status.clone().unwrap_or_else(|| "backlog".into()),
                        rev: 1,
                        head: String::new(),
                    },
                );
                Answer::Added { id: Some(id) }
            }
            Call::SetZen { to, expected, .. } => {
                if state.zen != *to && state.zen != *expected {
                    return Err(RemoteError::new(
                        ErrorKind::Stale,
                        "Zen Mode changed since you last looked. Nothing was changed: refresh and try again.",
                    ));
                }
                state.zen = *to;
                Answer::Zen { zen: state.zen }
            }
            Call::Unknown => return Err(RemoteError::new(ErrorKind::UnknownMethod, "unknown")),
        })
    }

    fn watch(&self, notes: Sender<ChangeNote>) -> Box<dyn Send> {
        self.notes.lock().unwrap().push(notes);
        Box::new(())
    }
}

/// A hub named `devbox` at `version`, knowing `features`, with `policy` read
/// for whatever device, rechecked every 50 ms.
pub fn hub(version: &str, features: &[&str], policy: Arc<Mutex<FeaturePolicy>>, device: Option<&str>) -> HubConfig {
    HubConfig {
        machine: "devbox".into(),
        shelbi_version: version.into(),
        features: features.iter().map(|f| f.to_string()).collect(),
        device: device.map(str::to_string),
        policy: Arc::new(move |_device| policy.lock().unwrap().clone()),
        recheck: Duration::from_millis(50),
        max_message: MAX_MESSAGE_LEN,
    }
}

/// A hub at this build's version, knowing every feature, with no policy.
pub fn plain_hub() -> HubConfig {
    hub(env!("CARGO_PKG_VERSION"), features::ALL, Arc::default(), None)
}

/// The client's write half: takes its frames apart into the hub's inbox.
struct ToHub {
    buf: Vec<u8>,
    tx: Sender<Vec<u8>>,
}

impl Write for ToHub {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(bytes);
        while let Some(payload) = take_frame(&mut self.buf).map_err(io::Error::other)? {
            self.tx.send(payload).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The client's read half: what the hub's outbox sent, framed.
pub struct FromHub {
    rx: Receiver<Vec<u8>>,
    pending: Vec<u8>,
}

impl Read for FromHub {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pending.is_empty() {
            match self.rx.recv() {
                Ok(bytes) => self.pending = bytes,
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.pending.len());
        out[..n].copy_from_slice(&self.pending[..n]);
        self.pending.drain(..n);
        Ok(n)
    }
}

/// A raw connection to a served hub: whatever bytes the test writes, and the
/// hub's messages as they come.
pub struct Raw {
    pub to_hub: Sender<Vec<u8>>,
    pub from_hub: Receiver<Vec<u8>>,
    pub served: JoinHandle<()>,
}

impl Raw {
    /// Send one message (any JSON the test likes).
    pub fn send(&self, json: &str) {
        self.to_hub.send(json.as_bytes().to_vec()).unwrap();
    }

    /// The hub's next message.
    pub fn next(&self) -> HubMessage {
        let payload = self.from_hub.recv_timeout(Duration::from_secs(10)).expect("the hub answers");
        decode(&payload).unwrap()
    }
}

/// Serve `config` and `backend` over a raw connection opened for `project`.
pub fn serve_raw(config: HubConfig, backend: FakeBackend, project: Option<&str>) -> Raw {
    let (to_hub, inbox) = channel::<Vec<u8>>();
    let (out_tx, from_hub) = channel::<Vec<u8>>();
    let outbox = RemoteOutbox::new(move |payload| {
        out_tx
            .send(payload.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    });
    let conn = RemoteConn {
        project: project.map(str::to_string),
        inbox,
        outbox,
    };
    let backend: Arc<dyn RemoteBackend> = Arc::new(backend);
    let served = std::thread::spawn(move || serve(conn, config, backend));
    Raw {
        to_hub,
        from_hub,
        served,
    }
}

/// The real client, saying `hello` to `config` and `backend` served for
/// `project`.
pub fn connect(
    config: HubConfig,
    backend: FakeBackend,
    project: Option<&str>,
    hello: ClientHello,
) -> Result<(RemoteClient, Receiver<RemoteEvent>), RemoteOpenError> {
    let (to_hub, inbox) = channel::<Vec<u8>>();
    let (out_tx, out_rx) = channel::<Vec<u8>>();
    let outbox = RemoteOutbox::new(move |payload| {
        let framed = encode_raw(payload);
        out_tx.send(framed).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    });
    let conn = RemoteConn {
        project: project.map(str::to_string),
        inbox,
        outbox,
    };
    let backend: Arc<dyn RemoteBackend> = Arc::new(backend);
    std::thread::spawn(move || serve(conn, config, backend));
    RemoteClient::connect(
        Box::new(FromHub {
            rx: out_rx,
            pending: Vec::new(),
        }),
        Box::new(ToHub {
            buf: Vec::new(),
            tx: to_hub,
        }),
        hello,
    )
}

/// `payload` framed as the relay frames it.
pub fn encode_raw(payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

/// A hello from a client at `version` with `features`.
pub fn hello(version: &str, features: &[&str]) -> ClientHello {
    ClientHello::new("test client", version, features)
}

/// One call of every method, against the pretend board as it starts. Writes
/// name the revisions the board starts with.
pub fn every_call(backend: &FakeBackend) -> Vec<Call> {
    let p = || PROJECT.to_string();
    vec![
        Call::MachineSummary,
        Call::Projects,
        Call::NeedsYou { project: None },
        Call::Board { project: p() },
        Call::Issue { project: p(), id: "web-2".into() },
        Call::Sessions { project: p() },
        Call::Jobs { project: p() },
        Call::Review { project: p(), id: "web-1".into() },
        Call::ReviewDiff { project: p(), id: "web-1".into() },
        Call::Move { project: p(), id: "web-3".into(), to: "todo".into(), expected: backend.revision("web-3") },
        Call::Edit {
            project: p(),
            id: "web-2".into(),
            title: Some("Idle CPU, fixed".into()),
            body: None,
            expect_title: Some(backend.title("web-2")),
            expect_body: None,
            expected: backend.revision("web-2"),
        },
        Call::SendBack {
            project: p(),
            id: "web-1".into(),
            reason: "The heading still overlaps.".into(),
            expected: backend.revision("web-1"),
        },
        Call::Add {
            project: p(),
            title: "Phone pairing".into(),
            body: None,
            status: None,
            workflow: None,
            top: false,
        },
        Call::SetZen { project: p(), to: ZenState::On, expected: ZenState::Off },
    ]
}

/// One call per method that [`every_call`] leaves out because the board has
/// moved on by then: made against a fresh backend.
pub fn later_calls(backend: &FakeBackend) -> Vec<Call> {
    let p = || PROJECT.to_string();
    vec![
        Call::Accept {
            project: p(),
            id: "web-1".into(),
            head: backend.head("web-1"),
            expected: backend.revision("web-1"),
        },
        Call::Start {
            project: p(),
            id: "web-3".into(),
            workspace: Some("alpha".into()),
            expected: backend.revision("web-3"),
        },
    ]
}
