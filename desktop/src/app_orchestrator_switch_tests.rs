//! Switch orchestrator provider in the window (`orchestrator-provider-switch`):
//! the Orchestrator's header names what runs, the palette's Switch
//! Orchestrator Provider (View ▸ Switch Orchestrator Provider…), that name
//! and the header's ⋮ menu open the panel under it, and Switch & reload runs one switch through
//! the runner (a recorder here: nothing reaches the daemon or a session),
//! showing the daemon's phases as they come. A landed switch closes the
//! panel and the window flashes it; a failure stays up with its message,
//! Keep <previous> and Try again. Reads a throwaway `SHELBI_HOME` (the
//! shared Agents fixture, project `alpha`, on Claude Code).

use std::sync::{Arc, Mutex};

use gpui::TestAppContext;
use shelbi_app::orchestrator_switch::{LimitFound, SessionCheck, SwitchAsk, SwitchJob, SwitchReply, SwitchRequest};
use shelbi_app::settings::agents::fixture::Home;
use shelbi_core::RunnerKind;
use shelbi_proto::control::{SwitchPhase, SwitchScope, SwitchSession};

use super::smoke::Harness;
use super::*;
use crate::menus::tree::MenuAction;
use crate::views::orchestrator_switch::{SwitchAskerGlobal, SwitchRunnerGlobal};

type Sent = Arc<Mutex<Vec<(ProjectKey, SwitchJob)>>>;

/// The harness's window on `alpha`'s Orchestrator view (fake sessions), its
/// switches answered by `answer` after reporting each phase.
fn open(cx: &mut TestAppContext, answer: Result<(), String>) -> (Harness, Sent) {
    let mut h = Harness::open(cx);
    let sent: Sent = Arc::default();
    let seen = sent.clone();
    let runner = Arc::new(move |link: &shelbi_app::source::ProjectLink, job: &SwitchJob, progress: &mut dyn FnMut(&str)| {
        seen.lock().unwrap().push((link.key().clone(), job.clone()));
        for phase in [SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting] {
            progress(&phase.token());
        }
        answer.clone()
    });
    h.cx.update(|_, cx| cx.set_global(SwitchRunnerGlobal(runner)));
    shelbi_state::mark_orchestrator_onboarded("alpha").unwrap();
    let window = h.window.clone();
    let (deps, _sessions, _ops) = crate::views::workspace::tests::fake_deps();
    h.cx.update(|win, cx| {
        window.update(cx, |w, cx| {
            w.chat_deps = Some(deps.sessions.clone());
            w.workspace_deps = Some(deps);
            w.client.set_view(View::Session("orch".into()));
            w.client.focus_main();
            w.sync_chat(win, cx);
        })
    });
    h.cx.run_until_parked();
    h.draw();
    h.draw();
    (h, sent)
}

fn panel(h: &Harness) -> Entity<SwitchPanel> {
    h.window.read_with(&h.cx, |w, _| w.orchestrator_switch()).expect("the switch is built with the chat")
}

fn open_from_menu(h: &mut Harness) {
    h.cx.dispatch_action(menus::MenuInvoke {
        target: MenuAction::Command("action:switch-orchestrator".into()),
        generation: 0,
    });
    h.cx.run_until_parked();
    let calls = h.take_calls();
    assert_eq!(calls, [HostCall::SwitchOrchestrator], "the registry's Switch Orchestrator Provider");
    h.perform(calls);
    h.draw();
    h.draw();
}

#[gpui::test]
fn the_header_names_the_runner_and_the_palette_opens_the_panel(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-open", "alpha", crate::test_env::lock());
    let (mut h, sent) = open(cx, Ok(()));
    let name = h.cx.debug_bounds("agent-provider").expect("its name in the Orchestrator's header");
    let header = h.cx.debug_bounds("pane-header-main").unwrap();
    assert_eq!((name.left() - header.left(), name.size.height), (px(8.0), px(28.0)));
    assert!(h.cx.debug_bounds("orch-switch-scrim").is_none(), "closed until asked");
    let p = panel(&h);
    let chip_text = p.read_with(&h.cx, |p, _| p.state().model().chip);
    assert_eq!(chip_text.as_deref().map(|c| c.starts_with("Claude Code")), Some(true), "{chip_text:?}");

    open_from_menu(&mut h);
    assert!(p.read_with(&h.cx, |p, _| p.state().is_open()));
    for selector in ["orch-switch-panel", "orch-switch-harness", "orch-switch-model", "orch-switch-body", "orch-switch-go"] {
        assert!(h.cx.debug_bounds(selector).is_some(), "{selector} drawn");
    }
    let panel_bounds = h.cx.debug_bounds("orch-switch-panel").unwrap();
    assert_eq!(f32::from(panel_bounds.size.width), 520.0);
    assert_eq!(panel_bounds.left(), name.left(), "it opens under the name");
    assert!(panel_bounds.top() > name.bottom() && panel_bounds.top() < header.bottom());

    // Nothing to switch to yet: Switch & reload runs nothing.
    h.click_selector("orch-switch-go");
    h.draw();
    assert!(sent.lock().unwrap().is_empty());
    // Cancel closes it.
    h.click_selector("orch-switch-cancel");
    h.draw();
    assert!(!p.read_with(&h.cx, |p, _| p.state().is_open()));
    assert!(h.cx.debug_bounds("orch-switch-panel").is_none());
    // The header's button opens it again.
    h.click_selector("agent-provider");
    h.draw();
    assert!(p.read_with(&h.cx, |p, _| p.state().is_open()));
}

/// Switch Provider… is the first of the Orchestrator's ⋮ menu, off by a rule
/// from the pane's own commands, and opens the panel.
#[gpui::test]
fn the_panes_menu_opens_the_panel_too(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-menu", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open(cx, Ok(()));
    h.click_selector("pane-more-main");
    h.draw();
    let rows = h.window.read_with(&h.cx, |w, _| w.pane_menu().labels());
    let rows: Vec<Option<&str>> = rows.iter().map(|r| r.as_deref()).collect();
    assert_eq!(rows[..4], [Some("Switch Provider…"), None, Some("Split Right"), Some("Split Down")], "{rows:?}");
    h.click_selector("pane-menu-switch-provider");
    h.draw();
    h.draw();
    assert!(h.cx.debug_bounds("pane-menu").is_none(), "the menu closed");
    assert!(panel(&h).read_with(&h.cx, |p, _| p.state().is_open()));
    assert!(h.cx.debug_bounds("orch-switch-panel").is_some());
}

/// The name takes the chat along when it is dragged (`pane-header-drag`), and
/// is still a button when it is only clicked.
#[gpui::test]
fn dragging_the_name_moves_the_pane_and_opens_nothing(cx: &mut TestAppContext) {
    use gpui::{point, Modifiers, MouseButton};
    use shelbi_app::panes::{Direction, PaneCommand};
    let _home = Home::new("dt-osw-drag", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open(cx, Ok(()));
    let panes = Arc::new(super::pane_tests::FakePanes(Default::default()));
    h.cx.update(|_, cx| cx.set_global(crate::panes::TestPanes(panes)));
    h.cx.simulate_resize(gpui::size(px(1600.0), px(1000.0)));
    h.draw();
    let run = |h: &mut Harness, cmd: PaneCommand| {
        let window = h.window.clone();
        h.cx.update(|win, cx| window.update(cx, |w, cx| w.run_pane_command(cmd, win, cx)));
        h.cx.run_until_parked();
        h.draw();
        h.draw();
    };
    run(&mut h, PaneCommand::SplitRight);
    h.cx.simulate_keystrokes("escape");
    run(&mut h, PaneCommand::Focus(Direction::Left));
    let leaves = |h: &Harness| h.window.read_with(&h.cx, |w, _| w.shown_panes().expect("a split").layout().leaves());
    let before = leaves(&h);
    assert_eq!(before.len(), 2);

    let name = h.cx.debug_bounds("agent-provider").expect("the name").center();
    let to = point(px(1580.0), px(500.0));
    h.cx.simulate_mouse_down(name, MouseButton::Left, Modifiers::none());
    h.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    h.draw();
    assert!(h.cx.debug_bounds("pane-drag-chip").is_some());
    // Back over the button it was pressed on: still a drag, not a click.
    h.cx.simulate_mouse_move(name, MouseButton::Left, Modifiers::none());
    h.draw();
    h.cx.simulate_mouse_up(name, MouseButton::Left, Modifiers::none());
    h.draw();
    assert!(!panel(&h).read_with(&h.cx, |p, _| p.state().is_open()), "no click");
    assert_eq!(leaves(&h), before);

    h.cx.simulate_mouse_down(name, MouseButton::Left, Modifiers::none());
    h.cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    h.draw();
    h.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    h.draw();
    h.draw();
    assert_eq!(leaves(&h), [before[1].clone(), before[0].clone()], "the chat went to the right");
    h.click_selector("agent-provider");
    h.draw();
    assert!(panel(&h).read_with(&h.cx, |p, _| p.state().is_open()), "a click still opens it");
}

#[gpui::test]
fn switch_and_reload_runs_one_switch_and_the_window_flashes_it(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-run", "alpha", crate::test_env::lock());
    let (mut h, sent) = open(cx, Ok(()));
    open_from_menu(&mut h);
    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-codex");
    h.draw();
    h.click_selector("orch-switch-go");
    h.draw();
    h.draw();
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one switch");
    assert_eq!(sent[0].0, ProjectKey::local("alpha"), "to the window's project");
    assert_eq!(sent[0].1.runner, RunnerKind::Codex);
    let p = panel(&h);
    assert!(!p.read_with(&h.cx, |p, _| p.state().is_open()), "a landed switch closes the panel");
    let status = h.window.read_with(&h.cx, |w, _| w.status.clone().map(|s| s.to_string()));
    assert!(status.as_deref().is_some_and(|s| s.starts_with("Orchestrator restarted on Codex")), "{status:?}");
}

#[gpui::test]
fn a_failed_switch_stays_up_with_keep_and_try_again(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-fail", "alpha", crate::test_env::lock());
    let message = "Couldn't start Codex: it exited as it started. The orchestrator is back on Claude Code.";
    let (mut h, sent) = open(cx, Err(message.into()));
    open_from_menu(&mut h);
    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-codex");
    h.draw();
    h.click_selector("orch-switch-go");
    h.draw();
    h.draw();
    let p = panel(&h);
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert!(m.open && !m.busy);
    assert_eq!(m.error.as_deref(), Some(message));
    assert!(h.cx.debug_bounds("orch-switch-error").is_some(), "the message shows");
    assert_eq!(m.cancel_label, "Keep Claude Code");
    assert_eq!(m.switch_label, shelbi_app::orchestrator_switch::TRY_AGAIN);
    h.click_selector("orch-switch-go");
    h.draw();
    h.draw();
    assert_eq!(sent.lock().unwrap().len(), 2, "Try again runs it again");
    h.click_selector("orch-switch-cancel");
    h.draw();
    assert!(!p.read_with(&h.cx, |p, _| p.state().is_open()), "Keep closes on what runs");
}

#[gpui::test]
fn a_running_switch_shows_one_spinner_on_the_progress_line(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-busy", "alpha", crate::test_env::lock());
    let (mut h, sent) = open(cx, Ok(()));
    open_from_menu(&mut h);
    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-codex");
    h.draw();
    let idle = h.cx.debug_bounds("orch-switch-go").expect("Switch & reload").size;
    let p = panel(&h);
    // Held mid-run: the harness's runner would finish at once.
    p.update(&mut h.cx, |p, cx| {
        assert!(p.state_mut().begin().is_some(), "Codex differs from what runs");
        p.state_mut().progress(&SwitchPhase::Saving.token());
        cx.notify();
    });
    h.draw();
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert!(m.busy && !m.can_switch);
    assert_eq!(m.progress.as_deref(), Some("Saving…"));
    assert!(h.cx.debug_bounds("orch-switch-progress-spinner").is_some(), "the progress line spins");
    // A pending button would grow a spinner slot before its label.
    let busy = h.cx.debug_bounds("orch-switch-go").expect("Switch & reload still shows").size;
    assert_eq!(busy, idle, "the button doesn't spin too");
    // Disabled: pressing it runs nothing.
    h.click_selector("orch-switch-go");
    h.draw();
    assert!(sent.lock().unwrap().is_empty());
    assert!(p.read_with(&h.cx, |p, _| p.state().busy()));
    p.update(&mut h.cx, |p, cx| {
        p.state_mut().progress(&SwitchPhase::Starting.token());
        cx.notify();
    });
    h.draw();
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert_eq!(m.progress.as_deref(), Some("Starting Codex…"));
    assert!(h.cx.debug_bounds("orch-switch-progress-spinner").is_some());
    assert_eq!(h.cx.debug_bounds("orch-switch-go").map(|b| b.size), Some(idle));
}

/// A window with two project tabs (`switch-orchestrator-wrong-project`): the
/// chip and panel follow the selected tab. Built for `alpha` (Claude Code),
/// then the window changes to `beta` (Codex): the panel is `beta`'s, names
/// `beta`'s runner, and a switch from it reaches `beta` only.
#[gpui::test]
fn the_switch_follows_the_selected_tab(cx: &mut TestAppContext) {
    let home = Home::new("dt-osw-tabs", "alpha", crate::test_env::lock());
    home.add_project("beta");
    let yaml = shelbi_state::projects_dir().unwrap().join("beta.yaml");
    let text = std::fs::read_to_string(&yaml).unwrap().replace("runner: claude", "runner: codex").replace(
        "agent_runners:\n",
        "agent_runners:\n  codex:\n    command: codex\n    flags: []\n",
    );
    std::fs::write(&yaml, text).unwrap();
    shelbi_state::mark_orchestrator_onboarded("beta").unwrap();
    let (mut h, sent) = open(cx, Ok(()));
    let alpha = panel(&h);
    assert_eq!(alpha.read_with(&h.cx, |p, _| p.project().clone()), ProjectKey::local("alpha"));

    // A switch needs the feeds, and attaches nothing real.
    let (hub, _feeds) = crate::feeds::tests::canned_hub();
    h.cx.update(|_, cx| cx.set_global(hub));
    let window = h.window.clone();
    h.cx.update(|win, cx| {
        window.update(cx, |w, cx| {
            w.switch_to("beta", win, cx);
            w.client.set_view(View::Session("orch".into()));
            w.client.focus_main();
            w.sync_chat(win, cx);
        })
    });
    h.cx.run_until_parked();
    h.draw();
    h.draw();
    let beta = panel(&h);
    assert_ne!(beta.entity_id(), alpha.entity_id(), "the second tab builds its own panel");
    assert_eq!(beta.read_with(&h.cx, |p, _| p.project().clone()), ProjectKey::local("beta"));
    let chip = beta.read_with(&h.cx, |p, _| p.state().model().chip);
    assert_eq!(chip.as_deref().map(|c| c.starts_with("Codex")), Some(true), "beta's runner: {chip:?}");

    open_from_menu(&mut h);
    assert!(beta.read_with(&h.cx, |p, _| p.state().is_open()));
    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-claude");
    h.draw();
    h.click_selector("orch-switch-go");
    h.draw();
    h.draw();
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one switch");
    assert_eq!(sent[0].0, ProjectKey::local("beta"), "to the selected tab's project, never alpha");
    assert_eq!(sent[0].1.runner, RunnerKind::Claude);
}

/// The harness's window showing workspace `alpha-1` working `t-1` (fake
/// sessions), or with `review` the review of `t-1` loaded on `alpha-1`; its
/// switches recorded and answered with `Ok`.
fn open_worker(cx: &mut TestAppContext, review: bool) -> (Harness, Sent) {
    let (h, sent, ..) = open_worker_over(cx, review);
    (h, sent)
}

/// A view attaches its session once its panel has slid in: have it there at
/// once.
fn attach_at_once(h: &mut Harness) {
    let window = h.window.clone();
    h.cx.update(|_, cx| window.update(cx, |w, _| w.reduce_motion = Rc::new(|| true)));
}

type WorkspaceSessions = Arc<crate::views::workspace::tests::FakeSessions>;
type ReviewSessions = Arc<crate::views::review::tests::FakeSessions>;

/// [`open_worker`], with the fake sessions under it.
fn open_worker_over(cx: &mut TestAppContext, review: bool) -> (Harness, Sent, WorkspaceSessions, ReviewSessions) {
    let mut h = Harness::open(cx);
    let sent: Sent = Arc::default();
    let seen = sent.clone();
    let runner = Arc::new(move |link: &shelbi_app::source::ProjectLink, job: &SwitchJob, progress: &mut dyn FnMut(&str)| {
        seen.lock().unwrap().push((link.key().clone(), job.clone()));
        progress(&SwitchPhase::Waiting.token());
        Ok(())
    });
    h.cx.update(|_, cx| cx.set_global(SwitchRunnerGlobal(runner)));
    let (ws_deps, ws_sessions, _ws_ops) = crate::views::workspace::tests::fake_deps();
    let (review_deps, review_sessions, ops) = crate::views::review::tests::fake_deps();
    let window = h.window.clone();
    h.cx.update(|win, cx| {
        window.update(cx, |w, cx| {
            w.workspace_deps = Some(ws_deps);
            w.review_ops = Some(ops);
            w.review_deps = Some(review_deps);
            w.model.workspaces[0].current_task = Some("t-1".into());
            w.model.workspaces[0].agent = Some("developer".into());
            if review {
                w.model.reviews.push(crate::views::review::tests::row(shelbi_app::view::ReviewState::Serving));
                w.select_row(SidebarTarget::Review("t-1".into()), cx);
                w.open_review(crate::views::review::tests::info(), win, cx);
            } else {
                w.client.focus_main();
                w.perform(HostCall::ShowView(View::Session("alpha-1".into())), win, cx);
            }
        })
    });
    h.cx.run_until_parked();
    h.draw();
    h.draw();
    (h, sent, ws_sessions, review_sessions)
}

fn worker_panel(h: &Harness) -> Entity<SwitchPanel> {
    h.window.read_with(&h.cx, |w, _| w.worker_switch()).expect("the shown worker session's switch")
}

/// A working workspace's view carries its own chip (`agent-provider-switcher`):
/// the panel names the workspace and its agent, offers This session or the
/// Developer default, and its switch names that workspace's session.
#[gpui::test]
fn a_working_workspace_switches_its_own_session(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-worker", "alpha", crate::test_env::lock());
    let (mut h, sent) = open_worker(cx, false);
    let p = worker_panel(&h);
    let target = p.read_with(&h.cx, |p, _| p.target().clone());
    assert_eq!(
        target,
        shelbi_app::orchestrator_switch::Target::Workspace {
            workspace: "alpha-1".into(),
            agent: "developer".into(),
            task: "t-1".into(),
        }
    );
    assert!(h.cx.debug_bounds("agent-provider").is_some(), "its name in the workspace's header");
    h.click_selector("agent-provider");
    h.draw();
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert!(m.open);
    assert_eq!(m.title, "Switch provider for alpha-1 (Developer)");
    for selector in ["orch-switch-title", "orch-switch-scope-session", "orch-switch-scope-default", "orch-switch-body"] {
        assert!(h.cx.debug_bounds(selector).is_some(), "{selector} drawn");
    }
    assert!(h.cx.debug_bounds("orch-switch-scope-session-dot").is_some(), "This session is chosen first");

    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-codex");
    h.draw();
    h.click_selector("orch-switch-scope-default");
    h.draw();
    assert!(h.cx.debug_bounds("orch-switch-scope-default-dot").is_some());
    h.click_selector("orch-switch-go");
    h.draw();
    h.draw();
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one switch");
    assert_eq!(sent[0].0, ProjectKey::local("alpha"));
    assert_eq!(sent[0].1.session, SwitchSession::Workspace { workspace: "alpha-1".into() });
    assert_eq!(sent[0].1.scope, SwitchScope::AgentDefault);
    assert_eq!(sent[0].1.runner, RunnerKind::Codex);
    let status = h.window.read_with(&h.cx, |w, _| w.status.clone().map(|s| s.to_string()));
    assert!(status.as_deref().is_some_and(|s| s.starts_with("alpha-1 restarted on Codex")), "{status:?}");
    assert!(h.window.read_with(&h.cx, |w, _| w.orchestrator_switch()).is_none(), "the orchestrator's isn't built");
}

/// The mark in the header is the attached session's: a session on another
/// runner than the settings name (its issue asked for it) has its own mark and
/// name, and a workspace that comes back on another runner changes both.
#[gpui::test]
fn the_header_has_the_mark_of_the_runner_the_session_is_on(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-mark", "alpha", crate::test_env::lock());
    let (mut h, _sent, sessions, _) = open_worker_over(cx, false);
    let mark = |h: &mut Harness| {
        h.draw();
        let named = ["robot", "claude", "codex", "opencode", "antigravity", "pi"];
        let there: Vec<&str> = named
            .into_iter()
            .filter(|n| h.cx.debug_bounds(Box::leak(format!("agent-provider-icon-{n}").into_boxed_str())).is_some())
            .collect();
        assert_eq!(there.len(), 1, "one icon: {there:?}");
        there[0]
    };
    let chip = |h: &Harness| worker_panel(h).read_with(&h.cx, |p, _| p.state().chip()).unwrap();
    // The fake session doesn't say: the Developer default's.
    assert_eq!(mark(&mut h), "claude");
    assert!(chip(&h).starts_with("Claude Code"), "{}", chip(&h));

    // Back at its Workspace view, attached to a session on Codex.
    let ws = h.window.read_with(&h.cx, |w, _| w.workspace.clone()).unwrap();
    attach_at_once(&mut h);
    let attach = |h: &mut Harness, runner: Option<RunnerKind>, want: &str| {
        let window = h.window.clone();
        *sessions.runs.lock().unwrap() = runner.map(|r| ("alpha/ws/alpha-1".to_string(), r)).into_iter().collect();
        for view in [View::Issues, View::Session("alpha-1".into())] {
            h.cx.update(|win, cx| window.update(cx, |w, cx| w.perform(HostCall::ShowView(view), win, cx)));
            // The frame after the slide lets it attach.
            for _ in 0..2 {
                h.cx.run_until_parked();
                h.draw();
            }
        }
        h.cx.run_until_parked();
        assert_eq!(ws.read_with(&h.cx, |w, cx| w.agent_runner(cx)), runner);
        assert_eq!(mark(h), want);
    };
    attach(&mut h, Some(RunnerKind::Codex), "codex");
    assert!(chip(&h).starts_with("Codex"), "{}", chip(&h));
    attach(&mut h, Some(RunnerKind::Claude), "claude");
    attach(&mut h, Some(RunnerKind::Grok), "robot");
    assert!(chip(&h).starts_with("Grok"), "{}", chip(&h));

    // The mark leads the name inside the button, where the header's icons are,
    // and is part of what opens the panel.
    attach(&mut h, Some(RunnerKind::Codex), "codex");
    let bounds = |h: &mut Harness, s: &'static str| h.cx.debug_bounds(s).unwrap_or_else(|| panic!("{s}"));
    let (icon, name) = (bounds(&mut h, "agent-provider-icon-codex"), bounds(&mut h, "agent-provider-name"));
    let bar = bounds(&mut h, "pane-header-main");
    assert_eq!((icon.left() - bar.left(), icon.size.width), (px(16.0), px(20.0)));
    assert_eq!(icon.center().y, bar.center().y);
    assert_eq!(name.left() - icon.right(), px(8.0));
    h.click_selector("agent-provider-icon-codex");
    h.draw();
    assert!(worker_panel(&h).read_with(&h.cx, |p, _| p.state().is_open()));
}

/// A review's header names the runner of the Review agent on its slot
/// (`review-1`, the row's).
#[gpui::test]
fn a_review_switches_its_review_agent(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-review", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open_worker(cx, true);
    let p = worker_panel(&h);
    let target = p.read_with(&h.cx, |p, _| p.target().clone());
    assert_eq!(
        target,
        shelbi_app::orchestrator_switch::Target::Workspace {
            workspace: "review-1".into(),
            agent: "review".into(),
            task: "t-1".into(),
        }
    );
    assert!(h.cx.debug_bounds("agent-provider").is_some(), "its name in the review's header");
    let title = p.read_with(&h.cx, |p, _| p.state().model().title);
    assert_eq!(title, "Switch provider for review-1 (Review)");
}

/// Its mark is the one of the session shown there, too.
#[gpui::test]
fn a_reviews_header_has_its_sessions_mark(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-review-mark", "alpha", crate::test_env::lock());
    let (mut h, _sent, _, sessions) = open_worker_over(cx, true);
    assert!(h.cx.debug_bounds("agent-provider-icon-claude").is_some(), "the settings' runner");
    let mut names = sessions.attached();
    names.dedup();
    assert!(!names.is_empty());
    attach_at_once(&mut h);
    *sessions.runs.lock().unwrap() = names.into_iter().map(|n| (n, RunnerKind::Codex)).collect();
    let window = h.window.clone();
    h.cx.update(|win, cx| window.update(cx, |w, cx| w.perform(HostCall::ShowView(View::Issues), win, cx)));
    h.cx.run_until_parked();
    h.draw();
    h.cx.update(|win, cx| window.update(cx, |w, cx| w.open_review(crate::views::review::tests::info(), win, cx)));
    h.cx.run_until_parked();
    h.draw();
    h.draw();
    assert!(h.cx.debug_bounds("agent-provider-icon-codex").is_some(), "the session's");
    assert!(h.cx.debug_bounds("agent-provider-icon-claude").is_none());
}

/// The palette's Switch Provider · <workspace> (<Agent>) and View ▸ Switch
/// Provider… follow the worker session shown (`session-switch-palette-key`):
/// the registry names it, and it opens that session's panel. Over the
/// Orchestrator view only Switch Orchestrator Provider is listed.
#[gpui::test]
fn the_palette_and_the_menu_switch_the_shown_worker_session(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-palette", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open_worker(cx, false);
    let model = h.window.read_with(&h.cx, |w, _| w.command_model());
    assert_eq!(
        model.switch_session,
        Some(shelbi_app::command::SessionSwitchItem { workspace: "alpha-1".into(), agent: "developer".into() })
    );
    let entries = h.window.read_with(&h.cx, |w, cx| w.palette_entries(cx));
    let entry = entries.iter().find(|e| e.id == "action:switch-session:alpha-1").expect("listed");
    assert_eq!(entry.label, "Switch Provider · alpha-1 (Developer)");
    let facts = h.window.read_with(&h.cx, |w, _| w.window_facts());
    let tree = crate::menus::tree::build(&model, &Keymaps::default(), facts);
    let item = tree.items().into_iter().find(|i| i.title == "Switch Provider…").expect("View ▸ Switch Provider…");
    assert_eq!(item.action, MenuAction::Command("action:switch-session:alpha-1".into()));
    assert!(item.enabled);

    h.cx.dispatch_action(menus::MenuInvoke {
        target: MenuAction::Command("action:switch-session:alpha-1".into()),
        generation: 0,
    });
    h.cx.run_until_parked();
    let calls = h.take_calls();
    assert_eq!(calls, [HostCall::SwitchSession("alpha-1".into())]);
    h.perform(calls);
    h.draw();
    let p = worker_panel(&h);
    assert!(p.read_with(&h.cx, |p, _| p.state().is_open()), "the shown session's panel");
    assert_eq!(p.read_with(&h.cx, |p, _| p.state().model().title), "Switch provider for alpha-1 (Developer)");
    assert!(h.window.read_with(&h.cx, |w, _| w.orchestrator_switch()).is_none(), "not the orchestrator's");

    // The main area moved on: it says so rather than switch another.
    h.cx.update(|win, cx| h.window.update(cx, |w, cx| w.perform(HostCall::SwitchSession("bravo".into()), win, cx)));
    let status = h.window.read_with(&h.cx, |w, _| w.status.clone().map(|s| s.to_string()));
    assert_eq!(status.as_deref(), Some("bravo's session isn't shown"));
}

#[gpui::test]
fn the_palette_lists_only_the_orchestrators_switch_over_its_view(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-palette-orch", "alpha", crate::test_env::lock());
    let (h, _sent) = open(cx, Ok(()));
    let model = h.window.read_with(&h.cx, |w, _| w.command_model());
    assert_eq!(model.switch_session, None);
    let entries = h.window.read_with(&h.cx, |w, cx| w.palette_entries(cx));
    let switches: Vec<&str> = entries.iter().filter(|e| e.label.contains("Provider")).map(|e| e.label.as_str()).collect();
    assert_eq!(switches, ["Switch Orchestrator Provider"]);
    // View ▸ Switch Provider… is the orchestrator's here.
    let facts = h.window.read_with(&h.cx, |w, _| w.window_facts());
    let tree = crate::menus::tree::build(&model, &Keymaps::default(), facts);
    let item = tree.items().into_iter().find(|i| i.title == "Switch Provider…").unwrap();
    assert_eq!(item.action, MenuAction::Command("action:switch-orchestrator".into()));
}

/// The `switch_provider` key (Alt+S) opens the shown session's panel, a
/// worker's or the orchestrator's, with no mouse.
#[gpui::test]
fn the_switch_provider_key_opens_the_shown_sessions_panel(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-key", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open_worker(cx, false);
    h.cx.simulate_keystrokes("alt-s");
    h.draw();
    assert!(worker_panel(&h).read_with(&h.cx, |p, _| p.state().is_open()), "the worker's");
}

#[gpui::test]
fn the_switch_provider_key_opens_the_orchestrators_panel_over_its_view(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-key-orch", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open(cx, Ok(()));
    h.cx.simulate_keystrokes("alt-s");
    h.draw();
    assert!(panel(&h).read_with(&h.cx, |p, _| p.state().is_open()), "the orchestrator's");
}

/// Answer the window's questions with what `check` sees, recording them.
fn answer_checks(h: &mut Harness, check: SessionCheck) -> Arc<Mutex<Vec<SwitchRequest>>> {
    let asked: Arc<Mutex<Vec<SwitchRequest>>> = Arc::default();
    let seen = asked.clone();
    let asker = Arc::new(move |_: &shelbi_app::source::ProjectLink, question: &SwitchAsk| {
        seen.lock().unwrap().push(question.request.clone());
        match question.request {
            SwitchRequest::Check { .. } => SwitchReply::Checked(check.clone()),
            SwitchRequest::SkipHandoff { .. } => SwitchReply::Skipped(true),
        }
    });
    h.cx.update(|_, cx| cx.set_global(SwitchAskerGlobal(asker)));
    asked
}

/// Out of usage or not, the new provider reads the conversation, and the panel
/// says that it is sent (`switch-reads-history`).
#[gpui::test]
fn the_panel_says_the_new_provider_reads_the_conversation(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-reads", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open(cx, Ok(()));
    let limit = LimitFound { runner: "claude".into(), limit: None, resets: None };
    answer_checks(&mut h, SessionCheck { limit: Some(limit), conversation_readable: true, ..Default::default() });
    let p = panel(&h);
    p.update(&mut h.cx, |p, cx| p.use_asker_of(cx));
    open_from_menu(&mut h);
    h.cx.run_until_parked();
    h.draw();
    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-codex");
    h.draw();
    assert!(h.cx.debug_bounds("orch-switch-warning").is_none() && h.cx.debug_bounds("orch-switch-body").is_some());
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert!(m.body.starts_with("Codex reads this conversation (without tool output)"), "{}", m.body);
    assert_eq!((m.switch_label.as_str(), m.can_switch), ("Switch & reload", true));
}

/// The orchestrator is out of usage (`switch-without-handoff`): the panel
/// warns before the switch, and its button switches without a handoff.
#[gpui::test]
fn a_session_out_of_usage_is_warned_about_and_switched_without_a_handoff(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-limit", "alpha", crate::test_env::lock());
    let (mut h, sent) = open(cx, Ok(()));
    let limit = LimitFound { runner: "claude".into(), limit: None, resets: Some("11pm".into()) };
    let asked = answer_checks(&mut h, SessionCheck { limit: Some(limit), ..Default::default() });
    let p = panel(&h);
    // The panel took its asker when it was built.
    p.update(&mut h.cx, |p, cx| p.use_asker_of(cx));
    open_from_menu(&mut h);
    h.cx.run_until_parked();
    h.draw();
    assert_eq!(*asked.lock().unwrap(), [SwitchRequest::Check { session: SwitchSession::Orchestrator }]);
    assert!(h.cx.debug_bounds("orch-switch-warning-warning").is_some(), "the warning callout");
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert!(m.warning.unwrap().starts_with("Claude Code is out of usage (resets 11pm), so the orchestrator can’t"));
    assert_eq!(m.switch_label, "Switch without handoff");
    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-codex");
    h.draw();
    h.click_selector("orch-switch-go");
    h.draw();
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].1.without_handoff);
}

/// Any switch that waits for a turn or a handoff can be told to go on without
/// it; Return doesn't press that.
#[gpui::test]
fn a_waiting_switch_goes_on_without_the_handoff_when_told(cx: &mut TestAppContext) {
    let _home = Home::new("dt-osw-skip", "alpha", crate::test_env::lock());
    let (mut h, _sent) = open_worker(cx, false);
    let asked = answer_checks(&mut h, SessionCheck::default());
    let p = worker_panel(&h);
    p.update(&mut h.cx, |p, cx| p.use_asker_of(cx));
    h.click_selector("agent-provider");
    h.draw();
    h.click_selector("orch-switch-harness");
    h.click_selector("orch-switch-harness-codex");
    h.draw();
    assert!(h.cx.debug_bounds("orch-switch-warning").is_none(), "not out of usage: no warning");
    p.update(&mut h.cx, |p, cx| {
        assert!(p.state_mut().begin().is_some());
        p.state_mut().progress(&SwitchPhase::Waiting.token());
        cx.notify();
    });
    h.draw();
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert_eq!((m.switch_label.as_str(), m.can_switch), ("Switch without handoff", true));
    asked.lock().unwrap().clear();
    h.cx.simulate_keystrokes("enter");
    h.draw();
    assert!(asked.lock().unwrap().is_empty(), "Return mustn't drop the handoff");
    h.click_selector("orch-switch-go");
    h.cx.run_until_parked();
    h.draw();
    let session = SwitchSession::Workspace { workspace: "alpha-1".into() };
    assert_eq!(*asked.lock().unwrap(), [SwitchRequest::SkipHandoff { session }]);
    let m = p.read_with(&h.cx, |p, _| p.state().model());
    assert!(m.busy && !m.can_switch, "asked once; the switch goes on");
}
