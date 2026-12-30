//! `shelbi docs` from a worker on another machine: the same commands, over the
//! hub's docs instead of this machine's.
//!
//! [`FarHub`] is the worker's side, and [`answer_hub`] the hub daemon's, behind
//! the `docs` verb of its socket. The daemon runs each [`Call`] on the docs
//! service its own machine's clients use, so a change is committed and synced as
//! any other.
//!
//! The hub answers a session it gave an identity to
//! ([`shelbi_state::session_identity`]), over that session's own project.
//! Setting the docs up and opening the desktop app are left to whoever is at
//! the hub.
//!
//! A call follows the verb's line as a body of the length the line gives
//! (`bytes`): a document can be longer than the hub reads as one line.

use std::time::Duration;

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use shelbi_app::docs::{DocsFailure, DocsReply, DocsRequest, SyncOp};
use shelbi_core::DocsConfig;
use shelbi_orchestrator::hub_caller::SessionCaller;
use shelbi_state::hub_link::{AskError, HubAddr};
use shelbi_state::session_identity::Identity;

use super::super::hub_session::{env_project, HubSession, SINCE_RESTARTED};
use super::{Failure, Hub, LocalHub};

/// The longest call the hub reads, as on its control socket.
pub const MAX_CALL_BYTES: usize = shelbi_proto::control::MAX_CONTROL_FRAME_LEN;

/// How long a call waits for the hub's answer.
const HUB_WAIT: Duration = Duration::from_secs(30);

/// The same for a call that waits for git, or sends a picture: the hub gives a
/// sync, and a call to arrive, three minutes.
const SYNC_WAIT: Duration = Duration::from_secs(200);

/// What the `docs` verb asks of the hub: one of [`Hub`]'s methods.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Call {
    Ask(DocsRequest),
    /// The project YAML's `docs:` block.
    Block,
    SetBlock(DocsConfig),
    LaunchDesktop,
}

impl Call {
    fn wait(&self) -> Duration {
        match self {
            Call::Ask(
                DocsRequest::Sync(SyncOp::Now)
                | DocsRequest::Init
                | DocsRequest::Resolve { .. }
                | DocsRequest::Attach { .. },
            ) => SYNC_WAIT,
            _ => HUB_WAIT,
        }
    }

    /// Whether it leaves everything as it was.
    fn only_reads(&self) -> bool {
        use DocsRequest::*;
        matches!(
            self,
            Call::Block
                | Call::Ask(
                    Status
                        | Tree { .. }
                        | Read { .. }
                        | List { .. }
                        | Search { .. }
                        | Tasks { .. }
                        | Diff { .. }
                        | Log { .. }
                        | Conflict { .. }
                )
        )
    }
}

/// The hub of a worker on another machine.
pub struct FarHub {
    addr: HubAddr,
    project: String,
    identity: Option<Identity>,
}

impl FarHub {
    /// The hub this session belongs to, when it is on another machine. `named`
    /// is the project the command was given.
    pub fn of_session(named: Option<String>) -> Result<Option<Self>, Failure> {
        let Some(session) = HubSession::current() else {
            return Ok(None);
        };
        // An address that only may be another machine's: this machine's own hub
        // when nobody answers there, and it starts on demand.
        if !session.sure && !session.addr.accepts() {
            return Ok(None);
        }
        super::super::refuse_foreign_identity().map_err(|e| Failure::invalid(e.to_string()))?;
        // Never looked up from the folder: that would be this machine's project.
        let project = named.or_else(env_project).ok_or_else(|| {
            Failure::invalid("this session's environment names no project; pass --project with its name on the hub")
        })?;
        Ok(Some(Self { addr: session.addr, project, identity: Identity::from_env() }))
    }

    fn call<T: DeserializeOwned>(&self, call: &Call) -> Result<T, Failure> {
        let body = serde_json::to_vec(call).map_err(|e| Failure::failed(e.to_string()))?;
        if body.len() > MAX_CALL_BYTES {
            return Err(Failure::invalid(format!(
                "that's more than the hub takes at once ({} MiB)",
                MAX_CALL_BYTES / (1024 * 1024)
            )));
        }
        let head = json!({"verb": "docs", "project": self.project, "identity": self.identity, "bytes": body.len()});
        let answer = self.addr.ask_with_body(&head, &body, call.wait()).map_err(|e| {
            let after = match e {
                AskError::Unreachable(_) => format!(" Nothing was changed. {SINCE_RESTARTED}"),
                AskError::NoAnswer(_) if call.only_reads() => String::new(),
                AskError::NoAnswer(_) => " The change may have been made: look before trying again.".into(),
            };
            Failure::failed(format!(
                "this worker's docs are kept on its hub ({}), and {e}.{after}",
                self.addr.as_str()
            ))
        })?;
        let unreadable = |e: serde_json::Error| {
            Failure::failed(format!("the hub's answer doesn't parse ({e}); its shelbi may be another version"))
        };
        if answer["ok"].as_bool() == Some(true) {
            return serde_json::from_value(answer["answer"].clone()).map_err(unreadable);
        }
        let failure: DocsFailure = serde_json::from_value(answer["failure"].clone()).map_err(unreadable)?;
        Err(Failure::from_wire(failure))
    }
}

impl Hub for FarHub {
    fn ask(&self, req: DocsRequest) -> DocsReply {
        self.call(&Call::Ask(req)).unwrap_or_else(|f| DocsReply::failed(f.kind, f.message))
    }

    fn docs_block(&self) -> Result<Option<DocsConfig>, Failure> {
        self.call(&Call::Block)
    }

    fn write_docs_block(&self, block: &DocsConfig) -> Result<(), Failure> {
        self.call(&Call::SetBlock(block.clone()))
    }

    fn launch_desktop(&self) -> Result<(), Failure> {
        self.call(&Call::LaunchDesktop)
    }
}

// ---------------------------------------------------------------------------
// The hub's side

/// The `docs` verb's line, ahead of its call.
#[derive(Debug, Deserialize)]
pub struct Head {
    verb: String,
    /// The project the command names, which must be the session's own.
    #[serde(default)]
    project: String,
    #[serde(default)]
    identity: Option<String>,
    /// How long the call after it is.
    #[serde(default)]
    pub bytes: usize,
}

impl Head {
    /// `line` as a `docs` verb's, when it is one.
    pub fn parse(line: &str) -> Option<Self> {
        serde_json::from_str::<Self>(line).ok().filter(|h| h.verb == "docs")
    }
}

/// The project whose docs the session behind `head` may use, or the answer that
/// refuses it. Asked before its call is read.
pub fn admit(head: &Head) -> Result<String, String> {
    SessionCaller::of(head.identity.as_deref())
        .and_then(|caller| caller.check_project(Some(&head.project), "docs").map(|()| caller.project.name))
        .map_err(|why| refusal(Failure::failed(why)))
}

/// Run the call in `body` on the docs of `project`, on the hub. Always a line of
/// JSON, so the worker hears why it was refused.
pub fn answer_hub(project: &str, body: &[u8]) -> String {
    match answer(project, body) {
        Ok(answer) => json!({"ok": true, "answer": answer}).to_string(),
        Err(failure) => refusal(failure),
    }
}

fn refusal(Failure { kind, message, moved_to }: Failure) -> String {
    json!({"ok": false, "failure": DocsFailure { kind, message, setup: None, moved_to }}).to_string()
}

fn answer(project: &str, body: &[u8]) -> Result<Value, Failure> {
    let call: Call = serde_json::from_slice(body).map_err(|e| {
        Failure::failed(format!("the hub can't read this docs request ({e}); its shelbi may be another version"))
    })?;
    let here = LocalHub { project: project.to_string() };
    let answer = match call {
        Call::SetBlock(_) | Call::Ask(DocsRequest::Init) => {
            return Err(Failure::invalid(
                "a worker's session can't set up the project's docs or change where they live. Run `shelbi docs init` \
                 on the hub's machine, or use Settings ▸ Documentation in the app; `shelbi docs sync status` here says \
                 how they stand",
            ))
        }
        Call::LaunchDesktop => {
            return Err(Failure::invalid(
                "a worker's session can't start the desktop app on the hub's machine; with --no-launch, a window that \
                 is already open shows the docs",
            ))
        }
        // Not through `here`: this process is the hub it would ask.
        Call::Ask(req) => serde_json::to_value(shelbi_orchestrator::docs::answer(project, req)),
        Call::Block => serde_json::to_value(here.docs_block()?),
    };
    answer.map_err(|e| Failure::failed(e.to_string()))
}
