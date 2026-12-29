//! Each page of a project tab has a layout of its own (`splits-per-page`):
//! what a split shows on, coming back to a page, every way of getting to
//! one, keeping them all, and a page that goes away.

use shelbi_app::panes::Direction;
use shelbi_app::refresh::Snapshot;
use shelbi_app::view::{ReviewRow, ReviewState, WorkspaceBadge, WorkspaceRow};

use super::*;
use crate::panes::PaneHome;
use crate::views::review::tests::{fake_deps, info, row};

/// A workspace's Shell opens in one (`workspace-shell-pane`).
#[path = "app_workspace_shell_tests.rs"]
mod workspace_shell;

/// The Changelog's videos as its page is split, left and closed
/// (`changelog-video`).
#[path = "app_changelog_video_tests.rs"]
mod changelog_video;

/// The header every pane has, and its ⋮ menu (`pane-headers`).
#[path = "app_pane_header_tests.rs"]
mod headers;

/// The keyboard as a pane ends, fails or comes up by itself
/// (`pane-close-focus`).
#[path = "app_pane_close_tests.rs"]
mod close_focus;

/// The running jobs along the bottom of a pane (`pane-job-pills`).
#[path = "app_job_pills_tests.rs"]
mod job_pills;

/// The focus keys on a split Documentation page (`docs-ctrl-l`).
#[path = "app_docs_pane_tests.rs"]
mod docs_focus;

type Win = WindowHandle<ShelbiWindow>;

/// A window on alpha whose commands run (the window tests' tap only records
/// them), its sidebar listing workspaces `one` and `two` and reviews `r-1`
/// and `r-2`, on its Orchestrator page (an inert window opens on Machines),
/// its layouts kept.
fn pages(cx: &mut TestAppContext) -> (Fixture, Win, Arc<State>, Scratch) {
    let (f, h, state, scratch) = setup_kept(cx);
    ready(cx, h);
    (f, h, state, scratch)
}

fn ready(cx: &mut TestAppContext, h: Win) {
    runs(cx, h);
    rows(cx, h, &["one", "two"], &["r-1", "r-2"]);
    go(cx, h, &Page::Orchestrator);
}

/// Commands run in `h`, reviews over fakes.
fn runs(cx: &mut TestAppContext, h: Win) {
    // The views it opens read on threads of their own.
    cx.executor().allow_parking();
    let (deps, _sessions, ops) = fake_deps();
    update(cx, h, |w, _, _| {
        w.tap = None;
        w.review_ops = Some(ops);
        w.review_deps = Some(deps);
    });
}

fn workspace(name: &str) -> WorkspaceRow {
    WorkspaceRow {
        name: name.into(),
        machine: "hub".into(),
        is_remote: false,
        current_task: None,
        agent: None,
        badge: WorkspaceBadge::Idle,
        pause_reason: None,
        pause_detail: None,
        waiting_on: None,
    }
}

fn review(id: &str) -> ReviewRow {
    ReviewRow { task_id: id.into(), title: id.into(), ..row(ReviewState::Serving) }
}

/// The hub's next sidebar lists `workspaces` and `reviews`.
fn rows(cx: &mut TestAppContext, h: Win, workspaces: &[&str], reviews: &[&str]) {
    update(cx, h, |w, window, cx| {
        let mut model = w.model.clone();
        model.board_loading = false;
        model.board_failed = false;
        model.config_error = None;
        model.workspaces = workspaces.iter().map(|n| workspace(n)).collect();
        model.reviews = reviews.iter().map(|id| review(id)).collect();
        w.apply_feed(FeedEvent::Snapshot(Box::new(Snapshot { sidebar: Some(model), ..Default::default() })), window, cx);
    });
    draw(cx, h);
    draw(cx, h);
}

/// Show `page` as anything but the sidebar does (a shortcut, a notice).
fn go(cx: &mut TestAppContext, h: Win, page: &Page) {
    update(cx, h, |w, window, cx| match page {
        Page::Review(id) => {
            let mut info = info();
            info.task_id = id.clone();
            w.open_review(info, window, cx)
        }
        page => w.perform(HostCall::ShowView(view_of(page)), window, cx),
    });
    draw(cx, h);
    draw(cx, h);
    assert_eq!(at(cx, h).as_ref(), Some(page), "on the page");
}

fn view_of(page: &Page) -> View {
    match page {
        Page::Orchestrator => View::Session("orch".into()),
        Page::Workspace(name) => View::Session(name.clone()),
        Page::Issues => View::Issues,
        Page::Docs => View::Docs,
        Page::Changelog => View::Changelog,
        Page::Activity => View::Activity,
        Page::Machines => View::Machines,
        Page::Jobs => View::Jobs,
        Page::Reminders => View::Reminders,
        Page::Review(_) => panic!("a review isn't a view"),
    }
}

/// The page whose panes show.
fn at(cx: &mut TestAppContext, h: Win) -> Option<Page> {
    read(cx, h, |w, _| w.pane_home().and_then(|at| at.page))
}

/// The panes kept for alpha's `page`, shown or not.
fn kept(cx: &mut TestAppContext, h: Win, page: &Page) -> Vec<PaneId> {
    read(cx, h, |w, _| {
        let set = w.panes.get(&PaneHome::page("alpha", page.clone()));
        set.map(|s| s.layout().panes().map(|(id, _)| id.clone()).collect()).unwrap_or_default()
    })
}

fn ws(name: &str) -> Page {
    Page::Workspace(name.into())
}

fn rv(id: &str) -> Page {
    Page::Review(id.into())
}

fn toast(cx: &mut TestAppContext, h: Win) -> Option<String> {
    read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text.to_string()))
}

#[gpui::test]
fn a_split_shows_on_its_own_page_only(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    let shell = shell_pane(cx, h);
    let others = [
        Page::Issues,
        Page::Docs,
        Page::Changelog,
        Page::Activity,
        Page::Machines,
        Page::Jobs,
        Page::Reminders,
        ws("one"),
        rv("r-1"),
    ];
    for page in &others {
        go(cx, h, page);
        assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "{page} is one pane");
        assert!(!drawn(cx, h, "panes".into()), "{page} draws no split");
    }
    assert!(state.ended().is_empty(), "the shell runs on");
    assert_eq!(state.connects(&shell), 1, "and nothing attached to it meanwhile");
    go(cx, h, &Page::Orchestrator);
    assert_eq!(layout(cx, h).len(), 2);
    assert!(drawn(cx, h, "panes".into()));
    assert_eq!(state.connects(&shell), 2, "attached again");
    assert_eq!(state.spawned(&shell), [true], "the same session");
}

#[gpui::test]
fn every_page_keeps_its_own_layout(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    let pages = [Page::Orchestrator, Page::Issues, ws("one"), ws("two"), rv("r-1"), rv("r-2")];
    let hows = [PaneCommand::SplitRight, PaneCommand::SplitDown];
    let mut saved = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        go(cx, h, page);
        assert_eq!(layout(cx, h).len(), 1, "{page} starts whole");
        let id = split_with(cx, h, hows[i % 2], LaunchKind::Shell);
        // A size of its own, the main pane focused on some, zoomed on others.
        for _ in 0..=i {
            chord(cx, h, [PaneCommand::Resize(Direction::Left), PaneCommand::Resize(Direction::Up)][i % 2]);
        }
        if i % 3 == 0 {
            chord(cx, h, PaneCommand::FocusPrevious);
        }
        if i % 3 == 1 {
            chord(cx, h, PaneCommand::Zoom);
        }
        saved.push((page.clone(), id, layout(cx, h)));
    }
    let ids: std::collections::HashSet<_> = saved.iter().map(|(_, id, _)| id.clone()).collect();
    assert_eq!(ids.len(), pages.len(), "no id is used on two pages");
    for (page, id, before) in &saved {
        go(cx, h, page);
        let now = layout(cx, h);
        assert_eq!(now.save(), before.save(), "{page}: the same panes, sizes and focus");
        assert_eq!(now.focused(), before.focused(), "{page}");
        assert_eq!(now.zoomed(), before.zoomed(), "{page}");
        assert_eq!(state.spawned(id), [true], "{page}: its shell was never started again");
    }
    assert!(state.ended().is_empty());
    assert_eq!(*state.facts_read.lock().unwrap(), 1, "the menu's facts are read once per tab");
}

#[gpui::test]
fn a_page_comes_back_with_its_focus_and_a_sidebar_pick_takes_the_main_pane(cx: &mut TestAppContext) {
    let (_f, h, _state, _s) = pages(cx);
    let shell = shell_pane(cx, h);
    go(cx, h, &Page::Issues);
    go(cx, h, &Page::Orchestrator);
    assert_eq!(focused(cx, h), shell, "the pane that had the keyboard");
    assert!(pane_has_keys(cx, h, &shell));
    go(cx, h, &Page::Issues);
    let row = SidebarTarget::View(View::Session("orch".into()));
    update(cx, h, |w, window, cx| w.activate_target(row, window, cx));
    draw(cx, h);
    assert_eq!(focused(cx, h), main_id(cx, h), "picked in the sidebar");
    assert!(!pane_has_keys(cx, h, &shell));
}

#[gpui::test]
fn every_way_of_navigating_follows_the_rule(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    let shell = shell_pane(cx, h);
    let whole = |cx: &mut TestAppContext, page: Page, how: &str| {
        draw(cx, h);
        draw(cx, h);
        assert_eq!(at(cx, h), Some(page), "{how}");
        assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "{how}: whole");
        go(cx, h, &Page::Orchestrator);
        assert_eq!(layout(cx, h).len(), 2, "back from {how}");
    };
    // The sidebar.
    update(cx, h, |w, window, cx| w.activate_target(SidebarTarget::View(View::Issues), window, cx));
    whole(cx, Page::Issues, "the sidebar");
    update(cx, h, |w, window, cx| w.activate_target(SidebarTarget::Workspace("one".into()), window, cx));
    whole(cx, ws("one"), "a workspace's row");
    // The palette (its row, by keyboard).
    palette_run(cx, h, "Changelog", "view:changelog");
    whole(cx, Page::Changelog, "the palette");
    // The menu bar and its shortcut run the same command.
    menu_pick(cx, h, "view:activity");
    whole(cx, Page::Activity, "the menu");
    // What a notice or a link calls.
    update(cx, h, |w, window, cx| w.perform(HostCall::OpenDoc("Plans/a.md".into()), window, cx));
    whole(cx, Page::Docs, "a doc's link");
    // A review, and its close: back to the page it was opened over.
    go(cx, h, &rv("r-1"));
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()));
    rows(cx, h, &["one", "two"], &["r-2"]);
    assert_eq!(at(cx, h), Some(Page::Orchestrator), "the review closed");
    assert_eq!(layout(cx, h).len(), 2);
    assert!(state.ended().is_empty(), "navigating ended nothing");
    assert_eq!(state.spawned(&shell), [true]);
}

#[gpui::test]
fn settings_has_no_splits_and_cant_be_split(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    let shell = shell_pane(cx, h);
    update(cx, h, |w, window, cx| w.perform(HostCall::OpenSettings, window, cx));
    draw(cx, h);
    assert_eq!(at(cx, h), None);
    assert!(!drawn(cx, h, "panes".into()));
    assert!(read(cx, h, |w, _| w.command_model().panes).is_none(), "no pane command is offered");
    chord(cx, h, PaneCommand::SplitDown);
    assert!(!menu_open(cx, h));
    assert_eq!(kept(cx, h, &Page::Orchestrator).len(), 2, "nor was the page under it split");
    go(cx, h, &Page::Orchestrator);
    assert_eq!(focused(cx, h), shell);
    assert!(state.ended().is_empty());
}

#[gpui::test]
fn a_split_still_choosing_stays_on_its_page(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    chord(cx, h, PaneCommand::SplitRight);
    assert!(menu_open(cx, h));
    let id = focused(cx, h);
    go(cx, h, &Page::Issues);
    assert!(!menu_open(cx, h), "the menu went with its page");
    // Its pick, a frame late, loads nothing here.
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()));
    assert!(state.linked().is_empty());
    go(cx, h, &Page::Orchestrator);
    assert!(matches!(layout(cx, h).pane(&id), Some(PaneContent::Choosing { .. })), "still choosing, where it was split");
}

/// A frame drawn before the page changed can still deliver its events: they
/// name the page they came from, which no longer shows.
#[gpui::test]
fn a_handler_from_a_page_that_left_changes_nothing_here(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    let first = shell_pane(cx, h);
    let (from, divider) = read(cx, h, |w, _| {
        let set = w.shown_panes().unwrap();
        let solved = set.layout().solve(set.area_rect().unwrap(), &set.metrics);
        (w.pane_home().unwrap(), solved.dividers[0].path.clone())
    });
    go(cx, h, &Page::Issues);
    let second = shell_pane(cx, h);
    let before = layout(cx, h).save();
    update(cx, h, |w, window, cx| {
        w.pane_close(&from, &first, window, cx);
        for clicks in [1, 2] {
            w.pane_divider_pressed(&from, divider.clone(), shelbi_app::panes::Axis::Row, point(px(500.0), px(300.0)), clicks, cx);
            assert!(!w.panes_dragging());
        }
    });
    draw(cx, h);
    assert_eq!(layout(cx, h).save(), before);
    assert!(!state.ended().contains(&second));
}

#[gpui::test]
fn close_and_the_limit_act_on_the_shown_page(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    vcx(cx, h).simulate_resize(size(px(6000.0), px(4000.0)));
    draw(cx, h);
    let first = shell_pane(cx, h);
    go(cx, h, &Page::Issues);
    // The Issues page takes a full layout of its own.
    for i in 1..MAX_PANES {
        let how = if i % 2 == 0 { PaneCommand::SplitRight } else { PaneCommand::SplitDown };
        split_with(cx, h, how, LaunchKind::Shell);
        chord(cx, h, PaneCommand::FocusNext);
    }
    assert_eq!(layout(cx, h).len(), MAX_PANES, "the other page's panes don't count");
    go(cx, h, &Page::Orchestrator);
    split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    assert_eq!(layout(cx, h).len(), 3, "nor does a full page fill this one");
    // ⌘W closes the focused pane here, and nothing on the other page.
    let here = focused(cx, h);
    update(cx, h, |w, window, cx| assert!(w.close_focused_pane(window, cx)));
    assert_eq!(state.ended(), [here]);
    assert!(layout(cx, h).pane(&first).is_some());
    assert_eq!(kept(cx, h, &Page::Issues).len(), MAX_PANES);
}

// ----- keeping them -------------------------------------------------------------

#[gpui::test]
fn every_pages_layout_comes_back_after_quitting(cx: &mut TestAppContext) {
    let (f, h, state, _s) = pages(cx);
    let mut saved = Vec::new();
    for page in [Page::Orchestrator, Page::Changelog, ws("one"), rv("r-1")] {
        go(cx, h, &page);
        let id = shell_pane(cx, h);
        saved.push((page, id, layout(cx, h).save()));
    }
    go(cx, h, &Page::Orchestrator);
    let h = relaunch(cx, &f, h);
    ready(cx, h);
    go(cx, h, &Page::Issues);
    for (page, id, before) in &saved {
        go(cx, h, page);
        assert_eq!(&layout(cx, h).save(), before, "{page}");
        assert_eq!(state.spawned(id), [true, false], "{page}: looked for, never started");
        assert!(card(cx, h, id).is_none(), "{page}");
        assert!(pane_live(cx, h, id), "{page}: attached");
    }
    assert!(state.ended().is_empty());
}

fn pane_live(cx: &mut TestAppContext, h: Win, id: &PaneId) -> bool {
    pane_phase(cx, h, id) == Some(crate::views::session_view::SessionPhase::Live)
}

/// A file written before a page had a layout of its own: its one layout is
/// the Orchestrator's, and no other page's.
#[gpui::test]
fn a_layout_saved_before_pages_opens_on_the_orchestrator(cx: &mut TestAppContext) {
    let (f, h, state, scratch) = pages(cx);
    let shell = shell_pane(cx, h);
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    let path = alpha_layout(&scratch);
    let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    file.as_object_mut().unwrap().remove("desktop_pages");
    assert!(file["desktop"].is_object(), "where the one layout always was: {file}");
    let old = serde_json::to_vec(&file).unwrap();
    let h = {
        update(cx, h, |_, window, _| window.remove_window());
        std::fs::write(&path, old).unwrap();
        let h = open(cx, &f, "alpha", 0);
        vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
        draw(cx, h);
        draw(cx, h);
        h
    };
    ready(cx, h);
    assert_eq!(layout(cx, h).len(), 2);
    assert!(pane_live(cx, h, &shell));
    go(cx, h, &Page::Issues);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()));
    assert!(state.ended().is_empty());
}

#[gpui::test]
fn a_tab_that_moves_takes_every_pages_panes(cx: &mut TestAppContext) {
    let scratch = Scratch::new();
    let f = super::super::window_tests::tearoff_fixture(cx, &["alpha", "beta"]);
    let state = Arc::new(State::default());
    *state.layouts.lock().unwrap() = Some(scratch.0.clone());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(FakePanes(state.clone())))));
    let frame = super::super::window_tests::frame(0.0, 0.0);
    let h = super::super::window_tests::open_at(cx, &f, "alpha", 0, frame, &["alpha", "beta"]);
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    ready(cx, h);
    let chat = shell_pane(cx, h);
    go(cx, h, &Page::Issues);
    let issues = shell_pane(cx, h);
    let from = h.window_id();
    cx.update(|cx| tab_tearoff_host::move_tab_to("alpha".into(), from, None, cx));
    cx.run_until_parked();
    let torn = cx.update(|cx| cx.global::<Shell>().windows.last().unwrap().handle);
    assert_ne!(torn.window_id(), from);
    draw(cx, torn);
    draw(cx, torn);
    ready(cx, torn);
    assert!(read(cx, h, |w, _| !has_panes(w, "alpha")), "the source let every page's go");
    for (page, id) in [(Page::Orchestrator, &chat), (Page::Issues, &issues)] {
        go(cx, torn, &page);
        assert!(layout(cx, torn).pane(id).is_some(), "{page} came along");
        assert!(pane_live(cx, torn, id), "{page}");
        assert_eq!(state.spawned(id), [true, false], "{page}: reattached, never started again");
    }
    assert!(state.ended().is_empty());
}

#[gpui::test]
fn a_tab_switch_comes_back_to_the_page_and_its_panes(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    let chat = shell_pane(cx, h);
    go(cx, h, &Page::Issues);
    let issues = shell_pane(cx, h);
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    draw(cx, h);
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "beta has none");
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    draw(cx, h);
    draw(cx, h);
    let page = at(cx, h).expect("a page of alpha");
    for (page, id) in [(Page::Issues, &issues), (Page::Orchestrator, &chat)] {
        go(cx, h, &page);
        assert!(layout(cx, h).pane(id).is_some() && pane_live(cx, h, id), "{page}");
        assert_eq!(state.spawned(id), [true]);
    }
    assert!(matches!(page, Page::Issues | Page::Orchestrator));
    assert!(state.ended().is_empty());
}

// ----- a page that goes away -------------------------------------------------------

#[gpui::test]
fn a_closed_reviews_idle_shell_ends_and_its_busy_one_moves(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    go(cx, h, &rv("r-1"));
    let idle = shell_pane(cx, h);
    let busy = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    state.doing.lock().unwrap().insert(idle.clone(), PaneActivity::AtPrompt);
    state.doing.lock().unwrap().insert(busy.clone(), PaneActivity::Running);
    go(cx, h, &Page::Issues);
    rows(cx, h, &["one", "two"], &["r-2"]);

    assert_eq!(state.ended(), std::slice::from_ref(&idle), "the shell at its prompt, and only that");
    assert!(kept(cx, h, &rv("r-1")).is_empty(), "nothing is left on the page that is gone");
    assert!(kept(cx, h, &Page::Orchestrator).contains(&busy));
    let said = toast(cx, h).expect("a toast says so");
    assert!(said.contains("moved to the Orchestrator") && said.contains("r-1"), "{said}");
    assert_eq!(at(cx, h), Some(Page::Issues), "the page shown stays");
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()));

    go(cx, h, &Page::Orchestrator);
    assert_eq!(layout(cx, h).len(), 2);
    assert!(pane_live(cx, h, &busy));
    assert_eq!(state.spawned(&busy), [true], "the same session");
    // Its events are the Orchestrator's now: its exit closes it there.
    age(cx, h, &busy);
    state.exit(&busy, Some(0), None);
    cx.run_until_parked();
    assert_eq!(layout(cx, h).len(), 1);
}

#[gpui::test]
fn a_removed_workspaces_busy_pane_moves_to_the_page_that_shows(cx: &mut TestAppContext) {
    let (_f, h, state, scratch) = pages(cx);
    go(cx, h, &ws("one"));
    // Nobody can say what it does (an older session): it is never ended.
    let unknown = shell_pane(cx, h);
    // Removed while it shows: the window leaves for the Orchestrator.
    rows(cx, h, &["two"], &["r-1", "r-2"]);
    assert_eq!(at(cx, h), Some(Page::Orchestrator));
    assert!(state.ended().is_empty());
    assert!(layout(cx, h).pane(&unknown).is_some(), "here, at once");
    assert!(pane_live(cx, h, &unknown));
    // On disk it is on one page, never on none or two.
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    let saved = shelbi_app::panes::store::load(&alpha_layout(&scratch), shelbi_app::panes::store::Client::Desktop);
    let on: Vec<&Page> = saved.pages.iter().filter(|(_, l)| l.pane(&unknown).is_some()).map(|(p, _)| p).collect();
    assert_eq!(on, [&Page::Orchestrator]);
}

/// A page can go while the app is closed: its panes are found on launch.
#[gpui::test]
fn a_page_gone_while_the_app_was_closed_leaves_nothing_behind(cx: &mut TestAppContext) {
    let (f, h, state, _s) = pages(cx);
    go(cx, h, &rv("r-1"));
    let busy = shell_pane(cx, h);
    state.doing.lock().unwrap().insert(busy.clone(), PaneActivity::Running);
    go(cx, h, &Page::Orchestrator);
    let h = relaunch(cx, &f, h);
    runs(cx, h);
    // What the app remembers of the sidebar, before it is read, is no reason
    // to call the page gone (this window's lists neither review).
    assert_eq!(kept(cx, h, &rv("r-1")).len(), 2);
    rows(cx, h, &["one", "two"], &["r-2"]);
    go(cx, h, &Page::Orchestrator);
    assert!(layout(cx, h).pane(&busy).is_some(), "moved to the Orchestrator");
    assert!(pane_live(cx, h, &busy));
    assert!(state.ended().is_empty());
}

/// A sidebar that couldn't be read lists nothing: that is no reason to touch
/// anything.
#[gpui::test]
fn a_sidebar_that_failed_to_load_ends_no_page(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = pages(cx);
    go(cx, h, &rv("r-1"));
    let idle = shell_pane(cx, h);
    state.doing.lock().unwrap().insert(idle.clone(), PaneActivity::AtPrompt);
    go(cx, h, &Page::Orchestrator);
    update(cx, h, |w, window, cx| {
        let mut model = w.model.clone();
        model.reviews.clear();
        model.workspaces.clear();
        model.board_failed = true;
        w.apply_feed(FeedEvent::Snapshot(Box::new(Snapshot { sidebar: Some(model), ..Default::default() })), window, cx);
    });
    draw(cx, h);
    assert!(state.ended().is_empty());
    assert_eq!(kept(cx, h, &rv("r-1")).len(), 2);
}
