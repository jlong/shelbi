//! Which conversation a Claude orchestrator's launch runs in
//! (`docs:Plans/llm-session-resume.md`).
//!
//! The first launch makes up an id (`claude --session-id <uuid>`) and keeps it in
//! `orchestrator-session.json` ([`shelbi_state::OrchestratorSession`]). A launch
//! after a crash, a quit, a reboot or `shelbi reload` asks for that conversation
//! back (`--resume <uuid>`) and tells it that it was restarted. Settings ▸
//! Restart orchestrator ends the record first, so its launch starts a new one.
//!
//! Three things differ from a worker's resume (`workspace/session_plan.rs`):
//!
//! - **The instructions are the system prompt.** Claude records the system prompt
//!   with a conversation and sends that record on every resume, whatever
//!   `--append-system-prompt-file` says by then. When the instructions aren't the
//!   ones the conversation was started with, the launch passes
//!   `--system-prompt-snapshot off`. The record stays as it was even so, which is
//!   why the hash kept beside the id is never updated by a resume.
//! - **The handoff goes in the first prompt**, for the same reason: a resumed
//!   conversation would never see one added to the instructions file. So does the
//!   word about a conversation it takes over ([`crate::takeover`]).
//! - **Nobody waits for the orchestrator to be ready**, so [`launch`] watches a
//!   resumed one come up: it answers Claude's offer to resume from a summary, and
//!   starts over once if Claude doesn't have the conversation after all.

use std::path::Path;
use std::time::{Duration, Instant};

use shelbi_core::{AgentRunnerSpec, Host, Result, RunnerKind};
use shelbi_state::OrchestratorSession;

use crate::session_backend::{backend, Key, SessionBackend, SessionTarget};
use crate::takeover::Handoff;
use crate::EventDelivery;

/// The first Claude Code with `--system-prompt-snapshot`.
const SNAPSHOT_FLAG_MIN: (u32, u32, u32) = (2, 1, 257);

/// How long [`watch`] follows a resumed orchestrator on its way up. It normally
/// takes a second or two; past this, whoever opened the project gets to see what
/// is on its screen.
const WATCH_LIMIT: Duration = Duration::from_secs(15);
const WATCH_POLL: Duration = Duration::from_millis(100);

/// What Claude prints before it exits on an id it doesn't have.
const NO_CONVERSATION: &str = "No conversation found";

/// The title of the question Claude asks before some long conversations. Its
/// options haven't been seen on a real screen, so it is left for the user.
const RESUME_QUESTION: &str = "Resume this conversation?";

/// How a new conversation's handoff begins.
pub(crate) const HANDOFF_INTRO: &str = "The previous orchestrator session left you this handoff.";

/// The longest handoff that goes in the prompt itself. The prompt is one command
/// line argument, and Windows allows about 32,000 characters for the whole line.
const INLINE_HANDOFF_MAX: usize = 12_000;
/// Where a longer one is put for the orchestrator to read, under its workdir.
const HANDOFF_FILE_REL: &str = ".claude/previous-handoff.md";

/// Whether Shelbi names the conversations of an orchestrator on `runner`. Not
/// when the user's own flags pick one.
///
/// Only Claude's, though Shelbi names a Grok worker's too
/// ([`shelbi_agent::RunnerAdapter::mints_session_ids`]): the flags, the hook and
/// the screens this module goes by are Claude's.
pub(crate) fn names_conversations(runner: &AgentRunnerSpec) -> bool {
    shelbi_agent::RunnerAdapter::for_spec(runner).is_claude() && !shelbi_agent::picks_own_session(runner)
}

/// One orchestrator launch.
pub(crate) struct Slot<'a> {
    pub project: &'a str,
    pub host: &'a Host,
    pub workdir: &'a Path,
    pub runner: &'a AgentRunnerSpec,
    /// Why a conversation comes back, for `events.log`.
    pub why: &'static str,
}

/// The conversation a launch runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Conversation {
    /// A new one. `id` is `None` when it couldn't be recorded, so it won't come
    /// back.
    New { id: Option<String> },
    /// The recorded one, coming back.
    Back { id: String, instructions_changed: bool },
}

impl Conversation {
    pub(crate) fn is_back(&self) -> bool {
        matches!(self, Conversation::Back { .. })
    }

    /// `runner` with the flags that open this conversation.
    pub(crate) fn runner(&self, runner: &AgentRunnerSpec) -> AgentRunnerSpec {
        match self {
            Conversation::New { id: None } => runner.clone(),
            Conversation::New { id: Some(id) } => shelbi_agent::with_session_id(runner, id),
            Conversation::Back { id, instructions_changed } => {
                let mut spec = shelbi_agent::with_resume_id(runner, id);
                if *instructions_changed {
                    spec.flags.extend(["--system-prompt-snapshot".to_string(), "off".to_string()]);
                }
                spec
            }
        }
    }

    /// The first prompt: `bootstrap` for a new conversation, a short note for one
    /// that comes back, and then the handoff.
    pub(crate) fn first_prompt(
        &self,
        bootstrap: &str,
        delivery: EventDelivery,
        handoff: Option<&str>,
        workdir: &Path,
    ) -> String {
        let mut prompt = match self {
            Conversation::New { .. } => bootstrap.to_string(),
            Conversation::Back { instructions_changed, .. } => restart_note(*instructions_changed, delivery),
        };
        let handoff = handoff.map(Handoff::parse).unwrap_or_default();
        if let Some(notes) = &handoff.notes {
            prompt.push_str("\n\n");
            prompt.push_str(&handoff_section(notes, self.is_back(), workdir));
        }
        let back = match self {
            Conversation::New { .. } => None,
            Conversation::Back { id, .. } => Some(id.as_str()),
        };
        if let Some(takeover) = handoff.takeover(back) {
            prompt.push_str("\n\n");
            prompt.push_str(takeover);
        }
        prompt
    }
}

/// What an orchestrator that comes back in its conversation is told.
fn restart_note(instructions_changed: bool, delivery: EventDelivery) -> String {
    let instructions = if instructions_changed {
        "Your instructions have changed since this conversation began. Follow the ones in your system prompt \
         now, also where something earlier in this conversation says otherwise."
    } else {
        "Your instructions still apply."
    };
    let events = match delivery {
        EventDelivery::SelfDrain => {
            "This project uses the heartbeat event system: start your `shelbi events tail --follow` Monitor \
             again, and keep draining and acking the event queue yourself."
        }
        _ => {
            "This project uses awareness event delivery, and the shelbi-awareness plugin is running again: \
             board events reach you on their own, so don't start a Monitor for them and don't drain or ack \
             the event queue."
        }
    };
    format!(
        "Shelbi restarted you (after a crash, a quit, a reboot or a `shelbi reload`). This is the same \
         conversation you were in. {instructions}\n\n\
         Whatever ran inside the old process is gone: background commands, Monitors and subagents. The board \
         may have moved on while you were away, so don't rely on what you remember of it.\n\n\
         Do the first-reply steps in \"Bootstrap on session start\" again now. {events} Then go on with what \
         you were doing."
    )
}

fn handoff_section(handoff: &str, same_conversation: bool, workdir: &Path) -> String {
    let whose = if same_conversation {
        "This is the handoff from just before the restart."
    } else {
        &format!(
            "{HANDOFF_INTRO} Act on it as your own notes, and open your first reply with a short acknowledgement of \
             what you've picked up."
        )
    };
    if handoff.len() > INLINE_HANDOFF_MAX {
        let path = workdir.join(HANDOFF_FILE_REL);
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, handoff));
        match written {
            Ok(()) => return format!("{whose} It is long, so read all of `{HANDOFF_FILE_REL}` before anything else."),
            Err(error) => tracing::warn!(%error, "couldn't write the handoff for the orchestrator to read"),
        }
    }
    format!("{whose}\n\n<system-reminder>\n{}\n</system-reminder>", handoff.trim_end())
}

/// Launch the orchestrator in the conversation [`plan`] picks. `spawn` starts its
/// session; it runs a second time, on a new conversation, when Claude turns out
/// not to have the one asked for.
pub(crate) fn launch(slot: &Slot<'_>, spawn: impl Fn(&Conversation) -> Result<()>) -> Result<()> {
    let conversation = plan(
        slot,
        |id| crate::workspace::session_plan::is_kept(slot.host, slot.workdir, id),
        || crate::workspace::claude_command_version(slot.host, &slot.runner.command),
    );
    relaunch(slot, conversation, spawn, |since| {
        let target = SessionTarget::session(format!("shelbi-{}", slot.project));
        let backend = backend();
        watch(
            WATCH_LIMIT,
            WATCH_POLL,
            || {
                backend
                    .ended_since(slot.host, &target, since)
                    .then(|| backend.final_screen(slot.host, &target).unwrap_or_default())
            },
            || backend.snapshot(slot.host, &target).unwrap_or_default(),
            || {
                if let Err(error) = backend.send_key(slot.host, &target, Key::Enter) {
                    tracing::warn!(project = slot.project, %error, "answering Claude's resume-from-summary offer failed");
                }
            },
        )
    })
}

/// [`launch`] in `conversation`, following a resumed one with `watch`.
fn relaunch(
    slot: &Slot<'_>,
    conversation: Conversation,
    spawn: impl Fn(&Conversation) -> Result<()>,
    watch: impl FnOnce(chrono::DateTime<chrono::Utc>) -> Arrival,
) -> Result<()> {
    let since = chrono::Utc::now();
    spawn(&conversation)?;
    if !conversation.is_back() {
        return Ok(());
    }
    match watch(since) {
        Arrival::Settled => Ok(()),
        Arrival::Refused => spawn(&start_new(slot, "unresumable", "refused")),
        Arrival::Asking => {
            let message = "Claude is asking whether to resume the orchestrator's conversation. Answer it in the \
                           orchestrator's session; it does nothing until then.";
            if let Err(error) = shelbi_state::append_error(slot.project, message, Some("orchestrator")) {
                tracing::warn!(project = slot.project, %error, "append_error failed");
            }
            Ok(())
        }
    }
}

/// Decide the conversation, record it and log it. `kept` asks whether Claude still
/// has a conversation, `version` which Claude it is. Nothing here fails a launch:
/// the worst case is a new conversation.
fn plan(
    slot: &Slot<'_>,
    kept: impl FnOnce(&str) -> Result<bool>,
    version: impl FnOnce() -> Option<(u32, u32, u32)>,
) -> Conversation {
    let recorded = shelbi_state::load_orchestrator_session(slot.project).unwrap_or_else(|error| {
        tracing::warn!(project = slot.project, %error, "reading the orchestrator's recorded session failed");
        None
    });
    let Some((id, session)) = recorded.and_then(|s| Some((s.id.clone()?, s))) else {
        return start_new(slot, "fresh", "start");
    };
    if session.runner != kind(slot) {
        return start_new(slot, "fresh", "runner-changed");
    }
    match kept(&id) {
        Ok(true) => {}
        Ok(false) => return start_new(slot, "unresumable", "transcript-missing"),
        // Claude itself says whether it has it, and that is caught below.
        Err(error) => tracing::warn!(project = slot.project, %error, "trying the orchestrator's conversation anyway"),
    }
    let instructions_changed = changed(&session, instructions_hash(slot.workdir));
    if instructions_changed && version().is_none_or(|v| v < SNAPSHOT_FLAG_MIN) {
        return start_new(slot, "unresumable", "claude-too-old");
    }
    if let Err(error) = shelbi_state::resume_orchestrator_session(slot.project) {
        tracing::warn!(project = slot.project, %error, "recording the orchestrator's launch failed");
    }
    log(slot, "resumed", slot.why);
    Conversation::Back { id, instructions_changed }
}

/// Whether the instructions differ from those the conversation was started with.
/// Not knowing counts as a change: rendering them again is always right.
fn changed(session: &OrchestratorSession, now: Option<String>) -> bool {
    now.is_none() || session.instructions_hash != now
}

fn start_new(slot: &Slot<'_>, status: &str, reason: &str) -> Conversation {
    log(slot, status, reason);
    let begun = shelbi_state::begin_orchestrator_session(slot.project, kind(slot), instructions_hash(slot.workdir));
    let id = begun
        .inspect_err(|error| {
            tracing::warn!(project = slot.project, %error, "recording the orchestrator's session failed; it won't be resumed");
        })
        .ok();
    Conversation::New { id }
}

fn kind(slot: &Slot<'_>) -> RunnerKind {
    shelbi_agent::RunnerAdapter::for_spec(slot.runner).kind()
}

/// Hash of the instructions file the launch passes, which has no handoff in it.
fn instructions_hash(workdir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(workdir.join(crate::ORCH_AGENT_INSTRUCTIONS_REL)).ok()?;
    Some(shelbi_state::content_hash(&text))
}

fn log(slot: &Slot<'_>, status: &str, reason: &str) {
    if let Err(error) = shelbi_state::append_orchestrator_session_event(slot.project, kind(slot), status, reason) {
        tracing::warn!(project = slot.project, %error, "append_orchestrator_session_event failed");
    }
}

/// How a resumed orchestrator came up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrival {
    /// It is in the conversation, or it ended for a reason of its own, which is
    /// for the caller's ready check and the supervisor.
    Settled,
    /// Claude exited: it doesn't have the conversation.
    Refused,
    /// Claude asked [`RESUME_QUESTION`].
    Asking,
}

/// Follow a resumed session until it is known how it came up, or `limit` passes.
/// `ended` is its last screen once it has ended, `screen` what it shows now.
fn watch(
    limit: Duration,
    poll: Duration,
    ended: impl Fn() -> Option<String>,
    screen: impl Fn() -> String,
    press_enter: impl FnOnce(),
) -> Arrival {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Some(last) = ended() {
            return if last.contains(NO_CONVERSATION) { Arrival::Refused } else { Arrival::Settled };
        }
        let screen = screen();
        if crate::ready::is_input_ready(&screen) {
            return Arrival::Settled;
        }
        // The highlighted default is the summary, as for a worker.
        if crate::ready::is_resume_summary_dialog(&screen) {
            press_enter();
            return Arrival::Settled;
        }
        if screen.contains(RESUME_QUESTION) {
            return Arrival::Asking;
        }
        std::thread::sleep(poll);
    }
    Arrival::Settled
}

#[cfg(test)]
#[path = "orchestrator_conversation_tests.rs"]
mod tests;
