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
//! - [`PaneRequest::Menu`]: the far load menu's facts ([`MenuFacts`]).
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
use super::launch::{resolve, LaunchEnv, LaunchRefused};
use super::{PaneId, PaneLaunch};
use crate::session::{pane_session_name, probe_pane, ConnectFailure, GridSize, PaneConnector, PaneEnded, PaneProbe};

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
    /// The far load menu.
    Menu { menu: MenuFacts },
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
}

impl FarPanes {
    /// This machine's panes, as `shelbi relay` serves them: spawned by this
    /// very binary into the Shelbi home's sessions, launched from the live
    /// config ([`LaunchEnv::live`]).
    pub fn live() -> FarPanes {
        FarPanes {
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("shelbi")),
            root: None,
            env: Arc::new(LaunchEnv::live),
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
                Ok(env) => PaneReply::Menu { menu: menu_facts(&env) },
                Err(e) => failed(e),
            },
            PaneRequest::Unknown => failed("a pane request this Shelbi doesn't know; update Shelbi here".into()),
        }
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
        // Nothing ran under the name: a probe says gone, never found.
        match far.answer("demo", PaneRequest::Probe { id: id() }) {
            PaneReply::Probed { probe: FarProbe::Gone { ended } } => assert!(!ended.found),
            other => panic!("{other:?}"),
        }
    }
}
