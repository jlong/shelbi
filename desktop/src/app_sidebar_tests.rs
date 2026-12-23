//! The Figma sidebar's window behavior (`dt-figma-sidebar`): the sidebar's
//! chords (⌘O ⌘I ⌘L ⌘D open the nav views, ⌃1 to ⌃9 the numbered rows, even
//! from a focused terminal), the sections collapsing and expanding and the
//! project remembering it, the Zen pill, and the tab bar's Search and
//! Toggle sidebar buttons.
//!
//! The window is the smoke test's headless one ([`Harness`]): one review
//! (`T-9`, queued) and one working workspace (`alpha-1`), so `alpha-1` is ⌃1
//! and `T-9` is ⌃2.

use std::rc::Rc;

use gpui::TestAppContext;

use super::smoke::Harness;
use super::*;

fn calls_of(kind: CommandKind) -> Vec<HostCall> {
    let mut calls = Vec::new();
    commands::dispatch_command(&kind, &mut calls);
    calls
}

fn open(cx: &mut TestAppContext) -> Harness {
    let mut h = Harness::open(cx);
    // Sections fold closed and open in an instant here (the fold itself is
    // `app_fold_tests`').
    h.window.update(&mut h.cx, |w, _| w.reduce_motion = Rc::new(|| true));
    h.focus_window();
    h.take_calls();
    h
}

#[gpui::test]
fn the_nav_chords_open_their_views(cx: &mut TestAppContext) {
    let mut h = open(cx);
    for (keystroke, view) in [
        ("cmd-o", View::Session("orch".into())),
        ("cmd-i", View::Issues),
        ("cmd-l", View::Changelog),
    ] {
        h.key(&crate::keys::test_keys::app_spec(keystroke));
        assert_eq!(h.take_calls(), calls_of(CommandKind::ShowView(view)), "{keystroke}");
    }
    // Documentation is off the nav (Settings ▸ Navigation's default): its
    // chord points at nothing until its row is shown.
    h.key(&crate::keys::test_keys::app_spec("cmd-d"));
    assert_eq!(h.take_calls(), Vec::new(), "no chord for a hidden view");
    h.window.update(&mut h.cx, |w, _| {
        w.model.nav = shelbi_app::view::nav_items(&[shelbi_core::NavView::Orchestrator, shelbi_core::NavView::Docs]);
    });
    h.key(&crate::keys::test_keys::app_spec("cmd-d"));
    assert_eq!(h.take_calls(), calls_of(CommandKind::ShowView(View::Docs)), "cmd-d");
    h.key(&crate::keys::test_keys::app_spec("cmd-i"));
    assert_eq!(h.take_calls(), Vec::new(), "Issues is off the nav now");
}

#[gpui::test]
fn the_numbered_chords_open_their_rows(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    assert_eq!(
        h.take_calls(),
        calls_of(CommandKind::FocusWorkspace {
            workspace: "alpha-1".into()
        })
    );
    let selected = h.window.read_with(&h.cx, |w, cx| w.selected(cx));
    assert_eq!(selected, Some(SidebarTarget::Workspace("alpha-1".into())), "its row is selected");
    h.key(&crate::keys::test_keys::row_spec("ctrl-2"));
    assert_eq!(
        h.take_calls(),
        calls_of(CommandKind::LoadReview {
            task_id: "T-9".into()
        })
    );
    // Nothing is numbered 3.
    h.key(&crate::keys::test_keys::row_spec("ctrl-3"));
    assert!(h.take_calls().is_empty());
}

#[gpui::test]
fn a_collapsed_sections_chord_still_opens_its_row(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.click_selector("sidebar-section-Workspaces");
    h.draw();
    assert!(h.cx.debug_bounds("sidebar-ws-alpha-1").is_none());
    h.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    assert_eq!(
        h.take_calls(),
        calls_of(CommandKind::FocusWorkspace {
            workspace: "alpha-1".into()
        })
    );
}

#[gpui::test]
fn the_window_takes_the_sidebar_chords_from_a_terminal(cx: &mut TestAppContext) {
    let h = open(cx);
    let keymaps = h.window.read_with(&h.cx, |w, _| w.keymaps.clone());
    for spec in ["super-o", "super-i", "super-l", "super-d", "super-1", "super-9", "ctrl-1", "ctrl-9"] {
        let chord = crate::keys::app_chord(&crate::keys::test_keys::row_spec(spec));
        assert!(takes_from_terminal(&keymaps, chord), "{spec}");
    }
    let plain = crate::keys::app_chord("super-p");
    assert!(!takes_from_terminal(&keymaps, plain));
    let zero = shelbi_state::keymap::KeyChord::parse(&crate::keys::test_keys::row_spec("ctrl-0")).unwrap();
    assert!(!takes_from_terminal(&keymaps, zero), "no row 0");
}

#[gpui::test]
fn a_section_collapses_expands_and_is_remembered(cx: &mut TestAppContext) {
    let mut h = open(cx);
    assert!(h.cx.debug_bounds("sidebar-review-T-9").is_some());
    h.click_selector("sidebar-section-Queued for Review");
    h.draw();
    assert!(h.cx.debug_bounds("sidebar-review-T-9").is_none(), "collapsed");
    assert!(h.cx.debug_bounds("sidebar-section-Queued for Review").is_some(), "the header stays");

    // The project's view state carries it, and a window adopting that state
    // draws the section collapsed.
    let saved = h
        .window
        .read_with(&h.cx, |w, cx| w.view_state_to_save(cx))
        .map(|(_, s)| s)
        .expect("a project is shown");
    assert_eq!(saved.collapsed_sections, ["queued"]);

    h.click_selector("sidebar-section-Queued for Review");
    h.draw();
    assert!(h.cx.debug_bounds("sidebar-review-T-9").is_some(), "expanded again");

    h.window.update(&mut h.cx, |w, cx| {
        w.adopt_view_state(saved);
        cx.notify();
    });
    h.draw();
    assert!(h.cx.debug_bounds("sidebar-review-T-9").is_none(), "restored collapsed");
}

#[gpui::test]
fn collapsing_a_section_keeps_the_selection_on_its_row(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.key(&crate::keys::test_keys::row_spec("ctrl-2"));
    h.take_calls();
    // Collapse the Workspaces section above the selected review.
    h.click_selector("sidebar-section-Workspaces");
    let selected = h.window.read_with(&h.cx, |w, cx| w.selected(cx));
    assert_eq!(selected, Some(SidebarTarget::Review("T-9".into())));
}

#[gpui::test]
fn the_zen_pill_toggles_zen(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.click_selector("sidebar-zen");
    assert_eq!(h.take_calls(), calls_of(CommandKind::ToggleZen));
}

#[gpui::test]
fn search_opens_the_palette_and_the_header_toggles_the_sidebar(cx: &mut TestAppContext) {
    let mut h = open(cx);
    // The header's Search opens the palette (the tab bar has none).
    assert!(h.cx.debug_bounds("tab-bar-search").is_none());
    h.click_selector("sidebar-search");
    assert!(h.window.read_with(&h.cx, |w, _| w.overlay.is_some()), "Search opens the palette");
    h.window.update(&mut h.cx, |w, cx| {
        w.overlay = None;
        cx.notify();
    });

    // Instant here: the slide itself is `app_column_tests`'s.
    h.window.update(&mut h.cx, |w, _| w.reduce_motion = std::rc::Rc::new(|| true));
    let bar = h.cx.debug_bounds("tab-bar").expect("the tab bar");
    h.click_selector("sidebar-toggle");
    h.draw();
    assert!(h.window.read_with(&h.cx, |w, _| w.collapsed));
    assert!(h.cx.debug_bounds("sidebar").is_none(), "the column is hidden");
    assert!(h.cx.debug_bounds("sidebar-toggle").is_none(), "the header and its toggle with it");
    assert_eq!(h.cx.debug_bounds("tab-bar"), Some(bar), "the tab bar stays put");
    // The tab bar's toggle brings it back, and leaves with it.
    h.click_selector("tab-bar-sidebar");
    h.draw();
    assert!(!h.window.read_with(&h.cx, |w, _| w.collapsed));
    assert!(h.cx.debug_bounds("sidebar").is_some());
    assert!(h.cx.debug_bounds("tab-bar-sidebar").is_none());
    // The shortcut's action (View ▸ Toggle Sidebar, ⌃⌘S) still toggles it.
    h.cx.dispatch_action(crate::app::ToggleSidebar);
    h.draw();
    assert!(h.window.read_with(&h.cx, |w, _| w.collapsed), "the shortcut hides it");
    h.cx.dispatch_action(crate::app::ToggleSidebar);
    h.draw();
    assert!(!h.window.read_with(&h.cx, |w, _| w.collapsed), "and shows it");
}

#[gpui::test]
fn the_go_menu_names_changelog_with_the_sidebar_chords(cx: &mut TestAppContext) {
    use crate::menus::tree::{self, MenuEntry, WindowFacts};
    let h = open(cx);
    let model = h.window.read_with(&h.cx, |w, _| w.command_model());
    let menus = tree::build(&model, &Keymaps::default(), WindowFacts::default());
    let go = menus.menus.iter().find(|m| m.title == "Go").expect("a Go menu");
    let item = |title: &str| {
        go.items
            .iter()
            .find_map(|e| match e {
                MenuEntry::Item(i) if i.title == title => Some(i.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("Go ▸ {title}"))
    };
    let label = |mac: &'static str, linux: &'static str| Some(if crate::keys::MAC { mac } else { linux });
    assert_eq!(item("Orchestrator").shortcut.map(|s| s.display).as_deref(), label("⌘O", "Ctrl+Shift+O"));
    assert_eq!(item("Issues").shortcut.map(|s| s.display).as_deref(), label("⌘I", "Ctrl+Shift+I"));
    assert_eq!(item("Changelog").shortcut.map(|s| s.display).as_deref(), label("⌘L", "Ctrl+Shift+L"));
}

/// With the daemon unreachable a workspace can't open: a click, its chord
/// or the palette says so in a toast and opens nothing
/// (`sidebar-unreachable-not-idle`). Reachable again, it opens.
#[gpui::test]
fn an_unreachable_daemon_refuses_to_open_a_workspace(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.window.update(&mut h.cx, |w, _| w.link = Some(DaemonLink::Polling));
    h.draw();
    let note = shelbi_app::daemon_link::unreachable_open_note("alpha-1");
    let toast = |h: &Harness| h.window.read_with(&h.cx, |w, cx| w.toast_showing(cx)).map(|t| t.text);

    h.click_selector("sidebar-ws-alpha-1");
    assert!(h.take_calls().is_empty(), "nothing opened");
    assert_eq!(toast(&h).as_deref(), Some(note.as_str()));
    let selected = h.window.read_with(&h.cx, |w, cx| w.selected(cx));
    assert_ne!(selected, Some(SidebarTarget::Workspace("alpha-1".into())), "the selection stays");

    h.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    assert!(h.take_calls().is_empty(), "nor from its chord");
    h.window.update_in(&mut h.cx, |w, window, cx| {
        w.run(CommandKind::FocusWorkspace { workspace: "alpha-1".into() }, window, cx)
    });
    assert!(h.take_calls().is_empty(), "nor from the palette");

    h.window.update(&mut h.cx, |w, _| w.link = Some(DaemonLink::Live));
    h.click_selector("sidebar-ws-alpha-1");
    assert_eq!(
        h.take_calls(),
        calls_of(CommandKind::FocusWorkspace {
            workspace: "alpha-1".into()
        })
    );
}
