//! A workspace's Shell (`workspace-shell-pane`): the button, the panel's row
//! and its key open a login shell in a pane to the right of the page, in the
//! worktree and on the workspace's machine, or say why they can't.

use std::cell::Cell;
use std::path::Path;

use shelbi_app::panes::Direction;

use super::*;
use crate::remote_fixture::{FarHost, FAR_CHECKOUT, FAR_HOME, PROJECT};
use crate::views::column_swap::SLIDE;
use crate::views::session_view::SessionPhase;
use crate::views::workspace::tests::fake_deps as fake_workspace_deps;

fn shell_of(ws: &str, machine: Option<&str>) -> LaunchKind {
    LaunchKind::WorkspaceShell(WorkspaceShell { workspace: ws.into(), machine: machine.map(str::to_string) })
}

/// Press the idle page's Shell button. A split is measured on one frame and
/// made on the next.
fn press_shell(cx: &mut TestAppContext, h: Win) {
    click_on(cx, h, "ws-shell-button".into());
    draw(cx, h);
}

/// Open the shown workspace's shell: its pane.
fn open_shell(cx: &mut TestAppContext, h: Win) -> PaneId {
    press_shell(cx, h);
    let id = focused(cx, h);
    assert_ne!(id, main_id(cx, h), "a pane of its own: {:?}", toast(cx, h));
    id
}

#[gpui::test]
fn an_idle_workspaces_shell_opens_in_a_pane_on_the_right(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    go(cx, h, &ws("one"));
    let shell = open_shell(cx, h);
    assert!(!menu_open(cx, h), "nothing to pick");
    let launch = PaneLaunch { kind: shell_of("one", None), dir: "/repo/alpha/.shelbi/wt/one".into() };
    assert_eq!(state.linked(), [(shell.clone(), launch)]);
    assert_eq!(state.spawned(&shell), [true]);
    assert!(pane_has_keys(cx, h, &shell));
    let main = main_id(cx, h);
    let (left, right) =
        (bounds_in(cx, h, "pane-main").unwrap(), bounds_in(cx, h, leak(format!("pane-{shell}"))).unwrap());
    assert!(right.origin.x >= left.origin.x + left.size.width, "to the right");
    assert_eq!(right.origin.y, left.origin.y);

    // Any other pane: focus, zoom, split again, swap, close.
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    assert_eq!(focused(cx, h), main);
    chord(cx, h, PaneCommand::Focus(Direction::Right));
    chord(cx, h, PaneCommand::Zoom);
    assert_eq!(layout(cx, h).zoomed(), Some(&shell));
    chord(cx, h, PaneCommand::Zoom);
    state.answers_cwd(Some("/repo/alpha/.shelbi/wt/one/src".into()));
    let below = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    assert_eq!(state.linked().last().unwrap().1.dir, PathBuf::from("/repo/alpha/.shelbi/wt/one/src"));
    vcx(cx, h).dispatch_action(CloseWindow);
    draw(cx, h);
    assert_eq!(state.ended(), std::slice::from_ref(&below));

    // On this page only, and it runs on while another shows.
    for other in [Page::Issues, ws("two"), Page::Orchestrator] {
        go(cx, h, &other);
        assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "{other}");
    }
    go(cx, h, &ws("one"));
    assert_eq!(layout(cx, h).len(), 2);
    assert_eq!(state.spawned(&shell), [true], "the one it started");
    assert_eq!(state.ended(), std::slice::from_ref(&below));
    update(cx, h, |w, _, _| {
        let at = w.pane_home().unwrap();
        w.panes.get_mut(&at).unwrap().layout.focus_pane(&shell);
    });
    vcx(cx, h).dispatch_action(CloseWindow);
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 1);
    assert_eq!(state.ended(), [below, shell]);
}

/// With an agent working, the panel's row and its key do what the button does,
/// and the agent's own session is left alone.
#[gpui::test]
fn a_running_agents_workspace_opens_one_from_its_panel(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    let (deps, sessions, ops) = fake_workspace_deps();
    // The panel's push runs on the window's clock, not gpui's: run by hand.
    let now = Rc::new(Cell::new(Instant::now()));
    let clock = now.clone();
    update(cx, h, |w, window, cx| {
        w.clock = Rc::new(move || clock.get());
        w.workspace_deps = Some(deps);
        w.workspace = None;
        let mut model = w.model.clone();
        model.workspaces[0].current_task = Some("t-1".into());
        model.workspaces[0].badge = WorkspaceBadge::Working;
        w.apply_feed(FeedEvent::Snapshot(Box::new(Snapshot { sidebar: Some(model), ..Default::default() })), window, cx);
    });
    go(cx, h, &ws("one"));
    assert!(sessions.attached().is_empty(), "the agent waits for its panel's push");
    now.set(now.get() + SLIDE);
    draw(cx, h);
    let agent = sessions.attached();
    assert_eq!(agent.len(), 1, "attached once the push settled: {agent:?}");
    let asked = ops.asked();

    click_on(cx, h, "ws-shell-row".into());
    draw(cx, h);
    let shell = focused(cx, h);
    assert_eq!(state.linked().len(), 1);
    assert_eq!(state.linked()[0].1.kind, shell_of("one", None));
    assert!(pane_has_keys(cx, h, &shell));
    assert_eq!(sessions.attached(), agent, "the agent stays attached, once");
    assert_eq!(ops.asked(), asked, "and nothing was asked of it");

    // The key goes to the one that's open.
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    update(cx, h, |w, _, cx| w.workspace.clone().unwrap().update(cx, |v, cx| v.view_shortcut(4, cx)));
    cx.run_until_parked();
    assert_eq!(focused(cx, h), shell);
    assert_eq!(layout(cx, h).len(), 2);
}

#[gpui::test]
fn shell_again_goes_to_the_open_one_and_starts_an_ended_one_in_its_place(cx: &mut TestAppContext) {
    let (f, h, state, _s) = pages(cx);
    go(cx, h, &ws("one"));
    let shell = open_shell(cx, h);
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    press_shell(cx, h);
    assert_eq!(focused(cx, h), shell);
    assert!(pane_has_keys(cx, h, &shell));
    assert_eq!((layout(cx, h).len(), state.connects(&shell)), (2, 1), "neither another nor closed");

    // A shell the user split off is not the one this button opened.
    let other = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    press_shell(cx, h);
    assert_eq!(focused(cx, h), shell);
    assert_ne!(other, shell);

    // It failed: its card stays, and Shell starts one in its place.
    age(cx, h, &shell);
    state.exit(&shell, Some(1), None);
    cx.run_until_parked();
    draw(cx, h);
    assert!(card(cx, h, &shell).is_some());
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    press_shell(cx, h);
    assert!(card(cx, h, &shell).is_none());
    assert_eq!((layout(cx, h).len(), focused(cx, h)), (3, shell.clone()));
    assert_eq!(state.spawned(&shell), [true, true], "a new one, in the same pane");

    // It was left with `exit`, which closes its pane: Shell opens another.
    age(cx, h, &shell);
    state.exit(&shell, Some(0), None);
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 2);
    let shell = open_shell(cx, h);
    assert_eq!(state.spawned(&shell), [true]);

    // One a quit ended comes back with a card, and starts again where it is.
    let before = layout(cx, h).len();
    state.finds(&shell, gone(None, Some("quit")));
    let h = relaunch(cx, &f, h);
    ready(cx, h);
    go(cx, h, &ws("one"));
    assert!(card(cx, h, &shell).is_some());
    let runs = state.spawned(&shell).len();
    press_shell(cx, h);
    assert!(card(cx, h, &shell).is_none());
    assert_eq!(layout(cx, h).len(), before, "in its place");
    assert_eq!(state.spawned(&shell).len(), runs + 1);
    assert_eq!(state.spawned(&shell).last(), Some(&true), "a new one");
    assert!(pane_has_keys(cx, h, &shell));
}

#[gpui::test]
fn the_shell_comes_back_after_a_restart_still_running(cx: &mut TestAppContext) {
    let (f, h, state, _s) = pages(cx);
    state.machines.lock().unwrap().insert("two".into(), "mac2".into());
    let mut shells = Vec::new();
    for name in ["one", "two"] {
        go(cx, h, &ws(name));
        shells.push((name, open_shell(cx, h)));
    }
    state.looked_on.lock().unwrap().clear();
    let h = relaunch(cx, &f, h);
    ready(cx, h);
    for (name, id) in &shells {
        go(cx, h, &ws(name));
        assert!(card(cx, h, id).is_none(), "{name}");
        assert_eq!(state.spawned(id), [true, false], "{name}: attached, never started again");
        press_shell(cx, h);
        assert_eq!(&focused(cx, h), id, "{name}: Shell knows it");
        assert_eq!(layout(cx, h).len(), 2);
    }
    let looked = state.looked_on.lock().unwrap().clone();
    let on = |id: &PaneId| looked.iter().filter(|(p, _)| p == id).map(|(_, on)| on.clone()).collect::<Vec<_>>();
    assert!(on(&shells[0].1).iter().all(|m| m.is_none()) && !on(&shells[0].1).is_empty());
    assert!(on(&shells[1].1).iter().all(|m| m.as_deref() == Some("mac2")) && !on(&shells[1].1).is_empty(), "{looked:?}");
}

#[gpui::test]
fn a_workspace_on_another_machine_runs_its_shell_there(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    state.machines.lock().unwrap().insert("one".into(), "mac2".into());
    go(cx, h, &ws("one"));
    let shell = open_shell(cx, h);
    let launch = PaneLaunch { kind: shell_of("one", Some("mac2")), dir: "/srv/alpha/.shelbi/wt/one".into() };
    assert_eq!(state.linked(), [(shell, launch)]);
    // Turning Tailscale SSH off there would end it, so that dialog counts it.
    assert_eq!(cx.update(|cx| (shells_on("mac2.local", cx), shells_on("devbox", cx))), (1, 0));
    // A split from it runs here, where that folder isn't.
    state.answers_cwd(Some("/srv/alpha/.shelbi/wt/one/src".into()));
    split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    let beside = state.linked().pop().unwrap().1;
    assert_eq!(beside, PaneLaunch { kind: LaunchKind::Shell, dir: "/repo/alpha".into() });
    // So does one from the page itself.
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    assert_eq!(state.linked().pop().unwrap().1.dir, PathBuf::from("/repo/alpha"));
}

#[gpui::test]
fn a_shell_that_cant_open_says_why(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    // Its worktree isn't known.
    rows(cx, h, &["one", "gone"], &[]);
    go(cx, h, &ws("gone"));
    press_shell(cx, h);
    assert_eq!(toast(cx, h).as_deref(), Some("Couldn't open a shell: There's no workspace named gone."));
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()));

    // No room, in Split Right's words, and the focus stays where it was.
    go(cx, h, &ws("one"));
    let below = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    vcx(cx, h).simulate_resize(size(px(700.0), px(1000.0)));
    draw(cx, h);
    update(cx, h, |w, window, cx| w.open_workspace_shell(window, cx));
    cx.run_until_parked();
    draw(cx, h);
    draw(cx, h);
    let said = toast(cx, h);
    assert_eq!(said.as_deref(), Some("No room to split: make the window bigger or close a pane"));
    assert_eq!((layout(cx, h).len(), focused(cx, h)), (2, below));
    assert_eq!(state.linked().len(), 1, "nothing started");

    // Too many panes, in its words too.
    vcx(cx, h).simulate_resize(size(px(8000.0), px(8000.0)));
    draw(cx, h);
    for i in 2..MAX_PANES {
        let how = if i.is_multiple_of(2) { PaneCommand::SplitDown } else { PaneCommand::SplitRight };
        let main = main_id(cx, h);
        update(cx, h, |w, _, _| {
            let at = w.pane_home().unwrap();
            w.panes.get_mut(&at).unwrap().layout.focus_pane(&main);
        });
        split_with(cx, h, how, LaunchKind::Shell);
    }
    chord(cx, h, PaneCommand::SplitRight);
    let split_says = toast(cx, h).expect("refused");
    update(cx, h, |w, _, cx| w.show_toast(None, cx));
    update(cx, h, |w, window, cx| w.open_workspace_shell(window, cx));
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(toast(cx, h), Some(split_says));
    assert_eq!(layout(cx, h).len(), MAX_PANES);
}

/// A removed workspace's shells: the rules every pane has.
#[gpui::test]
fn a_removed_workspaces_shell_ends_or_moves(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    state.machines.lock().unwrap().insert("two".into(), "mac2".into());
    go(cx, h, &ws("one"));
    let idle = open_shell(cx, h);
    go(cx, h, &ws("two"));
    let busy = open_shell(cx, h);
    state.doing.lock().unwrap().insert(idle.clone(), PaneActivity::AtPrompt);
    state.doing.lock().unwrap().insert(busy.clone(), PaneActivity::Running);
    state.looked_on.lock().unwrap().clear();
    go(cx, h, &Page::Issues);
    rows(cx, h, &[], &["r-1", "r-2"]);
    assert_eq!(state.ended(), std::slice::from_ref(&idle), "at its prompt: closed");
    assert!(kept(cx, h, &Page::Orchestrator).contains(&busy));
    assert!(toast(cx, h).is_some_and(|t| t.contains("moved to the Orchestrator")));
    let looked = state.looked_on.lock().unwrap().clone();
    assert!(looked.contains(&(busy, Some("mac2".into()))) && looked.contains(&(idle, None)), "{looked:?}");
}

// ----- remote tabs ----------------------------------------------------------------

/// A remote tab on workspace `name`'s page.
fn far_page(cx: &mut TestAppContext, f: &Fixture, far: &FarHost, scratch: &Scratch, name: &str) -> Win {
    let h = far_window(cx, f, far, scratch);
    far_go(cx, h, name);
    h
}

fn far_go(cx: &mut TestAppContext, h: Win, name: &str) {
    update(cx, h, |w, window, cx| {
        w.client.set_view(View::Session(name.into()));
        w.focus_main_view(window, cx);
        cx.notify();
    });
    draw(cx, h);
}

fn far_shell(cx: &mut TestAppContext, h: Win) {
    update(cx, h, |w, window, cx| w.open_workspace_shell(window, cx));
}

fn far_phase(cx: &mut TestAppContext, h: Win) -> Option<SessionPhase> {
    draw(cx, h);
    let id = focused(cx, h);
    pane_phase(cx, h, &id)
}

/// The project's machines: the remote itself, and another only it can reach.
#[gpui::test]
fn a_remote_tabs_shell_runs_on_the_workspaces_own_machine(cx: &mut TestAppContext) {
    let f = fixture(cx);
    cx.executor().allow_parking();
    let far = FarHost::new("wsa");
    let gpu = far.other_machine("gpu-box", "gamma");
    let scratch = Scratch::new();

    // On the remote.
    let h = far_page(cx, &f, &far, &scratch, "alpha");
    far_shell(cx, h);
    settle(cx, "the remote's shell", |cx| far_phase(cx, h) == Some(SessionPhase::Live));
    let panes = far.panes.clone().unwrap();
    assert_eq!(panes.dirs(), [PathBuf::from(format!("{FAR_CHECKOUT}/.shelbi/wt/alpha"))]);
    assert!(gpu.launched().is_empty());
    let alpha = focused(cx, h);
    far_shell(cx, h);
    draw(cx, h);
    assert_eq!((layout(cx, h).len(), focused(cx, h)), (2, alpha.clone()), "Shell again goes to it");

    // On its other machine, away: the pane says so, and nothing opens
    // anywhere until it's back.
    gpu.up(false);
    far_go(cx, h, "gamma");
    far_shell(cx, h);
    settle(cx, "the notice", |cx| {
        draw(cx, h);
        let id = focused(cx, h);
        let said = read(cx, h, |w, cx| {
            let set = w.shown_panes()?;
            set.sessions.get(&id)?.view.read(cx).notice()
        });
        said.is_some_and(|s| s.contains("gpu-box") && s.contains("Reconnecting"))
    });
    assert!(gpu.launched().is_empty());
    assert_eq!(panes.names().len(), 1, "nor on the remote");
    gpu.up(true);
    settle(cx, "the other machine's shell", |cx| far_phase(cx, h) == Some(SessionPhase::Live));
    let gamma = focused(cx, h);
    assert_eq!(gpu.launched(), [format!("{PROJECT}/pane/{gamma}")]);
    assert!(gpu.scripts()[0].contains("/.shelbi/wt/gamma"), "{:?}", gpu.scripts());
    // What is saved with the pane, and its ended card, say the same (as text:
    // a Windows `Path` equals the one with backslashes).
    let saved = match layout(cx, h).pane(&gamma) {
        Some(PaneContent::Session(launch)) => launch.clone(),
        other => panic!("a shell: {other:?}"),
    };
    assert_eq!(saved.dir.to_str(), Some("/srv/far/.shelbi/wt/gamma"));
    assert_eq!(
        shelbi_app::panes::launch::describe(&saved, Path::new(FAR_HOME)),
        "Shell in /srv/far/.shelbi/wt/gamma on gpu-box"
    );
    assert_eq!(panes.names().len(), 1);

    // Closed out of reach: owed, and ended when the machine is back.
    gpu.up(false);
    vcx(cx, h).dispatch_action(CloseWindow);
    settle(cx, "the owed end", |cx| read(cx, h, |w, _| !w.far_ends.owed().is_empty()));
    let owed = read(cx, h, |w, _| w.far_ends.owed());
    assert_eq!(owed[0].on.as_deref(), Some("gpu-box"));
    settle(cx, "the message", |cx| toast(cx, h).is_some_and(|t| t.contains("Can't reach gpu-box")));
    assert_eq!(gpu.running(), 1);
    gpu.up(true);
    settle(cx, "its end", |cx| {
        update(cx, h, |w, _, cx| w.settle_far_ends(cx));
        gpu.running() == 0
    });
    settle(cx, "the list", |cx| read(cx, h, |w, _| w.far_ends.owed().is_empty()));
    assert_eq!(panes.running(), [format!("{PROJECT}/pane/{alpha}")], "the other page's runs on");
}

#[gpui::test]
fn a_far_shelbi_that_cant_open_shells_opens_none_here(cx: &mut TestAppContext) {
    let f = fixture(cx);
    let far = FarHost::older("wso");
    let scratch = Scratch::new();
    let h = far_page(cx, &f, &far, &scratch, "alpha");
    far_shell(cx, h);
    settle(cx, "the refusal", |cx| toast(cx, h).is_some());
    assert_eq!(toast(cx, h).as_deref(), Some("Couldn't split: Shelbi on devbox is older and can't open panes"));
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()));
}
