use super::*;
use shelbi_proto::control::{SwitchScope, SwitchSession};
use crate::settings::agents::fixture::Home;

const PROJECT: &str = "osw";

fn home(tag: &str) -> Home {
    let lock = crate::test_env::ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Home::new(&format!("osw-{tag}"), PROJECT, lock)
}

fn loaded() -> SwitchState {
    let mut state = SwitchState::new(PROJECT);
    state.loaded(AgentsConfig::load(PROJECT).map_err(|e| e.to_string()));
    assert!(state.is_loaded(), "{:?}", state.model().error);
    state
}

#[test]
fn the_chip_names_the_runner_and_model_the_orchestrator_runs_on() {
    assert_eq!(chip_label(RunnerKind::Claude, Some("opus")), "Claude Code · Opus");
    assert_eq!(chip_label(RunnerKind::Codex, Some("gpt-5")), "Codex · GPT-5");
    assert_eq!(chip_label(RunnerKind::Codex, None), "Codex");
    assert_eq!(chip_label(RunnerKind::OpenCode, Some("anthropic/claude-sonnet-5-5")), "OpenCode · anthropic/claude-sonnet-5-5");

    let _home = home("chip");
    let unread = SwitchState::new(PROJECT);
    assert_eq!(unread.model().chip, None);
    assert!(unread.model().loading);
    let state = loaded();
    let (runner, model) = state.current().unwrap();
    assert_eq!(runner, RunnerKind::Claude);
    assert_eq!(state.model().chip, Some(chip_label(runner, model.as_deref())));
}

/// The session a client attached to can run another runner than the settings
/// name (its issue asked for one, or they changed under it): that one is
/// named, and the pickers start there.
#[test]
fn the_attached_sessions_runner_wins_over_the_settings() {
    let _home = home("attached");
    let mut state = SwitchState::new(PROJECT);
    assert_eq!(state.session_runner(), None, "nothing to go by yet");
    assert!(state.set_attached(Some(RunnerKind::Codex)));
    assert_eq!(state.session_runner(), Some(RunnerKind::Codex), "attached before the settings are read");
    assert_eq!(state.chip(), None, "its model isn't known yet");
    state.loaded(AgentsConfig::load(PROJECT).map_err(|e| e.to_string()));
    assert_eq!(state.current().unwrap().0, RunnerKind::Codex);
    assert!(state.chip().unwrap().starts_with("Codex"), "{:?}", state.chip());
    assert_eq!(state.runner(), RunnerKind::Codex, "the pickers start on it");

    // The runner the settings name keeps the model they name.
    let configured = loaded().current();
    assert!(state.set_attached(Some(RunnerKind::Claude)));
    assert!(!state.set_attached(Some(RunnerKind::Claude)), "no news");
    assert_eq!(state.current(), configured);
    // One Shelbi doesn't know by name leaves it to the settings.
    assert!(state.set_attached(None));
    assert_eq!((state.current(), state.session_runner()), (configured, Some(RunnerKind::Claude)));

    // An open panel keeps the choice being made.
    state.open();
    state.select_runner(RunnerKind::OpenCode);
    state.set_attached(Some(RunnerKind::Codex));
    assert_eq!(state.runner(), RunnerKind::OpenCode);
}

#[test]
fn a_switch_runs_once_reports_its_phases_and_closes() {
    let _home = home("run");
    let mut state = loaded();
    let (_, from_model) = state.current().unwrap();
    assert!(state.begin().is_none(), "the panel isn't open");
    state.open();
    assert!(state.is_open());
    assert_eq!(state.runner(), RunnerKind::Claude, "starts on the current choice");
    assert_eq!(state.model_choice(), from_model.as_deref());
    let model = state.model();
    assert!(!model.can_switch, "nothing to switch to yet");
    assert_eq!((model.cancel_label.as_str(), model.switch_label.as_str()), (CANCEL, SWITCH));
    assert!(state.begin().is_none());

    state.select_runner(RunnerKind::Codex);
    state.select_model(Some("gpt-5"));
    assert!(state.changed() && state.model().can_switch);
    let job = state.begin().expect("a switch to run");
    assert_eq!(
        job,
        SwitchJob {
            project: PROJECT.into(),
            session: SwitchSession::Orchestrator,
            runner: RunnerKind::Codex,
            model: Some("gpt-5".into()),
            scope: SwitchScope::Session,
            without_handoff: false,
        }
    );
    assert!(state.busy() && state.begin().is_none(), "one at a time");
    state.select_runner(RunnerKind::Claude);
    assert_eq!(state.runner(), RunnerKind::Codex, "the pickers wait");
    state.close();
    assert!(state.is_open(), "a running switch can't be cancelled");

    let shown = |state: &SwitchState| state.model().progress;
    assert_eq!(shown(&state).as_deref(), Some("Saving…"));
    state.progress(&SwitchPhase::Handoff.token());
    assert_eq!(shown(&state).as_deref(), Some("Writing handoff…"));
    state.progress("some other line");
    assert_eq!(shown(&state).as_deref(), Some("Writing handoff…"));
    state.progress(&SwitchPhase::Starting.token());
    assert_eq!(shown(&state).as_deref(), Some("Starting Codex…"));

    state.finished(Ok(()));
    assert!(!state.is_open() && !state.busy());
    assert_eq!(state.model().progress, None);
}

#[test]
fn a_failed_switch_offers_to_keep_the_previous_runner_or_try_again() {
    let _home = home("fail");
    let mut state = loaded();
    state.open();
    state.select_runner(RunnerKind::Codex);
    let _ = state.begin().unwrap();
    state.progress(&SwitchPhase::RollingBack.token());
    assert_eq!(state.model().progress.as_deref(), Some("Going back to Claude Code…"));
    let message = "Couldn't start Codex: it exited as it started. The orchestrator is back on Claude Code.";
    state.finished(Err(message.into()));

    let model = state.model();
    assert!(model.open && !model.busy);
    assert_eq!(model.error.as_deref(), Some(message));
    assert_eq!(model.cancel_label, "Keep Claude Code");
    assert_eq!(model.switch_label, TRY_AGAIN);
    assert!(model.can_switch, "the same choice can be tried again");
    assert!(state.begin().is_some(), "Try again");
    state.finished(Err(message.into()));

    // Another choice clears the failure; Keep closes on the current runner.
    state.select_model(Some("gpt-5-codex"));
    assert_eq!(state.model().error, None);
    assert_eq!(state.model().switch_label, SWITCH);
    state.close();
    assert!(!state.is_open());
    state.open();
    assert_eq!(state.runner(), RunnerKind::Claude, "reopens on what runs");
}

#[test]
fn a_project_model_over_the_choice_is_noted() {
    let _home = home("note");
    let projects = shelbi_state::projects_dir().unwrap();
    let path = projects.join(format!("{PROJECT}.yaml"));
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}runners:\n  codex:\n    model: gpt-5\n")).unwrap();
    let mut state = loaded();
    state.open();
    state.select_runner(RunnerKind::Codex);
    assert_eq!(state.model_choice(), Some("gpt-5"), "starts on the model that applies");
    assert_eq!(state.model().model_note, None);
    state.select_model(None);
    assert_eq!(
        state.model().model_note.as_deref(),
        Some("The project’s settings set GPT-5 for every Codex agent, over this choice.")
    );
    state.select_runner(RunnerKind::Generic);
    assert_eq!(state.model().model_note.as_deref(), Some("Generic runners take no model."));
    assert!(!state.model().model_enabled);
}

#[test]
fn the_job_is_one_switch_write_to_the_projects_daemon() {
    let job = SwitchJob {
        project: PROJECT.into(),
        session: SwitchSession::Orchestrator,
        runner: RunnerKind::OpenCode,
        model: None,
        scope: SwitchScope::AgentDefault,
        without_handoff: false,
    };
    assert_eq!(
        job.write(),
        StateWrite::SwitchSession {
            session: SwitchSession::Orchestrator,
            runner: "opencode".into(),
            model: None,
            scope: SwitchScope::AgentDefault,
            without_handoff: false,
        }
    );
    let session = SwitchSession::Workspace { workspace: "alpha".into() };
    let job = SwitchJob {
        project: PROJECT.into(),
        session: session.clone(),
        runner: RunnerKind::Claude,
        model: Some("sonnet".into()),
        scope: SwitchScope::Session,
        without_handoff: true,
    };
    assert_eq!(
        job.write(),
        StateWrite::SwitchSession {
            session,
            runner: "claude".into(),
            model: Some("sonnet".into()),
            scope: SwitchScope::Session,
            without_handoff: true,
        }
    );
}

/// Grok, Antigravity and Pi are offered, and a live-catalog runner's models
/// are the ones its CLI lists ([`crate::runner_models`]).
#[test]
fn the_new_runners_are_offered_with_their_listed_models() {
    let _home = home("new-runners");
    let mut state = loaded();
    state.open();
    let harnesses: Vec<RunnerKind> = state.model().harnesses.iter().map(|h| h.kind).collect();
    for kind in [RunnerKind::Grok, RunnerKind::Antigravity, RunnerKind::Pi] {
        assert!(harnesses.contains(&kind), "{kind:?} in {harnesses:?}");
    }

    crate::runner_models::set_for_this_thread(
        RunnerKind::Pi,
        Some(crate::runner_models::listed(&["anthropic/claude-opus-5-5", "openai/gpt-5"])),
    );
    state.select_runner(RunnerKind::Pi);
    let labels: Vec<String> = state.model().models.iter().map(|m| m.label.clone()).collect();
    crate::runner_models::set_for_this_thread(RunnerKind::Pi, None);
    assert_eq!(labels[1..], ["anthropic/claude-opus-5-5", "openai/gpt-5"]);

    state.select_model(Some("anthropic/claude-opus-5-5"));
    let job = state.begin().expect("a switch to run");
    assert_eq!((job.runner, job.model.as_deref()), (RunnerKind::Pi, Some("anthropic/claude-opus-5-5")));
    state.progress(&SwitchPhase::Starting.token());
    assert_eq!(state.model().progress.as_deref(), Some("Starting Pi…"));
}

fn alpha() -> Target {
    Target::Workspace { workspace: "alpha".into(), agent: "developer".into(), task: "fix-login".into() }
}

fn loaded_for(target: Target) -> SwitchState {
    let mut state = SwitchState::for_target(PROJECT, target);
    state.loaded(AgentsConfig::load(PROJECT).map_err(|e| e.to_string()));
    assert!(state.is_loaded(), "{:?}", state.model().error);
    state
}

/// The wireframe: a worker's panel names the workspace and its agent, and
/// its scopes say what each one does.
#[test]
fn a_workers_panel_offers_this_session_or_its_agents_default() {
    let _home = home("worker");
    let mut state = loaded_for(alpha());
    state.open();
    // Its conversation can't be read, so it has to write a handoff.
    let question = state.check().unwrap();
    state.answered(&question, SwitchReply::Checked(SessionCheck::default()));
    let model = state.model();
    assert_eq!(model.title, "Switch provider for alpha (Developer)");
    let scopes: Vec<(&str, bool)> = model.scopes.iter().map(|s| (s.label.as_str(), s.selected)).collect();
    assert_eq!(scopes, [("This session", true), ("Developer default", false)]);
    assert_eq!(
        model.body,
        "alpha writes a handoff, then restarts on the new provider and continues its issue. Other sessions keep running."
    );

    state.select_runner(RunnerKind::Codex);
    state.select_model(Some("gpt-5"));
    state.select_scope(SwitchScope::AgentDefault);
    assert_eq!(
        state.model().body,
        "Saves Codex · GPT-5 as the Developer default. New Developer sessions start on it; this session restarts on it now."
    );
    let job = state.begin().expect("a switch to run");
    assert_eq!(job.session, SwitchSession::Workspace { workspace: "alpha".into() });
    assert_eq!(job.scope, SwitchScope::AgentDefault);
    state.finished(Ok(()));
    assert_eq!(state.switched_line(), "alpha restarted on Codex · GPT-5.");

    let orchestrator = loaded_for(Target::Orchestrator);
    let scopes: Vec<String> = orchestrator.model().scopes.iter().map(|s| s.label.clone()).collect();
    assert_eq!(scopes, ["This session", "Orchestrator default"]);
    assert_eq!(orchestrator.model().title, TITLE);
}

/// A session's own override is what its chip says, for that session's issue
/// only; the agent's default is what Save as default compares against.
#[test]
fn the_chip_follows_the_sessions_own_override() {
    let _home = home("override");
    let over = shelbi_state::session_runner::WorkspaceSessionRunner {
        task: "fix-login".into(),
        agent: "developer".into(),
        runner: RunnerKind::Codex,
        model: Some("gpt-5".into()),
    };
    shelbi_state::session_runner::write_workspace_session_runner(PROJECT, "alpha", &over).unwrap();
    let mut state = loaded_for(alpha());
    assert_eq!(state.model().chip.as_deref(), Some("Codex · GPT-5"));

    // The same choice as the default isn't a change for this session, but is
    // one for the Developer default (still Claude Code).
    state.open();
    assert!(!state.model().can_switch);
    state.select_scope(SwitchScope::AgentDefault);
    assert!(state.model().can_switch, "saving it as the default changes the default");

    // Another issue in the same workspace starts on the default.
    let next = loaded_for(Target::Workspace {
        workspace: "alpha".into(),
        agent: "developer".into(),
        task: "next-issue".into(),
    });
    assert_eq!(next.current().unwrap().0, RunnerKind::Claude);

    // The orchestrator's own override, likewise.
    let choice = shelbi_state::session_runner::RunnerChoice { runner: RunnerKind::OpenCode, model: None };
    shelbi_state::session_runner::write_orchestrator_session_runner(PROJECT, &choice).unwrap();
    assert_eq!(loaded().current().unwrap().0, RunnerKind::OpenCode);
}

#[test]
fn harnesses_the_agent_doesnt_allow_are_left_out() {
    let home = home("kinds");
    let manifest = home.agents().join("developer").join("agent.yaml");
    std::fs::write(&manifest, "name: developer\npreferred_runner: claude\nrequires:\n  runner_kinds: [claude, codex]\n")
        .unwrap();
    let mut state = loaded_for(alpha());
    state.open();
    let kinds: Vec<RunnerKind> = state.model().harnesses.iter().map(|h| h.kind).collect();
    assert_eq!(kinds, [RunnerKind::Claude, RunnerKind::Codex]);
    state.select_runner(RunnerKind::OpenCode);
    assert_eq!(state.runner(), RunnerKind::Claude, "not offered, not taken");
}

#[test]
fn a_project_pin_blocks_saving_another_default() {
    let home = home("pin");
    let path = home.project_dir().with_extension("yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}agents:\n  developer:\n    runner: claude\n")).unwrap();
    let mut state = loaded_for(alpha());
    state.open();
    state.select_runner(RunnerKind::Codex);
    assert!(state.model().can_switch && state.model().scope_note.is_none(), "this session isn't under the pin");
    state.select_scope(SwitchScope::AgentDefault);
    let model = state.model();
    assert!(!model.can_switch);
    assert!(model.scope_note.unwrap().starts_with("The project’s settings pin the Developer agent to Claude Code"));
    assert!(state.begin().is_none());
}

#[test]
fn a_closed_panel_follows_its_session_and_an_open_one_keeps_it() {
    let _home = home("follow");
    let mut state = loaded_for(alpha());
    state.open();
    let next = Target::Workspace { workspace: "alpha".into(), agent: "qa".into(), task: "fix-login".into() };
    state.set_target(next.clone());
    assert_eq!(state.target(), &alpha(), "open: kept");
    state.close();
    state.set_target(next.clone());
    assert_eq!(state.target(), &next);
    state.open();
    assert_eq!(state.model().title, "Switch provider for alpha (QA)");
}

#[test]
fn the_waiting_phase_reads_as_waiting_for_the_turn() {
    let _home = home("waiting");
    let mut state = loaded_for(alpha());
    state.open();
    state.select_runner(RunnerKind::Codex);
    state.begin().unwrap();
    state.progress(&SwitchPhase::Waiting.token());
    assert_eq!(state.model().progress.as_deref(), Some("Waiting for its turn to end…"));
}

// ---------------------------------------------------------------------------
// Without a handoff

fn out_of_usage(keeps: Option<RunnerKind>) -> SessionCheck {
    SessionCheck {
        limit: Some(LimitFound {
            runner: "claude".into(),
            limit: Some("weekly".into()),
            resets: Some("11pm (America/New_York)".into()),
        }),
        keeps_conversation_on: keeps.map(|kind| kind.as_str().to_string()),
        no_git: false,
        conversation_readable: false,
    }
}

/// Open `state` and answer its check with `seen`.
fn opened(state: &mut SwitchState, seen: SessionCheck) {
    state.open();
    let question = state.check().expect("a check to ask");
    assert_eq!(question.request, SwitchRequest::Check { session: state.target().session() });
    state.answered(&question, SwitchReply::Checked(seen));
    assert_eq!(state.check(), None, "asked once");
}

#[test]
fn a_worker_out_of_usage_is_switched_without_a_handoff_after_a_warning() {
    let _home = home("limit-worker");
    let mut state = loaded_for(alpha());
    opened(&mut state, out_of_usage(Some(RunnerKind::Claude)));
    state.select_runner(RunnerKind::Codex);
    let model = state.model();
    assert_eq!(
        model.warning.as_deref(),
        Some(
            "Claude Code is out of usage (resets 11pm), so alpha can’t write a handoff. The new session continues \
             the issue from its branch and files, without this conversation."
        )
    );
    assert_eq!(model.switch_label, WITHOUT_HANDOFF);
    assert_eq!(model.body, "Other sessions keep running.");
    let Some(Press::Switch(job)) = state.press() else { panic!("a switch to run") };
    assert!(job.without_handoff);
    assert_eq!(state.model().warning, None, "said before it runs");

    // Another model of the same runner resumes the conversation.
    let mut state = loaded_for(alpha());
    opened(&mut state, out_of_usage(Some(RunnerKind::Claude)));
    state.select_model(Some("haiku"));
    assert!(state.warning().unwrap().ends_with(
        "The new session keeps this conversation and continues the issue from its branch and files."
    ));
    let mut no_git = out_of_usage(None);
    no_git.no_git = true;
    no_git.limit.as_mut().unwrap().resets = None;
    let mut state = loaded_for(alpha());
    opened(&mut state, no_git);
    assert_eq!(
        state.warning().unwrap(),
        "Claude Code is out of usage, so alpha can’t write a handoff. The new session continues the issue from its \
         files, without this conversation."
    );
}

#[test]
fn an_orchestrator_out_of_usage_starts_again_from_the_board_and_docs() {
    let _home = home("limit-orch");
    let mut state = loaded();
    opened(&mut state, out_of_usage(None));
    state.select_runner(RunnerKind::Codex);
    assert_eq!(
        state.model().warning.as_deref(),
        Some(
            "Claude Code is out of usage (resets 11pm), so the orchestrator can’t write a handoff. The new session \
             starts from the board and the docs instead."
        )
    );
    // Its next opening looks again.
    state.close();
    state.open();
    assert!(state.check().is_some() && state.warning().is_none());

    // A Codex orchestrator staying on its own thread is never asked for one.
    let mut state = loaded();
    let mut seen = out_of_usage(Some(RunnerKind::Codex));
    seen.limit.as_mut().unwrap().runner = "codex".into();
    opened(&mut state, seen);
    state.select_runner(RunnerKind::Codex);
    assert_eq!(state.warning(), None);
    state.select_runner(RunnerKind::OpenCode);
    assert!(state.warning().unwrap().starts_with("Codex is out of usage"));
}

#[test]
fn a_session_that_isnt_out_of_usage_or_cant_be_checked_switches_as_usual() {
    let _home = home("limit-none");
    for reply in [SwitchReply::Checked(SessionCheck::default()), SwitchReply::Failed("offline".into())] {
        let mut state = loaded_for(alpha());
        state.open();
        let question = state.check().unwrap();
        state.answered(&question, reply);
        state.select_runner(RunnerKind::Codex);
        let model = state.model();
        assert_eq!((model.warning, model.error, model.switch_label.as_str()), (None, None, SWITCH));
        assert!(!state.begin().unwrap().without_handoff);
    }
}

#[test]
fn a_running_switchs_wait_can_be_ended() {
    let _home = home("skip");
    let mut state = loaded_for(alpha());
    state.open();
    state.select_runner(RunnerKind::Codex);
    assert!(matches!(state.press(), Some(Press::Switch(_))));
    assert!(!state.model().can_switch && state.press().is_none(), "saving: nothing to end yet");

    for phase in [SwitchPhase::Waiting, SwitchPhase::Handoff] {
        state.progress(&phase.token());
        let model = state.model();
        assert_eq!((model.switch_label.as_str(), model.can_switch, model.busy), (WITHOUT_HANDOFF, true, true));
    }
    let Some(Press::Ask(question)) = state.press() else { panic!("a wait to end") };
    let session = SwitchSession::Workspace { workspace: "alpha".into() };
    assert_eq!(question.request, SwitchRequest::SkipHandoff { session });
    assert!(!state.model().can_switch && state.press().is_none(), "asked once");

    // An older daemon can't: the switch goes on waiting, and says why.
    state.answered(&question, SwitchReply::Failed("a request this daemon can't read: unknown variant `switch`".into()));
    let model = state.model();
    assert_eq!(
        model.error.as_deref(),
        Some("Couldn’t go on without the handoff. The Shelbi running this project is too old for that. Update it.")
    );
    assert!(model.can_switch && model.busy);
    state.progress(&SwitchPhase::Starting.token());
    let model = state.model();
    assert!(!model.can_switch && model.error.is_none());
}

/// The daemon and the client may be different versions, over a remote window.
#[test]
fn the_check_reads_an_answer_with_fields_missing() {
    let reply: SwitchReply = serde_json::from_str(r#"{"checked":{"limit":{"runner":"codex"}}}"#).unwrap();
    let SwitchReply::Checked(check) = reply else { panic!() };
    assert_eq!(check.limit.unwrap(), LimitFound { runner: "codex".into(), ..Default::default() });
    assert!(!check.no_git && check.keeps_conversation_on.is_none() && !check.conversation_readable);
}

// ---------------------------------------------------------------------------
// Reading the old conversation

fn readable(limit: Option<LimitFound>) -> SessionCheck {
    SessionCheck {
        limit,
        keeps_conversation_on: Some("claude".into()),
        no_git: false,
        conversation_readable: true,
    }
}

/// The old conversation goes to another provider, so the panel says so.
#[test]
fn the_panel_says_the_new_provider_reads_the_conversation() {
    let _home = home("reads");
    const WORKER: &str = "Codex reads this conversation (without tool output) and continues the issue. Other sessions \
                          keep running.";
    let mut state = loaded_for(alpha());
    state.open();
    state.select_runner(RunnerKind::Codex);
    assert_eq!(state.model().body, WORKER, "before the daemon has answered, too");
    // Out of usage makes no difference: the session is asked for nothing.
    let question = state.check().unwrap();
    state.answered(&question, SwitchReply::Checked(readable(out_of_usage(None).limit)));
    let model = state.model();
    assert_eq!((model.body.as_str(), model.warning, model.switch_label.as_str()), (WORKER, None, SWITCH));

    // Another model of the same harness stays in the conversation.
    state.select_runner(RunnerKind::Claude);
    state.select_model(Some("haiku"));
    assert_eq!(
        state.model().body,
        "alpha restarts in this conversation and continues the issue. Other sessions keep running."
    );

    state.select_runner(RunnerKind::Codex);
    state.select_model(Some("gpt-5"));
    state.select_scope(SwitchScope::AgentDefault);
    assert_eq!(
        state.model().body,
        "Saves Codex · GPT-5 as the Developer default. New Developer sessions start on it; this session restarts on \
         it now. Codex reads this conversation (without tool output)."
    );
    let job = state.begin().unwrap();
    assert!(!job.without_handoff);
    state.progress(&SwitchPhase::Reading.token());
    let model = state.model();
    assert_eq!(model.progress.as_deref(), Some("Reading the conversation…"));
    assert!(!model.can_switch, "nothing to end");

    let mut state = loaded();
    opened(&mut state, readable(None));
    state.select_runner(RunnerKind::Codex);
    assert_eq!(
        state.model().body,
        "Codex reads this conversation (without tool output) and takes over until the next restart. Workers keep running."
    );
}

#[test]
fn the_panel_says_a_handoff_is_written_when_the_conversation_cant_be_read() {
    let _home = home("reads-not");
    let body = |reply: SwitchReply| {
        let mut state = loaded_for(alpha());
        state.open();
        state.select_runner(RunnerKind::Codex);
        let question = state.check().unwrap();
        state.answered(&question, reply);
        state.model().body
    };
    let old = "a request this daemon can't read: unknown variant `switch`";
    for reply in [SwitchReply::Checked(SessionCheck::default()), SwitchReply::Failed(old.into())] {
        assert!(body(reply).starts_with("alpha writes a handoff, then restarts"), "a daemon that asks for one");
    }
    // No telling: say that it may be sent.
    assert!(body(SwitchReply::Failed("offline".into())).starts_with("Codex reads this conversation"));
}

#[test]
fn an_orchestrator_out_of_usage_that_keeps_its_conversation_says_so() {
    let _home = home("limit-keeps");
    let mut state = loaded();
    opened(&mut state, out_of_usage(Some(RunnerKind::Claude)));
    state.select_model(Some("haiku"));
    assert!(state.warning().unwrap().ends_with("can’t write a handoff. The new session keeps this conversation."));
}
