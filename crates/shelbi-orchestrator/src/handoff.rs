//! Orchestrator handoff: ask the live orchestrator pane to write its
//! in-flight state to the project's `handoff.md`
//! (`~/.shelbi/projects/<name>/handoff.md`) before Shelbi stops it. Every stop
//! path asks: Quit Shelbi (once per open project, in parallel), Quit Project
//! and `shelbi quit` ([`crate::quit`]), `shelbi reload`, and Settings ▸
//! Restart orchestrator ([`crate::restart_orchestrator`]). A supervisor
//! relaunch after a crash has nobody left to ask, but its launch still claims
//! whatever `handoff.md` is on disk.
//!
//! The launch that starts the next orchestrator instance claims the file and
//! splices it into the new prompt (see
//! [`crate::workspace::deploy_agent_context`]), then deletes it once the new
//! session is up, or restores it if the launch fails. An attach to a live
//! orchestrator never touches it. Handoff is one-shot, not persistent state.
//!
//! Mechanism: for Claude, custom runners, and a one-time migration from a
//! standalone Codex pane, we deliver a request into the orchestrator pane
//! through the shared verified-submit path ([`crate::submit`]) — the same
//! paste-then-separate-Enter-then-confirm-busy sequence the worker nudges use,
//! so the request is actually *submitted* rather than left parked in the
//! composer — and poll the filesystem for the handoff file. Once Codex has a persisted
//! native thread, that thread is the handoff only while the configured runner
//! remains Codex; switching to a non-Codex runner instead runs a guided
//! migration before any pane mutation. Shelbi cannot serialize the native
//! thread through the composer, so it archives the thread marker (leaving the
//! id recoverable) and proceeds with the file-based handoff. Batches still
//! pending in the durable event queue are handed over rather than blocking the
//! switch: their actionable events go into the next orchestrator's handoff and
//! the cursor moves past them, so no board event is silently dropped. A 30s
//! timeout caps legacy handoff waits.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use shelbi_core::{Error, Host, Result};

use crate::session_backend::{backend, SessionBackend, SessionTarget};
use crate::submit::{self, SubmitStatus};

/// Hard cap on how long we'll block a reload/quit waiting for the
/// orchestrator to write its handoff. The orchestrator's response time
/// is dominated by claude's request roundtrip — usually a few seconds —
/// so 30s is generous without being so long that a wedged agent blocks
/// shutdown indefinitely. A missing handoff is degraded but not fatal,
/// so we'd rather time out and proceed than hang.
const HANDOFF_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for a just-launched orchestrator session to bind its socket
/// before sending it the request. A session binds once it has spawned its
/// child, normally within milliseconds; the margin is for a loaded machine.
const BIND_WAIT: Duration = Duration::from_secs(10);

/// How often we re-check disk for the handoff file. Cheap enough at
/// 250ms that the worst-case extra latency over a fast write is well
/// under a second.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Outcome of [`request_orchestrator_handoff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffOutcome {
    /// Codex continuity is owned by its persisted app-server thread. Shelbi
    /// must not paste a handoff request into the visible remote-TUI composer.
    NativeThread,
    /// Orchestrator wrote the file within the timeout. Caller should
    /// proceed; the next launch will claim and splice it.
    Written {
        /// Absolute path of the file the orchestrator just wrote.
        path: PathBuf,
    },
    /// The orchestrator pane isn't running — either it crashed earlier
    /// or it was never bootstrapped. Caller should skip the handoff
    /// step and proceed; the next launch reads whatever (possibly
    /// stale) handoff is already on disk or starts cold.
    PaneNotAlive,
    /// We asked but didn't see the file within [`HANDOFF_TIMEOUT`].
    /// Caller should proceed; the next orchestrator starts cold.
    Timeout,
    /// We couldn't send the request (e.g. tmux send-keys errored
    /// because the pane id disappeared between the alive check and
    /// the send). Caller should proceed; same degradation as Timeout.
    SendFailed { reason: String },
    /// The request text was delivered but we couldn't confirm the orchestrator
    /// actually *submitted* it within the bounded verify window — the text is
    /// still parked in the composer, or no busy signal appeared. This is the
    /// classic paste/Enter race symptom (the same class the worker-nudge
    /// verified-submit path closes): rather than block the full file-poll
    /// timeout on a message the orchestrator never accepted, we fail fast.
    /// Caller should proceed; the next orchestrator starts cold.
    SubmitUnconfirmed { detail: String },
    /// A provider switch went on without asking, or stopped waiting. The next
    /// session is told there is no handoff.
    Skipped(SkipReason),
    /// A provider switch had no need to ask: the next session reads what Shelbi
    /// saved of this one's conversation ([`crate::takeover`]).
    Conversation {
        /// The saved file, on the machine the session runs on.
        path: PathBuf,
    },
}

/// Why a provider switch went without the outgoing session's handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The session is out of usage ([`crate::session_limit`]), so it can't
    /// write one.
    UsageLimit,
    /// The user chose Switch without handoff.
    ByUser,
}

impl HandoffOutcome {
    /// Short, stable token for the `events.log` handoff line. Kept terse and
    /// hyphen-joined so a hub-global tail can filter on it.
    pub fn event_token(&self) -> &'static str {
        match self {
            HandoffOutcome::NativeThread => "native-thread",
            HandoffOutcome::Written { .. } => "written",
            HandoffOutcome::PaneNotAlive => "pane-not-alive",
            HandoffOutcome::Timeout => "timeout",
            HandoffOutcome::SendFailed { .. } => "send-failed",
            HandoffOutcome::SubmitUnconfirmed { .. } => "unconfirmed",
            HandoffOutcome::Skipped(SkipReason::UsageLimit) => "skipped-usage-limit",
            HandoffOutcome::Skipped(SkipReason::ByUser) => "skipped-by-user",
            HandoffOutcome::Conversation { .. } => "conversation",
        }
    }

    /// The extra context to log alongside the token: the written path, the
    /// send-error reason, or the submission-verification detail. `-` when the
    /// outcome carries nothing more to say.
    pub fn event_detail(&self) -> String {
        match self {
            HandoffOutcome::Written { path } | HandoffOutcome::Conversation { path } => path.display().to_string(),
            HandoffOutcome::SendFailed { reason } => reason.clone(),
            HandoffOutcome::SubmitUnconfirmed { detail } => detail.clone(),
            HandoffOutcome::NativeThread
            | HandoffOutcome::PaneNotAlive
            | HandoffOutcome::Timeout
            | HandoffOutcome::Skipped(_) => "-".to_string(),
        }
    }
}

/// Ask the live orchestrator pane to write the project's `handoff.md`, then
/// poll for the file to appear
/// up to [`HANDOFF_TIMEOUT`].
///
/// A project-matching persisted native Codex thread returns
/// [`HandoffOutcome::NativeThread`] before any tmux lookup or write. A Codex
/// pane without that state is an old standalone pane and gets the existing
/// one-time best-effort handoff so an install/reload can migrate its context.
///
/// Idempotent and best-effort: any stale handoff file from a previous
/// run is removed before the request goes out so we don't false-
/// positive on a leftover. The session-env lookup is the same
/// `SHELBI_PANE_orch` that `ensure_dashboard` pins at bootstrap, so
/// missing-env reads `PaneNotAlive` rather than guessing the pane by
/// position.
///
/// The caller (reload, quit_project, quit_shelbi) is responsible for
/// proceeding with the rest of its teardown regardless of which
/// outcome variant comes back — every variant of [`HandoffOutcome`] is
/// "okay to proceed" semantics, distinguished only for logging.
///
/// An `Err` is different: the runner-transition preflight refused, or the project
/// can't be resolved. The replacement launch runs the same checks and would fail
/// the same way, so a caller replacing the orchestrator must stop before it kills
/// the live one.
pub fn request_orchestrator_handoff(project_name: &str) -> Result<HandoffOutcome> {
    request_orchestrator_handoff_unless(project_name, None, &|| None)
}

/// [`request_orchestrator_handoff`] for a provider switch. `live` is the runner
/// the session was launched on, since the switch has already saved the next one
/// (`None`: what the settings name). `skip` is asked before the request goes
/// out and while the file is waited for; once it gives a reason there is no
/// handoff, and any left on disk is dropped so the next session can't take an
/// older one for this one's. The runner-transition preflight runs either way.
pub(crate) fn request_orchestrator_handoff_unless(
    project_name: &str,
    live: Option<shelbi_core::RunnerKind>,
    skip: &dyn Fn() -> Option<SkipReason>,
) -> Result<HandoffOutcome> {
    let outcome = request_orchestrator_handoff_inner(project_name, live, skip)?;
    if let HandoffOutcome::Skipped(reason) = outcome {
        let _ = shelbi_state::discard_orchestrator_handoff(project_name);
        if let Err(e) = shelbi_state::append_orchestrator_handoff_carryover(project_name, &no_handoff_note(reason)) {
            tracing::warn!(project = project_name, error = %e, "couldn't tell the next orchestrator there's no handoff");
        }
    }
    // Make the whole handoff flow diagnosable post-hoc — it used to be
    // invisible in `events.log`. Best-effort: a logging failure must never
    // change the teardown/reload verdict the caller is about to act on.
    let _ = shelbi_state::append_handoff_event(
        project_name,
        outcome.event_token(),
        &outcome.event_detail(),
    );
    Ok(outcome)
}

/// The live orchestrator's conversation is saved, so a provider switch asks it
/// for nothing: leave word of that for the next one instead. The
/// runner-transition preflight runs as it does before a request, and a Codex
/// thread that carries on needs no word. `Err` is the preflight's refusal.
pub(crate) fn hand_over_conversation(project_name: &str, takeover: &crate::takeover::Takeover) -> Result<HandoffOutcome> {
    let outcome = if validate_configured_orchestrator_transition(project_name)? {
        HandoffOutcome::NativeThread
    } else {
        // An older one still on disk isn't this session's.
        let _ = shelbi_state::discard_orchestrator_handoff(project_name);
        crate::takeover::leave_for_orchestrator(project_name, takeover)?;
        HandoffOutcome::Conversation { path: takeover.path.clone() }
    };
    let _ = shelbi_state::append_handoff_event(project_name, outcome.event_token(), &outcome.event_detail());
    Ok(outcome)
}

/// What the next orchestrator reads in place of a skipped handoff.
fn no_handoff_note(reason: SkipReason) -> String {
    let why = match reason {
        SkipReason::UsageLimit => "it was out of usage",
        SkipReason::ByUser => "the user chose to go on without one",
    };
    format!(
        "## No handoff from the previous orchestrator\n\n\
         The previous orchestrator session was switched to another provider or model without writing a handoff: \
         {why}. Nothing here says what it was doing. Start from the board (`shelbi issue list`, `shelbi workspace \
         list`), the recent events and the docs. If the user refers to something you can't find there, ask them."
    )
}

fn request_orchestrator_handoff_inner(
    project_name: &str,
    live: Option<shelbi_core::RunnerKind>,
    skip: &dyn Fn() -> Option<SkipReason>,
) -> Result<HandoffOutcome> {
    // The native thread is the handoff only for a same-runner Codex reload.
    // A Codex -> Claude/custom switch cannot use composer transport, so the
    // shared preflight instead hands the durable queue over, archives the
    // thread marker and returns `false`, letting the caller fall through to the
    // file-based handoff.
    if validate_configured_orchestrator_transition(project_name)? {
        return Ok(HandoffOutcome::NativeThread);
    }

    if let Some(reason) = skip() {
        return Ok(HandoffOutcome::Skipped(reason));
    }

    // What the live session runs on: its own override (a provider switch for
    // this session only) on top of the configured runner.
    let profile = match live {
        Some(kind) => submit::SubmitProfile::for_kind(kind),
        None => {
            let project = shelbi_state::session_runner::load_orchestrator_project(project_name)?;
            let runner = project
                .runner(&project.orchestrator.runner)
                .ok_or_else(|| Error::UnknownRunner(project.orchestrator.runner.clone()))?;
            submit::SubmitProfile::for_runner(runner)
        }
    };

    // The orchestrator runs as the `<project>/orch` session; deliver the
    // handoff request into it. A dead/absent session reads `PaneNotAlive`.
    let target = SessionTarget::session(format!("shelbi-{project_name}"));
    if !backend().probe(&Host::Local, &target, None).is_alive() {
        return Ok(HandoffOutcome::PaneNotAlive);
    }
    // The probe counts a session still binding its socket as alive, and a launch
    // with no handoff to protect returns before that bind, so a reload or quit
    // right after a launch would otherwise connect to a socket that isn't there
    // yet and skip the handoff (`flaky-reload-handoff`).
    if !backend().wait_bound(&Host::Local, &target, BIND_WAIT).is_alive() {
        return Ok(HandoffOutcome::PaneNotAlive);
    }

    let handoff_path = shelbi_state::orchestrator_handoff_path(project_name)?;
    // Sweep any stale handoff so the poll below only ever sees a fresh
    // write from the request we're about to send. Best-effort — a
    // missing file is fine; a permissions error is rare and the caller
    // would degrade to a stale-handoff ingest, which is the documented
    // fallback anyway.
    let _ = shelbi_state::discard_orchestrator_handoff(project_name);

    let request = handoff_request_message(&handoff_path);
    // Deliver AND verify the submission through the shared verified-submit path
    // the worker nudges use: the Enter is sent as a separate key event after a
    // settle, then we confirm the orchestrator actually went busy (retrying
    // Enter once), rather than trusting the delivery call's own exit.
    let baseline = submit::PaneBaseline::capture(&Host::Local, &target, profile);
    // An orchestrator that never accepts the message fails fast here; don't burn
    // the full file-poll timeout waiting on a write that will never come.
    if let Some(outcome) = send_handoff_request(&Host::Local, &target, &request, &baseline, skip) {
        return Ok(outcome);
    }

    let deadline = Instant::now() + HANDOFF_TIMEOUT;
    while Instant::now() < deadline {
        // An orchestrator still running on pre-upgrade instructions may write
        // the old location; the migration moves that into place.
        let _ = shelbi_state::migrate_legacy_orchestrator_handoff(project_name);
        if handoff_path.exists() {
            return Ok(HandoffOutcome::Written { path: handoff_path });
        }
        if let Some(reason) = skip() {
            return Ok(HandoffOutcome::Skipped(reason));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(HandoffOutcome::Timeout)
}

/// Type a handoff `request` into a session and confirm it was submitted.
/// `Some` when there's no handoff to wait for: it didn't go through, or `skip`
/// said to go on without one.
pub(crate) fn send_handoff_request(
    host: &Host,
    target: &SessionTarget,
    request: &str,
    baseline: &submit::PaneBaseline,
    skip: &dyn Fn() -> Option<SkipReason>,
) -> Option<HandoffOutcome> {
    let skipped = std::cell::Cell::new(None);
    let give_up = || {
        if skipped.get().is_none() {
            skipped.set(skip());
        }
        skipped.get().is_some()
    };
    let status = match submit::send_verified_until(host, target, request, baseline, give_up) {
        Ok(status) => status,
        Err(e) => return Some(HandoffOutcome::SendFailed { reason: e.to_string() }),
    };
    if let Some(reason) = skipped.get() {
        return Some(HandoffOutcome::Skipped(reason));
    }
    submit_failure(status).map(|outcome| skip().map_or(outcome, HandoffOutcome::Skipped))
}

/// The handoff outcome a verified submit that never went through reads as,
/// or `None` when it was submitted (or delivered to a runner Shelbi can't
/// verify) and the caller should wait for the file.
fn submit_failure(status: SubmitStatus) -> Option<HandoffOutcome> {
    match classify_submit(status) {
        SubmitOutcome::PollForFile => None,
        SubmitOutcome::FailFast(outcome) => Some(outcome),
    }
}

/// What to do after the verified-submit verdict comes back.
enum SubmitOutcome {
    /// The message submitted (or was delivered to a runner we can't verify) —
    /// poll the filesystem for the handoff file.
    PollForFile,
    /// The message never submitted — return this outcome immediately rather
    /// than waiting the full file-poll timeout.
    FailFast(HandoffOutcome),
}

/// Map a [`SubmitStatus`] to whether the handoff should proceed to the file
/// poll or fail fast. A confirmed submit — or a delivery-only runner whose UI
/// Shelbi can't inspect — proceeds; a stuck/unconfirmable submit fails fast so
/// teardown stays bounded and the failure is surfaced instead of masquerading
/// as a plain timeout.
fn classify_submit(status: SubmitStatus) -> SubmitOutcome {
    match status {
        SubmitStatus::Submitted { .. } | SubmitStatus::DeliveredUnverified { .. } => {
            SubmitOutcome::PollForFile
        }
        SubmitStatus::StillInBox => SubmitOutcome::FailFast(HandoffOutcome::SubmitUnconfirmed {
            detail: "still-in-box".to_string(),
        }),
        SubmitStatus::Unconfirmed => SubmitOutcome::FailFast(HandoffOutcome::SubmitUnconfirmed {
            detail: "unconfirmed".to_string(),
        }),
        // The guard passed to `send_verified` here is always-true, so this is
        // unreachable in practice; treat it as an unconfirmed submit rather
        // than silently polling.
        SubmitStatus::EligibilityRevoked => {
            SubmitOutcome::FailFast(HandoffOutcome::SubmitUnconfirmed {
                detail: "eligibility-revoked".to_string(),
            })
        }
    }
}

/// Validate continuity between the live orchestrator and the runner currently
/// selected in project configuration.
///
/// Returns `true` when an active native Codex thread supplies same-runner
/// continuity, and `false` for legacy/standalone panes that use the file-based
/// handoff. Switching from a native Codex thread to a non-Codex runner is
/// migrated in place: the durable queue is handed over and the thread marker
/// archived, so the switch always proceeds.
pub(crate) fn validate_configured_orchestrator_transition(project_name: &str) -> Result<bool> {
    // The runner the next launch starts: the session override, if one is set.
    let project = shelbi_state::session_runner::load_orchestrator_project(project_name)?;
    let runner = project
        .runner(&project.orchestrator.runner)
        .ok_or_else(|| Error::UnknownRunner(project.orchestrator.runner.clone()))?;
    validate_orchestrator_runner_transition(
        project_name,
        &project.orchestrator.runner,
        &runner.command,
    )
}

/// Validate the exact runner already selected for an imminent launch.
///
/// Callers must pass the captured runner rather than reloading configuration:
/// otherwise a concurrent config edit could validate Codex while stale
/// non-Codex argv is about to be started.
pub(crate) fn validate_orchestrator_runner_transition(
    project_name: &str,
    runner_name: &str,
    runner_command: &str,
) -> Result<bool> {
    let native_active = crate::wake::has_persisted_codex_thread(project_name)?;
    // A stale marker (`native_active: false`) is invisible to
    // `has_persisted_codex_thread` but still needs archiving on a switch, so
    // probe the file directly when the active check comes back negative.
    let thread_file_present =
        native_active || crate::wake::persisted_codex_thread_file_exists(project_name)?;
    match classify_runner_transition(thread_file_present, native_active, runner_command) {
        RunnerTransition::NativeContinuity => Ok(true),
        RunnerTransition::LegacyProceed => Ok(false),
        RunnerTransition::MigrateToLegacy => {
            migrate_native_thread_to_legacy(project_name, runner_name, runner_command)?;
            Ok(false)
        }
    }
}

/// Decision for an imminent orchestrator launch, given the persisted Codex
/// thread state and the runner argv about to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerTransition {
    /// Same-runner Codex reload: the live native thread is the handoff.
    NativeContinuity,
    /// Legacy/cold path with no native thread marker to migrate.
    LegacyProceed,
    /// Native thread marker (active, or stale with `native_active: false`) with
    /// a non-Codex target: hand the durable queue over, archive the marker, then
    /// proceed with the file-based handoff.
    MigrateToLegacy,
}

fn classify_runner_transition(
    thread_file_present: bool,
    native_active: bool,
    runner_command: &str,
) -> RunnerTransition {
    if shelbi_agent::RunnerAdapter::for_command(runner_command).is_codex() {
        // Codex target: an active thread carries same-runner continuity; an
        // inactive or missing marker is a fresh/cold start that
        // `open_owned_thread` handles without our help.
        return if native_active {
            RunnerTransition::NativeContinuity
        } else {
            RunnerTransition::LegacyProceed
        };
    }
    // Non-Codex target: any thread marker must be archived before the switch,
    // including a stale one — leaving it would let a later Codex reload resume a
    // thread the user has moved on from.
    if thread_file_present {
        RunnerTransition::MigrateToLegacy
    } else {
        RunnerTransition::LegacyProceed
    }
}

/// Guided native-to-legacy migration. It never refuses: the Codex event queue
/// is handed over ([`crate::wake::hand_over_codex_queue`]), so the actionable
/// events the Codex orchestrator never confirmed reach the new runner through
/// its handoff and the cursor moves past them, and then the thread marker is
/// archived so its id stays recoverable and a later switch back to Codex opens
/// a fresh thread instead of resuming this one. Changing runners is a setting
/// and a restart; the user never has to know the queue exists.
fn migrate_native_thread_to_legacy(
    project_name: &str,
    runner_name: &str,
    runner_command: &str,
) -> Result<()> {
    if let Some(handover) = crate::wake::hand_over_codex_queue(project_name, runner_name)? {
        tracing::info!(
            project = project_name,
            runner = runner_name,
            command = runner_command,
            batches = handover.batches,
            actionable = handover.actionable_events,
            "handed the Codex event queue over to the new orchestrator runner"
        );
    }
    if let Some(archived) = crate::wake::archive_persisted_codex_thread(project_name)? {
        tracing::info!(
            project = project_name,
            archived = %archived.display(),
            "archived native Codex thread marker for runner switch"
        );
    }
    Ok(())
}

/// Whether a persisted, active native thread supplies same-runner continuity.
/// Retained as a named predicate for the wake-module tests that assert the
/// migration boundary; the launch guards now route through
/// [`classify_runner_transition`].
#[cfg(test)]
pub(crate) fn uses_native_thread_continuity(persisted_native_thread: bool) -> bool {
    persisted_native_thread
}

/// Text we type into the orchestrator's input. Phrased so the agent
/// knows exactly what to do without re-reading its instructions —
/// the prompt parts that the orchestrator's bundled `instructions.md`
/// `## Handoff` section also references are mirrored here so a user
/// who customized that section still gets a sensible request.
///
/// It names the file both ways: `handoff.md` relative to the workdir (what the
/// instructions say) and its absolute path, so an orchestrator whose prompt
/// still carries a pre-upgrade path, or that has `cd`'d elsewhere, writes the
/// one file Shelbi polls.
fn handoff_request_message(path: &std::path::Path) -> String {
    format!(
        "[shelbi handoff request] The orchestrator pane is about to be \
         stopped or restarted. Per the `## Handoff` section of your instructions, \
         write `{rel}` in your workdir (`{abs}`) covering in-flight \
         decisions, what you're watching for, recent context the next \
         instance should know, and anything the user asked but you \
         haven't fully answered. Free-form prose, markdown. Don't do \
         anything else — once the file lands, this pane will be torn \
         down.",
        rel = shelbi_state::ORCHESTRATOR_HANDOFF_REL,
        abs = path.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;



    fn project_with_runner(name: &str, command: &str) -> shelbi_core::Project {
        shelbi_core::Project { session: Default::default(),
            name: "demo".into(),
            label: None,
            display_name: None,
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            orchestrator: shelbi_core::OrchestratorSpec::new(name),
            agent_runners: std::collections::BTreeMap::from([(
                name.into(),
                shelbi_core::AgentRunnerSpec {
                    command: command.into(),
                    flags: vec![],
                    prompt_injection: None,
                    dialog_signatures: vec![],
                    integration: None,
                },
            )]),
            github_url: None,
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: None,
            zen: shelbi_core::ZenConfig::default(),
            heartbeat: shelbi_core::HeartbeatConfig::default(),
            git: shelbi_core::GitConfig::default(),
            review: shelbi_core::ReviewConfig::default(),
            repo: "/tmp/demo".into(),
            machines: Vec::new(),
            editor: None,
            workspaces: Vec::new(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        }
    }

    #[test]
    fn handoff_request_message_names_the_relative_path() {
        // The request must point the orchestrator at `handoff.md` in its
        // workdir (the project's state root) so a user who customized their
        // instructions still gets a sensible ask.
        let msg = handoff_request_message(std::path::Path::new("/home/u/.shelbi/projects/p/handoff.md"));
        assert!(msg.contains("write `handoff.md`"), "request missing handoff path: {msg}");
        assert!(msg.contains("`/home/u/.shelbi/projects/p/handoff.md`"), "{msg}");
        assert!(!msg.contains("agents/orchestrator"), "request names the old path: {msg}");
        // And mentions the section name so the agent knows which prompt
        // policy to follow if there's any ambiguity.
        assert!(msg.contains("Handoff"), "request missing section: {msg}");
    }



    #[test]
    fn handoff_outcome_variants_distinguish_proceed_reasons() {
        // No semantic assertions here — the variants are an enum we
        // only ever match on for logging. This test just locks in
        // PartialEq so the call sites can match cleanly.
        let written = HandoffOutcome::Written {
            path: PathBuf::from("/tmp/handoff.md"),
        };
        assert_eq!(written, written.clone());
        assert_ne!(written, HandoffOutcome::Timeout);
        assert_ne!(HandoffOutcome::PaneNotAlive, HandoffOutcome::Timeout);
        assert_ne!(HandoffOutcome::NativeThread, HandoffOutcome::Timeout);
    }

    #[test]
    fn classify_submit_polls_on_confirmed_or_unverified_and_fails_fast_when_stuck() {
        // A confirmed submit (either window) proceeds to the file poll.
        assert!(matches!(
            classify_submit(SubmitStatus::Submitted {
                detail: "busy_observed"
            }),
            SubmitOutcome::PollForFile
        ));
        // A delivery-only runner we can't inspect still proceeds — best-effort,
        // exactly as the pre-verification handoff did.
        assert!(matches!(
            classify_submit(SubmitStatus::DeliveredUnverified {
                detail: "verification_unsupported"
            }),
            SubmitOutcome::PollForFile
        ));
        // Text visibly parked in the composer after the retry Enter is the
        // race symptom — fail fast to a bounded `unconfirmed`, not a full
        // file-poll timeout.
        match classify_submit(SubmitStatus::StillInBox) {
            SubmitOutcome::FailFast(HandoffOutcome::SubmitUnconfirmed { detail }) => {
                assert_eq!(detail, "still-in-box");
            }
            _ => panic!("StillInBox must fail fast to an unconfirmed outcome"),
        }
        // No signal at all is likewise unconfirmed.
        assert!(matches!(
            classify_submit(SubmitStatus::Unconfirmed),
            SubmitOutcome::FailFast(HandoffOutcome::SubmitUnconfirmed { .. })
        ));
    }

    #[test]
    fn event_token_and_detail_cover_every_outcome() {
        // The events.log line the teardown/reload paths emit must have a stable
        // token per outcome so a hub-global tail can filter on it.
        assert_eq!(HandoffOutcome::NativeThread.event_token(), "native-thread");
        assert_eq!(HandoffOutcome::PaneNotAlive.event_token(), "pane-not-alive");
        assert_eq!(HandoffOutcome::Timeout.event_token(), "timeout");
        assert_eq!(
            HandoffOutcome::SendFailed {
                reason: "boom".into()
            }
            .event_token(),
            "send-failed"
        );
        let written = HandoffOutcome::Written {
            path: PathBuf::from("/tmp/handoff.md"),
        };
        assert_eq!(written.event_token(), "written");
        assert_eq!(written.event_detail(), "/tmp/handoff.md");
        // Detail carries the reason / verification note verbatim (the sink
        // sanitizes whitespace) and `-` when there's nothing extra.
        assert_eq!(
            HandoffOutcome::SendFailed {
                reason: "pane gone".into()
            }
            .event_detail(),
            "pane gone"
        );
        assert_eq!(
            HandoffOutcome::SubmitUnconfirmed {
                detail: "still-in-box".into()
            }
            .event_token(),
            "unconfirmed"
        );
        assert_eq!(HandoffOutcome::Timeout.event_detail(), "-");
    }

    #[test]
    fn classify_routes_each_runner_transition() {
        // Active native thread + a Codex target is same-runner continuity.
        assert_eq!(
            classify_runner_transition(true, true, "codex"),
            RunnerTransition::NativeContinuity
        );
        assert_eq!(
            classify_runner_transition(true, true, "/opt/codex/bin/codex"),
            RunnerTransition::NativeContinuity
        );
        // Active native thread + a non-Codex target migrates instead of erroring.
        assert_eq!(
            classify_runner_transition(true, true, "claude"),
            RunnerTransition::MigrateToLegacy
        );
        // A stale marker (present but inactive) still gets archived on a switch.
        assert_eq!(
            classify_runner_transition(true, false, "claude"),
            RunnerTransition::MigrateToLegacy
        );
        // No marker at all: nothing to migrate on either target.
        assert_eq!(
            classify_runner_transition(false, false, "claude"),
            RunnerTransition::LegacyProceed
        );
        // Inactive/missing marker + Codex target is a fresh cold start.
        assert_eq!(
            classify_runner_transition(false, false, "codex"),
            RunnerTransition::LegacyProceed
        );
    }

    /// Install `SHELBI_HOME` for the duration of a closure, restoring the prior
    /// value afterward. Serialized by `test_lock` because it mutates env.
    fn with_temp_home(body: impl FnOnce(&std::path::Path)) {
        let _lock = crate::test_lock::acquire();
        let previous_home = std::env::var_os("SHELBI_HOME");
        let temp = tempfile::tempdir().unwrap();
        std::env::set_var("SHELBI_HOME", temp.path());
        body(temp.path());
        match previous_home {
            Some(home) => std::env::set_var("SHELBI_HOME", home),
            None => std::env::remove_var("SHELBI_HOME"),
        }
    }

    fn write_thread_marker(native_active: bool) -> PathBuf {
        let project_dir = shelbi_state::project_dir("demo").unwrap();
        fs::create_dir_all(&project_dir).unwrap();
        let state_path = project_dir.join("codex-thread.json");
        fs::write(
            &state_path,
            format!(
                r#"{{"version":1,"project":"demo","thread_id":"thread-owned","bootstrap_generation":3,"native_active":{native_active}}}"#,
            ),
        )
        .unwrap();
        state_path
    }

    fn archived_marker(project_dir: &std::path::Path) -> Option<PathBuf> {
        fs::read_dir(project_dir)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("codex-thread.json.archived-"))
            })
    }

    #[test]
    fn active_native_switch_with_drained_queue_archives_and_proceeds() {
        with_temp_home(|_| {
            shelbi_state::save_project(&project_with_runner("codex", "codex")).unwrap();
            let state_path = write_thread_marker(true);
            let project_dir = state_path.parent().unwrap().to_path_buf();

            // Same-runner reload is still native continuity, untouched.
            assert_eq!(
                request_orchestrator_handoff("demo").unwrap(),
                HandoffOutcome::NativeThread,
            );

            // Switch to Claude: no pending queue, so it migrates and proceeds.
            shelbi_state::save_project(&project_with_runner("claude", "claude")).unwrap();
            assert!(
                !validate_configured_orchestrator_transition("demo").unwrap(),
                "a drained native thread must migrate to the file-based handoff"
            );
            assert!(!state_path.exists(), "the live marker should be archived");
            assert!(
                archived_marker(&project_dir).is_some(),
                "an archived marker must remain for recovery"
            );
            assert!(!crate::wake::has_persisted_codex_thread("demo").unwrap());

            // Idempotent: a second preflight has nothing left to archive.
            assert!(!validate_configured_orchestrator_transition("demo").unwrap());
        });
    }

    #[test]
    fn stale_inactive_marker_is_archived_immediately() {
        with_temp_home(|_| {
            shelbi_state::save_project(&project_with_runner("claude", "claude")).unwrap();
            let state_path = write_thread_marker(false);
            let project_dir = state_path.parent().unwrap().to_path_buf();

            assert!(
                !validate_configured_orchestrator_transition("demo").unwrap(),
                "an inactive marker must never block a switch"
            );
            assert!(!state_path.exists());
            assert!(archived_marker(&project_dir).is_some());
        });
    }

    /// The wedged queue from 2026-12-07: a head batch delivered to the Codex
    /// thread and never acknowledged (status chatter plus a failed job), an
    /// actionable batch behind it, and a quiet one.
    const STUCK_HEAD: &[&str] = &[
        "2026-12-07T14:20:00Z project=demo docs_status=syncing",
        "2026-12-07T14:20:05Z project=demo docs_status=synced",
        "2026-12-07T14:21:00Z project=demo job id=j968 status=failed exit=1 label=\"cargo test\"",
    ];
    const PENDING_READY: &[&str] =
        &["2026-12-07T14:30:00Z project=demo task=fix-login backlog -> ready to_category=ready"];
    const QUIET_TAIL: &[&str] = &["2026-12-07T14:40:00Z project=demo docs_status=synced"];

    fn seed_stuck_queue() -> Vec<String> {
        crate::wake::seed_codex_queue(
            "demo",
            &[
                crate::wake::SeedBatch {
                    from: 0,
                    through: 300,
                    lines: STUCK_HEAD,
                    delivered_to: Some("thread-owned"),
                },
                crate::wake::SeedBatch {
                    from: 300,
                    through: 400,
                    lines: PENDING_READY,
                    delivered_to: None,
                },
                crate::wake::SeedBatch {
                    from: 400,
                    through: 450,
                    lines: QUIET_TAIL,
                    delivered_to: None,
                },
            ],
        )
        .unwrap()
    }

    fn events_log() -> String {
        fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default()
    }

    #[test]
    fn stuck_queue_is_handed_over_and_the_switch_to_claude_proceeds() {
        with_temp_home(|_| {
            shelbi_state::save_project(&project_with_runner("codex", "codex")).unwrap();
            let state_path = write_thread_marker(true);
            let project_dir = state_path.parent().unwrap().to_path_buf();
            let ids = seed_stuck_queue();
            assert_eq!(shelbi_state::read_or_initialize_event_cursor("demo").unwrap(), 0);
            assert_eq!(
                crate::wake::pending_codex_delivery_ids("demo").unwrap(),
                ids[..2].to_vec(),
                "the stuck head and the ready batch are pending"
            );

            // Switch to Claude: the launch preflight proceeds instead of refusing.
            shelbi_state::save_project(&project_with_runner("claude", "claude")).unwrap();
            assert!(!validate_configured_orchestrator_transition("demo").unwrap());

            // The cursor ends past every batch, so the new runner's feed won't
            // deliver them again, and nothing is left pending.
            assert_eq!(shelbi_state::read_or_initialize_event_cursor("demo").unwrap(), 450);
            assert!(crate::wake::pending_codex_delivery_ids("demo").unwrap().is_empty());

            // The thread and the queue are archived, both recoverable.
            assert!(!state_path.exists());
            assert!(archived_marker(&project_dir).is_some());
            assert!(!project_dir.join("codex-event-queue.json").exists());
            let archived_queue = fs::read_dir(&project_dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .find(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("codex-event-queue.json.archived-")
                })
                .expect("the queue is archived");
            assert!(fs::read_to_string(archived_queue.path()).unwrap().contains(&ids[0]));

            // The outgoing orchestrator's own handoff request clears and
            // rewrites handoff.md; the carryover must survive that.
            assert_eq!(
                request_orchestrator_handoff("demo").unwrap(),
                HandoffOutcome::PaneNotAlive
            );
            fs::write(project_dir.join("handoff.md"), "Watching fix-login.\n").unwrap();

            // The launch claims both: the new orchestrator's prompt names the
            // actionable events, and only those.
            let claim = shelbi_state::claim_orchestrator_handoff("demo").unwrap().unwrap();
            let text = claim.contents().to_string();
            assert!(text.starts_with("Watching fix-login."), "{text}");
            assert!(text.contains("## Events the previous orchestrator never confirmed"), "{text}");
            assert!(text.contains("`claude`"), "{text}");
            assert!(text.contains("job id=j968 status=failed"), "{text}");
            assert!(text.contains("task=fix-login backlog -> ready"), "{text}");
            assert!(!text.contains("docs_status"), "status chatter stays out: {text}");
            assert!(text.contains("2 were actionable (1 job_done, 1 task_transition)"), "{text}");
            claim.commit();
            assert!(!shelbi_state::orchestrator_handoff_carryover_path("demo").unwrap().exists());

            let log = events_log();
            assert!(
                log.contains("project=demo event-queue action=handed-over batches=3 actionable=2 cursor=0-450 runner=claude"),
                "{log}"
            );
        });
    }

    #[test]
    fn switching_back_to_codex_opens_no_stale_thread() {
        with_temp_home(|_| {
            shelbi_state::save_project(&project_with_runner("codex", "codex")).unwrap();
            let state_path = write_thread_marker(true);
            let project_dir = state_path.parent().unwrap().to_path_buf();
            seed_stuck_queue();
            // Earlier switch attempts left several archived markers behind.
            for stamp in ["1796736058", "20261208-072732", "20261208-081120"] {
                fs::write(
                    project_dir.join(format!("codex-thread.json.archived-{stamp}")),
                    r#"{"version":1,"project":"demo","thread_id":"old","bootstrap_generation":1,"native_active":true}"#,
                )
                .unwrap();
            }

            shelbi_state::save_project(&project_with_runner("claude", "claude")).unwrap();
            assert!(!validate_configured_orchestrator_transition("demo").unwrap());

            // Back to Codex: a cold start, with no live marker to resume and no
            // queue left to replay. None of the archives is picked up.
            shelbi_state::save_project(&project_with_runner("codex", "codex")).unwrap();
            assert!(!validate_configured_orchestrator_transition("demo").unwrap());
            assert!(!state_path.exists());
            assert!(!crate::wake::has_persisted_codex_thread("demo").unwrap());
            assert!(crate::wake::codex_integration_health("demo").unwrap().is_none());
            assert!(crate::wake::pending_codex_delivery_ids("demo").unwrap().is_empty());
            let archives = fs::read_dir(&project_dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| {
                    entry.file_name().to_string_lossy().starts_with("codex-thread.json.archived-")
                })
                .count();
            assert!(archives >= 4, "every archive stays recoverable ({archives})");
        });
    }

    #[test]
    fn captured_non_codex_argv_is_not_authorized_by_later_config() {
        with_temp_home(|_| {
            // Marker + Codex config, but a caller already captured Claude argv.
            shelbi_state::save_project(&project_with_runner("codex", "codex")).unwrap();
            let state_path = write_thread_marker(true);
            let project_dir = state_path.parent().unwrap().to_path_buf();
            crate::wake::seed_pending_codex_batch("demo", 4, 42).unwrap();

            // The immediate launch guard validates captured argv, not a freshly
            // reloaded config value: the captured Claude launch runs the
            // migration even though config still reads Codex.
            assert!(!validate_orchestrator_runner_transition(
                "demo",
                "captured-claude",
                "/opt/claude/bin/claude",
            )
            .unwrap());
            assert!(!state_path.exists(), "the marker is archived for the captured runner");
            assert!(archived_marker(&project_dir).is_some());
            assert!(crate::wake::pending_codex_delivery_ids("demo").unwrap().is_empty());
        });
    }
}
