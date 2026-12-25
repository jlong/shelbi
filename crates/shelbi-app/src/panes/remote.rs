//! Split panes on another machine: the relay's `pane` service
//! (`Plans/split-panes.md`, section 7.1; relay protocol v3).
//!
//! A pane in a remote tab lives on that tab's machine. The client never
//! resolves its launch here: the far `shelbi relay` does, with the far
//! config (its `editor:`, the far project's agents and runners, its login
//! `PATH`), and spawns `<project>/pane/<id>` there with the same code a
//! local pane uses ([`super::launch::resolve`] and
//! [`PaneConnector::ensure`]). The client then attaches to it through the
//! relay's `session` service (`SessionTarget::Pane`); its live directory
//! rides the session stream, so this service has no `cwd` request.
//!
//! The service is request/response, each message framed as the `query`
//! service frames them, one [`PaneRequest`] answered by one [`PaneReply`]:
//!
//! - [`PaneRequest::Ensure`]: attach-or-spawn's spawn half. A live session
//!   under the name is left alone; otherwise the launch is resolved and
//!   spawned at the given size.
//! - [`PaneRequest::Probe`]: the attach-only look a restore takes
//!   ([`probe_pane`]), so a far pane that ended shows the same ended card.
//! - [`PaneRequest::Menu`]: the far load menu's facts ([`MenuFacts`]), with
//!   the far home folder and checkout, which a split starts in when its pane
//!   can't say where it is.
//! - [`PaneRequest::Place`]: where a shell opens there ([`FarPlace`]), and
//!   what its tab says: a remote shell tab's first question. The far config
//!   answers it, so a project's folder or a workspace's worktree is the far
//!   one.
//!
//! - [`PaneRequest::On`]: an `Ensure` or a `Probe` for a pane on another of
//!   the far project's machines, a third one: a workspace's shell, which runs
//!   where the workspace is. This machine may have no way there, so the far
//!   side asks it as its hub would ([`MachinePanes`]).
//!
//! `Place` and `On` came after the relay's v3 without a new protocol version
//! (the rule in [`crate::source::wire`]): a far Shelbi from before them
//! answers [`PaneReply::Failed`] with [`UNKNOWN_REQUEST`], which the near side
//! reads as "too old to open shells". The machine is in the request, not in
//! the launch, for that answer: an older far Shelbi would pass over a field it
//! doesn't know and open the shell on its own machine.
//!
//! [`FarPanes`] is the far side; `shelbi relay` injects
//! [`FarPanes::live`]'s [`handler`](FarPanes::handler). The near side's
//! calls are in [`crate::session::remote`] ([`RemotePaneConnector`]).
//!
//! [`RemotePaneConnector`]: crate::session::remote::RemotePaneConnector

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use shelbi_client::PaneHandler;

use super::facts::{menu_facts, MenuFacts};
use super::launch::{resolve, under_home, LaunchEnv, LaunchRefused};
use super::{PaneId, PaneLaunch};
use crate::launch::shell::{ShellPlace, ShellSpec};
use crate::session::{pane_session_name, probe_pane, ConnectFailure, GridSize, PaneConnector, PaneEnded, PaneProbe};

/// What a relay answers a request it doesn't know with. The near side reads
/// it as an older Shelbi ([`PaneRequest::Place`]), so it never changes.
pub const UNKNOWN_REQUEST: &str = "a pane request this Shelbi doesn't know; update Shelbi here";

/// Where a shell opens on the far machine: a [`ShellPlace`] there, or a
/// folder it was in before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum FarPlace {
    /// The far user's home folder.
    Home,
    /// The project's folder there.
    Project,
    /// Workspace `name`'s worktree there.
    Workspace { name: String },
    /// The first of `dirs` that is still a folder there, else the home
    /// folder: a restored shell whose session is gone.
    Folder { dirs: Vec<PathBuf> },
}

impl From<&ShellPlace> for FarPlace {
    fn from(place: &ShellPlace) -> FarPlace {
        match place {
            ShellPlace::Home => FarPlace::Home,
            ShellPlace::Project => FarPlace::Project,
            ShellPlace::Workspace(name) => FarPlace::Workspace { name: name.clone() },
        }
    }
}

/// A shell's place found on the far machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedShell {
    /// What its tab says: `zsh`, or `zsh · api` ([`ShellSpec::label`]).
    pub label: String,
    /// The folder it opens in there.
    pub dir: PathBuf,
}

/// The far load menu, and the far folders a split falls back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FarMenu {
    pub menu: MenuFacts,
    /// The far user's home folder (`None`: a far Shelbi that doesn't say).
    pub home: Option<PathBuf>,
    /// The project's checkout there.
    pub checkout: Option<PathBuf>,
}

/// One request on a `pane` stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PaneRequest {
    /// Make sure pane `id`'s session runs, spawning `launch` at `cols` ×
    /// `rows` when it doesn't.
    Ensure { id: PaneId, launch: PaneLaunch, cols: u16, rows: u16 },
    /// Is pane `id`'s session live, on its way out, or gone (and how)?
    Probe { id: PaneId },
    /// The load menu's facts on the far machine.
    Menu,
    /// Where a shell opens there.
    Place { place: FarPlace },
    /// `request` (an `Ensure` or a `Probe`), of the far project's machine
    /// `machine` instead of the far machine itself.
    On { machine: String, request: Box<PaneRequest> },
    /// A request this build doesn't know (a newer client's).
    #[serde(other)]
    Unknown,
}

/// The answer to one [`PaneRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum PaneReply {
    /// The session runs under `name`; `spawned` when this request started
    /// it.
    Ensured { name: String, spawned: bool },
    /// The launch can't start there (its program isn't installed there, an
    /// agent with no project, ...).
    Refused { refused: LaunchRefused },
    /// An older session under the name is still exiting: try again in a
    /// moment.
    Starting { message: String },
    /// What a probe found.
    Probed { probe: FarProbe },
    /// The far load menu, and the folders a split falls back to.
    Menu {
        menu: MenuFacts,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        home: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout: Option<PathBuf>,
    },
    /// Where a shell opens.
    Placed { shell: PlacedShell },
    /// The machine a [`PaneRequest::On`] names couldn't be reached from
    /// there: the near side keeps trying. No other request is answered so.
    Unreachable { message: String },
    /// Anything else.
    Failed { message: String },
}

/// [`PaneProbe`] on the wire: the live session itself stays on the far
/// side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
// A one-off reply, never stored in bulk. `Gone` sits just past the lint's
// 200-byte line on Windows only, where paths and times are larger.
#[allow(clippy::large_enum_variant)]
pub enum FarProbe {
    Live,
    Exiting,
    Gone { ended: PaneEnded },
}

impl From<PaneProbe> for FarProbe {
    fn from(probe: PaneProbe) -> FarProbe {
        match probe {
            PaneProbe::Live(_) => FarProbe::Live,
            PaneProbe::Exiting => FarProbe::Exiting,
            PaneProbe::Gone(ended) => FarProbe::Gone { ended },
        }
    }
}

/// Reads a machine's launch facts for a project (`None`: a shell tab).
pub type EnvSource = Arc<dyn Fn(Option<&str>) -> Result<LaunchEnv, String> + Send + Sync>;

/// Finds this machine's login shell at a place in a project
/// ([`ShellSpec::at`]).
pub type ShellSource = Arc<dyn Fn(Option<&str>, &ShellPlace) -> Result<ShellSpec, String> + Send + Sync>;

/// Answers a request for a pane on another of a project's machines
/// ([`PaneRequest::On`]): the project, the machine's name, the request.
/// Reaching it is the orchestrator's, so its caller injects this
/// (`shelbi_orchestrator::machine_panes::answer`).
pub type MachinePanes = Arc<dyn Fn(&str, &str, PaneRequest) -> PaneReply + Send + Sync>;

/// The far side of the `pane` service: this machine's panes. See the module
/// docs.
#[derive(Clone)]
pub struct FarPanes {
    /// The `shelbi` that runs a spawned session (`shelbi __session`).
    pub exe: PathBuf,
    /// Where sessions live; `None` is `shelbi_state::sessions_dir()`.
    pub root: Option<PathBuf>,
    /// This machine's launch facts.
    pub env: EnvSource,
    /// Where this machine's shells open.
    pub shells: ShellSource,
    /// The panes on the project's other machines.
    pub machines: MachinePanes,
}

impl FarPanes {
    /// This machine's panes, as `shelbi relay` serves them: spawned by this
    /// very binary into the Shelbi home's sessions, launched from the live
    /// config ([`LaunchEnv::live`]). `machines` reaches the projects' other
    /// machines.
    pub fn live(machines: MachinePanes) -> FarPanes {
        FarPanes {
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("shelbi")),
            root: None,
            env: Arc::new(LaunchEnv::live),
            shells: Arc::new(ShellSpec::at),
            machines,
        }
    }

    /// The relay's [`PaneHandler`] over these panes: each request decoded,
    /// answered with [`Self::answer`], encoded.
    pub fn handler(self) -> PaneHandler {
        Arc::new(move |project: &str, payload: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
            let answer = match serde_json::from_slice::<PaneRequest>(payload) {
                Ok(request) => self.answer(project, request),
                Err(e) => PaneReply::Failed { message: format!("a pane request this Shelbi can't read: {e}") },
            };
            if let Ok(bytes) = serde_json::to_vec(&answer) {
                reply(bytes);
            }
        })
    }

    fn root(&self) -> Result<PathBuf, String> {
        match &self.root {
            Some(root) => Ok(root.clone()),
            None => shelbi_state::sessions_dir().map_err(|e| e.to_string()),
        }
    }

    /// Answer `request` for `project`'s panes (`""`: a shell tab's).
    /// Blocking: it may resolve a launch and spawn a session.
    pub fn answer(&self, project: &str, request: PaneRequest) -> PaneReply {
        let failed = |message: String| PaneReply::Failed { message };
        let project_name = Some(project).filter(|p| !p.is_empty());
        match request {
            PaneRequest::Ensure { id, launch, cols, rows } => {
                let root = match self.root() {
                    Ok(root) => root,
                    Err(e) => return failed(e),
                };
                let name = pane_session_name(project, &id);
                // A live session keeps running whatever it launched: the
                // launch is only resolved for a spawn, so a reattach after
                // its program was uninstalled still works.
                if matches!(probe_pane(&root, &name), PaneProbe::Live(_)) {
                    return PaneReply::Ensured { name, spawned: false };
                }
                let env = match (self.env)(project_name) {
                    Ok(env) => env,
                    Err(e) => return failed(e),
                };
                let resolved = match resolve(&env, &id, &launch) {
                    Ok(resolved) => resolved,
                    Err(refused) => return PaneReply::Refused { refused },
                };
                if let Err(e) = resolved.write_files() {
                    return failed(format!("writing the pane's files: {e}"));
                }
                let connector = PaneConnector::attach_or_spawn(
                    name.clone(),
                    resolved.spawn,
                    self.exe.clone(),
                    GridSize::new(cols.max(1), rows.max(1)),
                )
                .with_root(root);
                match connector.ensure() {
                    Ok(spawned) => PaneReply::Ensured { name, spawned },
                    Err(ConnectFailure::Starting(message)) => PaneReply::Starting { message },
                    Err(ConnectFailure::Idle(info)) => failed(format!("no session `{}`", info.name)),
                    Err(
                        ConnectFailure::Awaiting(message)
                        | ConnectFailure::Message(message)
                        | ConnectFailure::Unreachable(message),
                    ) => failed(message),
                }
            }
            PaneRequest::Probe { id } => match self.root() {
                Ok(root) => PaneReply::Probed {
                    probe: probe_pane(&root, &pane_session_name(project, &id)).into(),
                },
                Err(e) => failed(e),
            },
            PaneRequest::Menu => match (self.env)(project_name) {
                Ok(env) => PaneReply::Menu {
                    menu: menu_facts(&env),
                    checkout: env.project.as_ref().and_then(|p| p.checkout.clone()),
                    home: Some(env.home),
                },
                Err(e) => failed(e),
            },
            PaneRequest::Place { place } => match self.place(project_name, place) {
                Ok(shell) => PaneReply::Placed { shell },
                Err(e) => failed(e),
            },
            PaneRequest::On { machine, request } => (self.machines)(project, &machine, *request),
            PaneRequest::Unknown => failed(UNKNOWN_REQUEST.into()),
        }
    }

    /// Where a shell at `place` opens here, and what its tab says. A folder
    /// that isn't there any more is no error, as locally: the shell opens in
    /// the next one.
    fn place(&self, project: Option<&str>, place: FarPlace) -> Result<PlacedShell, String> {
        let at = match &place {
            FarPlace::Home | FarPlace::Folder { .. } => ShellPlace::Home,
            FarPlace::Project => ShellPlace::Project,
            FarPlace::Workspace { name } => ShellPlace::Workspace(name.clone()),
        };
        let spec = (self.shells)(project, &at)?;
        let label = spec.label();
        let dir = match place {
            FarPlace::Folder { dirs } => dirs
                .iter()
                .map(|dir| under_home(dir, &spec.cwd))
                .find(|dir| dir.is_dir())
                .unwrap_or(spec.cwd),
            _ => spec.cwd,
        };
        Ok(PlacedShell { label, dir })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::LaunchKind;

    fn id() -> PaneId {
        PaneId::parse("k3v7q2xa").unwrap()
    }

    #[test]
    fn requests_and_replies_have_a_pinned_wire_shape() {
        let ensure = PaneRequest::Ensure {
            id: id(),
            launch: PaneLaunch { kind: LaunchKind::Shell, dir: "/srv/api".into() },
            cols: 80,
            rows: 24,
        };
        assert_eq!(
            serde_json::to_string(&ensure).unwrap(),
            r#"{"op":"ensure","id":"k3v7q2xa","launch":{"kind":"shell","dir":"/srv/api"},"cols":80,"rows":24}"#
        );
        assert_eq!(serde_json::to_string(&PaneRequest::Menu).unwrap(), r#"{"op":"menu"}"#);
        let on = PaneRequest::On { machine: "mac2".into(), request: Box::new(PaneRequest::Probe { id: id() }) };
        let json = r#"{"op":"on","machine":"mac2","request":{"op":"probe","id":"k3v7q2xa"}}"#;
        assert_eq!(serde_json::to_string(&on).unwrap(), json);
        assert_eq!(serde_json::from_str::<PaneRequest>(json).unwrap(), on);
        for (place, json) in [
            (FarPlace::Home, r#"{"op":"place","place":{"at":"home"}}"#),
            (FarPlace::Project, r#"{"op":"place","place":{"at":"project"}}"#),
            (FarPlace::Workspace { name: "alpha".into() }, r#"{"op":"place","place":{"at":"workspace","name":"alpha"}}"#),
            (
                FarPlace::Folder { dirs: vec!["/srv/api".into()] },
                r#"{"op":"place","place":{"at":"folder","dirs":["/srv/api"]}}"#,
            ),
        ] {
            let request = PaneRequest::Place { place };
            assert_eq!(serde_json::to_string(&request).unwrap(), json);
            assert_eq!(serde_json::from_str::<PaneRequest>(json).unwrap(), request);
        }
        // A newer client's request still decodes, so it gets an answer.
        let newer: PaneRequest = serde_json::from_str(r#"{"op":"teleport","to":"mars"}"#).unwrap();
        assert_eq!(newer, PaneRequest::Unknown);

        for reply in [
            PaneReply::Ensured { name: "demo/pane/k3v7q2xa".into(), spawned: true },
            PaneReply::Refused {
                refused: LaunchRefused::NotInstalled { program: "hx".into(), from: "Settings ▸ General".into() },
            },
            PaneReply::Refused { refused: LaunchRefused::UnknownRunner("aider".into()) },
            PaneReply::Starting { message: "exiting".into() },
            PaneReply::Probed { probe: FarProbe::Exiting },
            PaneReply::Probed { probe: FarProbe::Gone { ended: PaneEnded::default() } },
            PaneReply::Failed { message: "boom".into() },
            PaneReply::Unreachable { message: "mac2 is offline".into() },
            PaneReply::Placed { shell: PlacedShell { label: "zsh · api".into(), dir: "/srv/api".into() } },
        ] {
            let json = serde_json::to_vec(&reply).unwrap();
            assert_eq!(serde_json::from_slice::<PaneReply>(&json).unwrap(), reply);
        }
    }

    #[test]
    fn an_unknown_request_and_a_garbled_one_are_answered() {
        let sessions = tempfile::tempdir().unwrap();
        let far = FarPanes {
            exe: PathBuf::from("/nonexistent/shelbi"),
            root: Some(sessions.path().to_path_buf()),
            env: Arc::new(|_| Err("no config here".into())),
            shells: Arc::new(|_, _| Err("no shells here".into())),
            machines: Arc::new(|project, machine, request| PaneReply::Failed {
                message: format!("{project}, {machine}: {request:?}"),
            }),
        };
        assert!(matches!(far.answer("demo", PaneRequest::Unknown), PaneReply::Failed { .. }));
        let handler = far.clone().handler();
        let mut replies = Vec::new();
        handler("demo", b"not json", &mut |r| replies.push(r));
        let reply: PaneReply = serde_json::from_slice(&replies[0]).unwrap();
        assert!(matches!(reply, PaneReply::Failed { message } if message.contains("can't read")));
        // A config that won't load is said, not a spawn.
        let ensure = PaneRequest::Ensure {
            id: id(),
            launch: PaneLaunch { kind: LaunchKind::Shell, dir: "/".into() },
            cols: 80,
            rows: 24,
        };
        assert_eq!(far.answer("demo", ensure), PaneReply::Failed { message: "no config here".into() });
        // One for another machine goes there, never to this one's sessions.
        let on = PaneRequest::On { machine: "mac2".into(), request: Box::new(PaneRequest::Probe { id: id() }) };
        match far.answer("demo", on) {
            PaneReply::Failed { message } => assert!(message.starts_with("demo, mac2: Probe"), "{message}"),
            other => panic!("{other:?}"),
        }
        // Nothing ran under the name: a probe says gone, never found.
        match far.answer("demo", PaneRequest::Probe { id: id() }) {
            PaneReply::Probed { probe: FarProbe::Gone { ended } } => assert!(!ended.found),
            other => panic!("{other:?}"),
        }
    }
    /// A far Shelbi from before `Place` answers it as unknown, in words that
    /// never change; and its menu, without the far folders, still reads.
    #[test]
    fn an_older_far_side_is_told_apart_and_its_menu_reads() {
        assert_eq!(UNKNOWN_REQUEST, "a pane request this Shelbi doesn't know; update Shelbi here");
        let old = r#"{"reply":"menu","menu":{"has_project":false,"editor":{"detail":"Vim","available":"ready"},"runners":[],"agents":[]}}"#;
        match serde_json::from_str::<PaneReply>(old).unwrap() {
            PaneReply::Menu { menu, home, checkout } => {
                assert_eq!(menu.editor.detail, "Vim");
                assert_eq!((home, checkout), (None, None));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_shells_place_is_found_with_the_far_config() {
        let root = tempfile::tempdir().unwrap();
        let (home, work) = (root.path().join("home"), root.path().join("work"));
        for dir in [&home, &work, &home.join("notes")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let asked = Arc::new(std::sync::Mutex::new(Vec::<(Option<String>, ShellPlace)>::new()));
        let far = FarPanes {
            exe: PathBuf::from("/nonexistent/shelbi"),
            root: Some(root.path().to_path_buf()),
            env: Arc::new(|_| Err("not asked".into())),
            shells: Arc::new({
                let (asked, home, work) = (asked.clone(), home.clone(), work.clone());
                move |project, place| {
                    asked.lock().unwrap().push((project.map(str::to_string), place.clone()));
                    let login = ShellSpec::from_env(Some("/bin/bash".into()), Some(home.clone()));
                    match place {
                        ShellPlace::Home => Ok(login),
                        ShellPlace::Project => Ok(login.in_dir(work.clone(), "Api")),
                        ShellPlace::Workspace(name) => Err(format!("There's no workspace named {name}.")),
                    }
                }
            }),
            machines: Arc::new(|_, _, _| panic!("not asked")),
        };
        let place = |project: &str, place: FarPlace| far.answer(project, PaneRequest::Place { place });
        let at = |label: &str, dir: PathBuf| PaneReply::Placed { shell: PlacedShell { label: label.into(), dir } };
        assert_eq!(place("", FarPlace::Home), at("bash", home.clone()));
        assert_eq!(place("api", FarPlace::Project), at("bash · Api", work.clone()));
        assert_eq!(
            place("api", FarPlace::Workspace { name: "gone".into() }),
            PaneReply::Failed { message: "There's no workspace named gone.".into() }
        );
        assert_eq!(
            asked.lock().unwrap().clone(),
            [
                (None, ShellPlace::Home),
                (Some("api".to_string()), ShellPlace::Project),
                (Some("api".to_string()), ShellPlace::Workspace("gone".into())),
            ]
        );
        // A restored shell: the first folder still there, else home.
        let folder = |dirs: &[&std::path::Path]| {
            place("", FarPlace::Folder { dirs: dirs.iter().map(|d| d.to_path_buf()).collect() })
        };
        let gone = root.path().join("gone");
        assert_eq!(folder(&[&gone, &work]), at("bash", work.clone()));
        assert_eq!(folder(&[std::path::Path::new("~/notes")]), at("bash", home.join("notes")));
        assert_eq!(folder(&[&gone]), at("bash", home.clone()));
    }
}
