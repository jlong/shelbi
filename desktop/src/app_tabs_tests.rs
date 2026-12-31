//! The project tabs (`project-tabs`): the tab bar across the top of the
//! window (Figma `Tabs`, 2792:33339) over the sidebar, which no longer has a
//! titlebar row or a project switcher; one tab per open project in its saved
//! order; a click switches, the hovered tab's `×` closes; the `+` tab opens a
//! New tab; ⌘1 to ⌘9 pick the tabs and holding ⌘ shows their badges.
//!
//! The window is the smoke test's headless one ([`Harness`], on `alpha`),
//! with a project catalog in memory (nothing reads the disk) and Reduce
//! Motion on, so the menu lands at once. Switching itself (and the close's
//! neighbor) is `app_window_tests`'s, where windows switch for real.

use std::rc::Rc;

use gpui::{point, px, size, Bounds, Modifiers, MouseButton, Pixels, TestAppContext};

use super::smoke::Harness;
use super::*;
use crate::projects::ProjectEntry;
use crate::views::tab_bar::TabMenuRow;

const PROJECTS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];

/// The window on `alpha`, with `open` recorded open and `saved` the tab
/// order its state kept.
pub(super) fn open(cx: &mut TestAppContext, open: &[&str], saved: &[&str]) -> Harness {
    let mut h = Harness::open(cx);
    let catalog = Catalog::with(
        PROJECTS
            .iter()
            .map(|name| ProjectEntry {
                name: name.to_string(),
                // A display name unlike the id, to see which a tab shows.
                label: format!("{name} app"),
            })
            .collect(),
        Vec::new(),
    );
    catalog.set_open(open);
    h.cx.update(|_, cx| cx.set_global(catalog));
    let saved: Vec<String> = saved.iter().map(|s| s.to_string()).collect();
    h.window.update(&mut h.cx, |w, cx| {
        w.reduce_motion = Rc::new(|| true);
        w.tabs = ProjectTabs::new(saved);
        w.sync_tabs(cx);
    });
    h.draw();
    h
}

pub(super) fn bounds(h: &mut Harness, selector: &'static str) -> Bounds<Pixels> {
    h.draw();
    h.cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"))
}

pub(super) fn drawn(h: &mut Harness, selector: &'static str) -> bool {
    h.draw();
    h.cx.debug_bounds(selector).is_some()
}

/// Where the strip's first tab starts, as the bar measured it (`first_x`:
/// past the lead, the toggle and the machine switcher, whichever show).
fn first_x(h: &Harness) -> Pixels {
    px(h.window.read_with(&h.cx, |w, _| w.tab_reorder.layout.borrow().first_x))
}

fn order(h: &Harness) -> Vec<String> {
    h.window.read_with(&h.cx, |w, _| w.tabs.order().to_vec())
}

#[gpui::test]
fn the_tab_bar_spans_the_window_over_the_sidebar(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let viewport = h.cx.update(|window, _| window.viewport_size());
    let bar = bounds(&mut h, "tab-bar");
    assert_eq!(bar.origin, point(px(0.0), px(0.0)));
    assert_eq!(bar.size, size(viewport.width, px(52.0)), "full width, 52pt");

    // No toolbar: the tabs start 20pt past the traffic lights, each a 40pt
    // pill in a 48pt slot under 4pt of room, 8pt from the next.
    assert!(!drawn(&mut h, "tab-bar-sidebar"), "no toggle while the sidebar shows");
    let alpha = bounds(&mut h, "tab-alpha");
    assert_eq!(alpha.left(), first_x(&h));
    assert_eq!(first_x(&h), px(tab_bar::LEAD_X), "no remote: no switcher before it");
    assert_eq!((alpha.top(), alpha.size.height), (px(4.0), px(48.0)));

    // Nothing at the bar's right end: Search is the sidebar header's.
    assert_no_tab_bar_search(&mut h);
    let shown = h.window.read_with(&h.cx, |w, _| w.palette_chord.clone());
    assert_eq!(shown, if crate::keys::MAC { "⌘K" } else { "Ctrl+Shift+K" }, "the app's palette chord, not the TUI's ⌃P");

    let beta = bounds(&mut h, "tab-beta");
    let plus = bounds(&mut h, "tab-plus");
    assert_eq!(beta.left(), alpha.right());
    assert_eq!(plus.left(), beta.right());
    assert_eq!(plus.size, size(px(48.0), px(48.0)));
    let pills = ["tab-pill-alpha", "tab-pill-beta"].map(|p| bounds(&mut h, p));
    for (pill, slot) in pills.iter().zip([alpha, beta]) {
        assert_eq!(*pill, slot.inset(px(4.0)), "4pt all round");
        assert_eq!(pill.size.height, px(40.0));
    }
    // The `+` is a toolbar button, 8pt past the last tab's slot.
    let button = bounds(&mut h, "tab-pill-new-tab");
    assert_eq!(button, plus.inset(px(8.0)));
    assert_eq!((button.left() - beta.right(), button.size), (px(8.0), size(px(32.0), px(32.0))));
    assert_eq!(pills[1].left() - pills[0].right(), px(8.0));
    // The pill's middle is the traffic lights'.
    assert_eq!(pills[0].center().y, px(sidebar::TITLEBAR_CENTER_Y));
    // 12 before the dot's box, 8 between, 16 after the name.
    let (lead, name) = (bounds(&mut h, "tab-dot-alpha"), bounds(&mut h, "tab-name-alpha"));
    assert_eq!(lead.left() - pills[0].left(), px(12.0));
    assert_eq!(name.left() - lead.right(), px(8.0));
    assert_eq!(pills[0].right() - name.right(), px(16.0));

    // The sidebar starts under the bar with its 58pt header row (the
    // project's name, then Search and Toggle sidebar, 32pt, 4pt apart, 8pt
    // from its right edge), then the nav 8pt down: no project switcher.
    let sidebar = bounds(&mut h, "sidebar");
    assert_eq!(sidebar.top(), px(56.0), "4pt under the bar");
    let header = bounds(&mut h, "sidebar-header");
    assert_eq!((header.top(), header.size.height), (sidebar.top(), px(58.0)));
    assert!(drawn(&mut h, "sidebar-header-name"));
    let search = bounds(&mut h, "sidebar-search");
    let toggle = bounds(&mut h, "sidebar-toggle");
    assert_eq!((search.size, toggle.size), (size(px(32.0), px(32.0)), size(px(32.0), px(32.0))));
    assert_eq!(search.right() + px(4.0), toggle.left());
    assert_eq!(toggle.right() + px(8.0), header.right());
    assert_eq!(search.top(), header.top() + px(13.0), "centered in the 58pt row");
    // It names the shown project as its tab does.
    let (title, tab) = h.window.read_with(&h.cx, |w, cx| {
        let tabs = w.tab_props(cx);
        let selected = tabs.iter().find(|t| t.selected).map(|t| t.label.to_string());
        (sidebar::header_title(&w.model).to_string(), selected)
    });
    assert_eq!(Some(title), tab, "the header says what the selected tab says");
    let orchestrator = bounds(&mut h, "sidebar-nav-Orchestrator");
    assert_eq!(orchestrator.top(), sidebar.top() + px(58.0 + 8.0), "the frame's nav at y 58, 8pt in");
    for gone in ["sidebar-project-title", "sidebar-collapse"] {
        assert!(h.cx.debug_bounds(gone).is_none(), "{gone} is gone");
    }
}

/// What a drag from the 4pt of room over the tabs asks of the window: to
/// move. Not on Windows, where that room is under the band that resizes the
/// window from its top edge (`window_controls::over`), which takes the press.
/// Only a maximized window, with no band, moves from there.
const OVER_THE_TABS: &[crate::elements::window_drag::test_log::Call] =
    if cfg!(windows) { &[] } else { &[crate::elements::window_drag::test_log::Call::Move] };

#[gpui::test]
fn hiding_the_sidebar_keeps_the_tab_bar_in_place(cx: &mut TestAppContext) {
    use crate::elements::{window_controls, window_drag::test_log};
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let bar = bounds(&mut h, "tab-bar");
    let alpha = bounds(&mut h, "tab-alpha");
    h.click_selector("sidebar-toggle");
    assert!(h.window.read_with(&h.cx, |w, _| w.collapsed));
    assert!(!drawn(&mut h, "sidebar"));
    assert_eq!(bounds(&mut h, "tab-bar"), bar);
    // The sidebar's Search goes with it: the bar gains only the toggle.
    assert_no_tab_bar_search(&mut h);
    // The tabs step right to make room for the tab bar's toggle.
    let toggle = bounds(&mut h, "tab-bar-sidebar");
    assert_eq!(toggle.origin, point(px(tab_bar::LEAD_X), px(12.0)));
    assert_eq!(toggle.size, size(px(32.0), px(32.0)));
    assert_eq!(bounds(&mut h, "tab-pill-alpha").left(), toggle.right() + px(8.0));
    // The room over the toggle moves the window, as over the tabs.
    window_controls::test_log::assert_clear(&mut h.cx, &["tab-bar-sidebar", "tab-alpha", "tab-plus"]);
    let above = point(toggle.center().x, px(sidebar::TITLEBAR_TOP / 2.0));
    assert_eq!(test_log::drag_from(&mut h.cx, above), OVER_THE_TABS);
    h.click_selector("tab-bar-sidebar");
    assert!(drawn(&mut h, "sidebar"));
    assert_eq!(bounds(&mut h, "tab-bar"), bar);
    assert_eq!(bounds(&mut h, "tab-alpha"), alpha, "the tabs are back");
}

#[gpui::test]
fn one_tab_per_open_project_in_the_saved_order(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["gamma", "alpha"]);
    // The saved order kept, beta (open, without a tab) after it.
    assert_eq!(order(&h), ["gamma", "alpha", "beta"]);
    let left = |h: &mut Harness, s| bounds(h, s).left();
    assert!(left(&mut h, "tab-gamma") < left(&mut h, "tab-alpha"));
    assert!(left(&mut h, "tab-alpha") < left(&mut h, "tab-beta"));
    assert!(!drawn(&mut h, "tab-delta"), "delta isn't open");
    // Saved with the window's state.
    let saved: Vec<String> = h.window.read_with(&h.cx, |w, _| w.window_state.tabs.iter().map(ToString::to_string).collect());
    assert_eq!(saved, order(&h));
    // Each tab says its project's display name; this window's is selected.
    let tabs = h.window.read_with(&h.cx, |w, cx| w.tab_props(cx));
    let shown: Vec<(&str, &str, bool)> = tabs.iter().map(|t| (t.name.as_str(), t.label.as_ref(), t.selected)).collect();
    assert_eq!(shown, [("gamma", "gamma app", false), ("alpha", "alpha", true), ("beta", "beta app", false)]);

    // Quit elsewhere: the tab goes. This window's own stays, open or not.
    h.cx.update(|_, cx| cx.global::<Catalog>().set_open(&["beta"]));
    h.window.update(&mut h.cx, |w, cx| w.sync_tabs(cx));
    assert_eq!(order(&h), ["alpha", "beta"]);
    assert!(!drawn(&mut h, "tab-gamma"));
}

#[gpui::test]
fn the_tab_order_survives_a_restart(cx: &mut TestAppContext) {
    let saved = WindowState {
        tabs: vec![ProjectKey::local("gamma"), ProjectKey::local("beta")],
        ..Default::default()
    };
    // A window built from the saved state keeps the order, its own
    // project at the end when the order lacked it.
    cx.update(|cx| {
        cx.set_global(crate::theme::Theme::resolve(
            shelbi_state::ThemePreference::Dark,
            gpui::WindowAppearance::Dark,
        ));
        gpui_kit::init(cx);
    });
    let handle = cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            cx.new(|cx| ShelbiWindow::build("alpha", saved.clone(), window, cx))
        })
        .unwrap()
    });
    let (tabs, state) = cx
        .update(|cx| handle.read_with(cx, |w, _| (w.tabs.order().to_vec(), w.window_state.tabs.clone())))
        .unwrap();
    assert_eq!(tabs, ["gamma", "beta", "alpha"]);
    assert_eq!(state.iter().map(ToString::to_string).collect::<Vec<_>>(), tabs, "and saves it back");
}

#[gpui::test]
fn clicking_a_tab_switches_to_its_project(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    h.take_calls();
    h.click_selector("tab-beta");
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);
}

#[gpui::test]
fn a_hovered_tab_shows_a_close_button_that_asks_first(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    assert!(!drawn(&mut h, "tab-close-beta"), "a dot at rest");
    let beta = bounds(&mut h, "tab-beta");
    h.cx.simulate_mouse_move(beta.center(), None, Modifiers::none());
    assert!(drawn(&mut h, "tab-close-beta"), "the × while hovered");
    assert!(!drawn(&mut h, "tab-close-alpha"));
    let close = bounds(&mut h, "tab-close-beta");
    assert!(beta.contains(&close.origin) && close.size.width == px(16.0), "in the dot's 16pt slot");

    h.take_calls();
    h.click_selector("tab-close-beta");
    assert!(h.cx.has_pending_prompt(), "closing stops agents: it asks");
    assert!(h.take_calls().is_empty(), "the click doesn't also switch to it");
    h.cx.simulate_prompt_answer("Cancel");
    h.cx.run_until_parked();
    assert_eq!(order(&h), ["alpha", "beta"], "cancelled: the tab stays");

    // Off the tab, the dot is back.
    h.cx.simulate_mouse_move(point(px(700.0), px(400.0)), None, Modifiers::none());
    assert!(!drawn(&mut h, "tab-close-beta"));
}

/// The `+` opens a New tab (`new-tab-launch`, its own tests in
/// `app_new_tab_tests`), never a menu: no command runs, no project is asked
/// for.
#[gpui::test]
fn the_plus_opens_a_new_tab_not_a_menu(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    h.cx.update(|_, cx| {
        let deps = crate::views::launch::Deps {
            load: std::sync::Arc::new(|_| shelbi_app::launch::LaunchModel::default()),
            ..crate::views::launch::deps(cx)
        };
        cx.set_global(crate::views::launch::TestDeps(deps));
    });
    h.take_calls();
    h.click_selector("tab-plus");
    assert!(h.take_calls().is_empty(), "the window's own");
    assert_eq!(order(&h), ["alpha", "beta", crate::project_tabs::NEW_TAB]);
    assert!(h.window.read_with(&h.cx, |w, _| w.on_new_tab()));
    assert!(drawn(&mut h, "tab-new-tab") && drawn(&mut h, "launch"));
    for gone in ["tab-menu", "tab-menu-add"] {
        assert!(!drawn(&mut h, gone), "{gone} is gone");
    }
}

#[gpui::test]
fn command_digits_pick_the_tabs_and_holding_command_shows_them(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["beta", "alpha", "gamma"]);
    h.take_calls();
    h.key(&crate::keys::test_keys::app_spec("cmd-1"));
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);
    h.key(&crate::keys::test_keys::app_spec("cmd-2"));
    assert!(h.take_calls().is_empty(), "alpha shows already");
    h.key(&crate::keys::test_keys::app_spec("cmd-3"));
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("gamma".into())]);
    h.key(&crate::keys::test_keys::app_spec("cmd-4"));
    assert!(h.take_calls().is_empty(), "no fourth tab");

    assert!(!drawn(&mut h, "tab-hotkey-beta"), "hidden at rest");
    h.cx.simulate_modifiers_change(app_modifier());
    for badge in ["tab-hotkey-beta", "tab-hotkey-alpha", "tab-hotkey-gamma"] {
        assert!(drawn(&mut h, badge), "{badge} while ⌘ is held");
    }
    let beta = bounds(&mut h, "tab-beta");
    assert!(beta.contains(&bounds(&mut h, "tab-hotkey-beta").origin), "inside its tab");
    // Another modifier with it is another chord: no badges.
    h.cx.simulate_modifiers_change(Modifiers::command_shift());
    assert!(!drawn(&mut h, "tab-hotkey-beta"));
    h.cx.simulate_modifiers_change(Modifiers::none());
    assert!(!drawn(&mut h, "tab-hotkey-beta"));
}

/// The app modifier alone: ⌘, or Ctrl+Shift off macOS.
fn app_modifier() -> Modifiers {
    if crate::keys::MAC {
        Modifiers::command()
    } else {
        Modifiers { control: true, shift: true, ..Modifiers::none() }
    }
}

/// `alpha`, `beta`, `gamma` and `delta` open under a long, an ordinary, a
/// very short and a cut short name.
fn open_named(cx: &mut TestAppContext) -> Harness {
    let mut h = open(cx, &[], &[]);
    let names = [
        ("alpha", "Twirl Dress-Up Studio"),
        ("beta", "Website"),
        ("gamma", "i"),
        ("delta", "The Annual Conference Registration And Travel Site"),
    ];
    let entries = names.iter().map(|(name, label)| ProjectEntry { name: name.to_string(), label: label.to_string() });
    let catalog = Catalog::with(entries.collect(), Vec::new());
    catalog.set_open(&PROJECTS);
    h.cx.update(|_, cx| cx.set_global(catalog));
    h.window.update(&mut h.cx, |w, cx| {
        w.tabs = ProjectTabs::new(PROJECTS.map(String::from).to_vec());
        w.sync_tabs(cx);
    });
    h.draw();
    h
}

/// Holding ⌘ puts each tab's shortcut over its name (`tab-shortcut-overlay`):
/// nothing in the title bar changes its size or place, going in or out.
#[gpui::test]
fn holding_command_moves_nothing_in_the_tab_bar(cx: &mut TestAppContext) {
    const PARTS: [&str; 17] = [
        "tab-alpha", "tab-beta", "tab-gamma", "tab-delta",
        "tab-pill-alpha", "tab-pill-beta", "tab-pill-gamma", "tab-pill-delta",
        "tab-name-alpha", "tab-name-beta", "tab-name-gamma", "tab-name-delta",
        "tab-dot-alpha", "tab-dot-beta", "tab-dot-gamma", "tab-dot-delta",
        "tab-bar-drag-end",
    ];
    let mut h = open_named(cx);
    for new_tab in [false, true] {
        if new_tab {
            h.cx.update(|_, cx| {
                let deps = crate::views::launch::Deps {
                    load: std::sync::Arc::new(|_| shelbi_app::launch::LaunchModel::default()),
                    ..crate::views::launch::deps(cx)
                };
                cx.set_global(crate::views::launch::TestDeps(deps));
            });
            h.click_selector("tab-plus");
            // Off the bar: a tab under the pointer has an × for its dot.
            h.cx.simulate_mouse_move(point(px(700.0), px(400.0)), None, Modifiers::none());
        }
        let plus = if new_tab { "tab-new-tab" } else { "tab-plus" };
        let measure = |h: &mut Harness| PARTS.iter().chain([&plus]).map(|p| (*p, bounds(h, p))).collect::<Vec<_>>();
        let up = measure(&mut h);
        h.cx.simulate_modifiers_change(app_modifier());
        assert!(drawn(&mut h, "tab-hotkey-alpha"), "⌘ is held");
        assert_eq!(drawn(&mut h, "tab-hotkey-new-tab"), new_tab);
        assert_eq!(measure(&mut h), up, "held, New tab: {new_tab}");
        h.cx.simulate_modifiers_change(Modifiers::none());
        assert!(!drawn(&mut h, "tab-hotkey-alpha"), "⌘ is up");
        assert_eq!(measure(&mut h), up, "released, New tab: {new_tab}");
    }
}

/// The shortcut is over the end of its tab: inside the pill, past the dot
/// however short the name.
#[gpui::test]
fn a_tabs_shortcut_is_over_the_end_of_its_name(cx: &mut TestAppContext) {
    let mut h = open_named(cx);
    h.cx.simulate_modifiers_change(app_modifier());
    for [pill, name, dot, badge] in [
        ["tab-pill-alpha", "tab-name-alpha", "tab-dot-alpha", "tab-hotkey-alpha"],
        ["tab-pill-beta", "tab-name-beta", "tab-dot-beta", "tab-hotkey-beta"],
        ["tab-pill-gamma", "tab-name-gamma", "tab-dot-gamma", "tab-hotkey-gamma"],
        ["tab-pill-delta", "tab-name-delta", "tab-dot-delta", "tab-hotkey-delta"],
    ] {
        let [pill, name, dot, badge] = [pill, name, dot, badge].map(|s| bounds(&mut h, s));
        assert!(badge.left() < name.right(), "over the name: {badge:?} {name:?}");
        assert!(badge.right() <= pill.right(), "inside the pill: {badge:?} {pill:?}");
        assert_eq!(badge.center().y, pill.center().y);
        assert!(badge.left() >= dot.right(), "clear of the dot: {badge:?} {dot:?}");
    }
    let (pill, badge) = (bounds(&mut h, "tab-pill-alpha"), bounds(&mut h, "tab-hotkey-alpha"));
    assert_eq!(pill.right() - badge.right(), px(12.0), "4pt into the 16pt after the name");
}

/// The tab is the tab under its shortcut: a press on it is the tab's, the
/// pointer over it hovers the tab, and a right-click there opens its
/// menu.
#[gpui::test]
fn a_shortcut_over_a_tab_takes_no_clicks(cx: &mut TestAppContext) {
    let mut h = open_named(cx);
    h.cx.simulate_modifiers_change(app_modifier());
    let badge = bounds(&mut h, "tab-hotkey-beta").center();
    h.cx.simulate_mouse_move(badge, None, app_modifier());
    assert!(drawn(&mut h, "tab-close-beta"), "the tab is hovered");
    assert!(drawn(&mut h, "tab-hotkey-beta"), "and still says its shortcut");
    h.take_calls();
    h.cx.simulate_click(badge, app_modifier());
    h.cx.run_until_parked();
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);

    h.cx.simulate_mouse_down(badge, MouseButton::Right, app_modifier());
    h.cx.simulate_mouse_up(badge, MouseButton::Right, app_modifier());
    h.draw();
    let menu = h.window.read_with(&h.cx, |w, _| w.tab_menu.project().map(str::to_string));
    assert_eq!(menu.as_deref(), Some("beta"));
}

#[gpui::test]
fn a_users_own_control_digit_binding_stays_theirs(cx: &mut TestAppContext) {
    let _ = cx;
    let chord = shelbi_state::keymap::KeyChord::parse(&crate::keys::test_keys::row_spec("ctrl-1")).unwrap();
    let defaults = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
    assert_eq!(window_chord(&defaults, &chord), Some(NavChord::Row(1)));
    let yaml = format!("defaults:\n  global:\n    zen_toggle: {}\n", crate::keys::test_keys::row_spec("ctrl-1"));
    let (custom, diags) = shelbi_state::keymap::validate_keymaps_yaml(&yaml, None);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(window_chord(&custom, &chord), None, "the keys.yaml binding wins");
    // A tab chord isn't the user's to take (keys.yaml has no ⌘ digits).
    let tab = crate::keys::app_chord("super-1");
    assert_eq!(window_chord(&custom, &tab), Some(NavChord::Tab(1)));
}

#[gpui::test]
fn a_project_opened_elsewhere_gets_a_tab(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha"], &[]);
    // Opened from another window or a terminal since the tabs last synced.
    h.cx.update(|_, cx| cx.global::<Catalog>().set_open(&["alpha", "gamma"]));
    h.window.update(&mut h.cx, |w, cx| w.sync_tabs(cx));
    assert_eq!(order(&h), ["alpha", "gamma"]);
    assert!(drawn(&mut h, "tab-gamma"));
}

/// The tabs' `(name, working)` as the bar draws them.
fn working_tabs(h: &mut Harness) -> Vec<(String, bool)> {
    h.cx.update(|_, cx| {
        h.window
            .read(cx)
            .tab_props(cx)
            .into_iter()
            .map(|t| (t.name, t.working))
            .collect()
    })
}

/// A tab's dot pulses while its project has work in progress, whichever
/// project the window shows: work starting in another open project (a task
/// dispatched there) makes its tab pulse without a switch, and it stops when
/// the work does. The current project's dot is solid while it is idle.
#[gpui::test]
fn a_tab_pulses_while_its_project_has_work_in_progress(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    assert_eq!(working_tabs(&mut h), [("alpha".into(), false), ("beta".into(), false)]);

    // The daemon reports beta's workspace working (the catalog's watcher
    // re-read it): every window repaints.
    h.cx.update(|_, cx| {
        cx.global::<Catalog>().set_working(&["beta"]);
        liveness_changed(cx);
    });
    h.draw();
    assert_eq!(working_tabs(&mut h), [("alpha".into(), false), ("beta".into(), true)]);

    // The current project working too, then beta's agent going idle.
    h.cx.update(|_, cx| {
        cx.global::<Catalog>().set_working(&["alpha"]);
        liveness_changed(cx);
    });
    h.draw();
    assert_eq!(working_tabs(&mut h), [("alpha".into(), true), ("beta".into(), false)]);
}

/// macOS animates a working tab's dot itself, over all gpui draws, so the
/// dot is gpui's again under anything that can be over the tabs.
#[gpui::test]
fn a_working_tabs_dot_is_the_systems_only_with_nothing_over_it(cx: &mut TestAppContext) {
    type Step = fn(&mut Harness);
    fn on_window(h: &mut Harness, act: impl FnOnce(&mut ShelbiWindow, &mut Window, &mut Context<ShelbiWindow>)) {
        h.window.update_in(&mut h.cx, |w, window, cx| act(w, window, cx));
        h.draw();
    }
    let layers = crate::elements::breathing::tests::Fakes::on();
    let mut h = open(cx, &["alpha", "beta"], &[]);
    h.cx.update(|_, cx| {
        cx.global::<Catalog>().set_working(&["beta"]);
        liveness_changed(cx);
    });
    h.draw();
    let wait = |h: &mut Harness| {
        // Still for 400 ms, then to the end of a breath in or out.
        for _ in 0..22 {
            h.cx.executor().advance_clock(std::time::Duration::from_millis(50));
            h.cx.run_until_parked();
        }
    };
    wait(&mut h);
    assert_eq!(layers.count(), 1, "the system has beta's dot");
    let dot = bounds(&mut h, "tab-dot-beta");
    assert_eq!(layers.shown.borrow()[0].1.center, dot.center(), "right over it");

    let over: [(&str, Step, Step); 3] = [
        ("the palette", |h| on_window(h, |w, window, cx| w.open_palette(window, cx)), |h| {
            on_window(h, |w, window, cx| w.close_overlay(window, cx))
        }),
        (
            "a tab's menu",
            |h| {
                right_click(h, "tab-alpha");
            },
            |h| on_window(h, |w, _, _| w.tab_menu.close((w.clock)())),
        ),
        ("Contact Us", |h| {
            on_window(h, |w, window, cx| w.open_feedback(window, cx));
            assert!(h.window.read_with(&h.cx, |w, _| w.modal_open()));
        }, |h| {
            on_window(h, |w, window, cx| w.close_feedback(window, cx))
        }),
    ];
    for (what, open, close) in over {
        open(&mut h);
        h.draw();
        assert_eq!(layers.count(), 0, "under {what} it is gpui's");
        wait(&mut h);
        assert_eq!(layers.count(), 0, "for as long as {what} is there");
        close(&mut h);
        wait(&mut h);
        assert_eq!(layers.count(), 1, "the system's again after {what}");
    }

    // Dragged, the tab's slot is empty: the ghost has its dot.
    let to = quarter(&mut h, "tab-beta", true);
    drag_tab(&mut h, "tab-beta", to);
    assert_eq!(layers.count(), 0, "a dragged tab's dot is gpui's");
    wait(&mut h);
    assert_eq!(layers.count(), 0, "for as long as it is dragged");
    release(&mut h, to);
    h.cx.simulate_mouse_move(point(px(700.0), px(500.0)), None, Modifiers::none());
    wait(&mut h);
    assert_eq!(layers.count(), 1, "the system's again after the drop");

    // The tab's × takes the dot's place under the pointer.
    let at = dot.center();
    h.cx.simulate_mouse_move(at, None, Modifiers::none());
    h.draw();
    assert!(!drawn(&mut h, "tab-dot-beta"));
    assert_eq!(layers.count(), 0, "no dot, no layer");
}

/// Resize the window to `width` wide, its height kept, and draw.
fn resize(h: &mut Harness, width: Pixels) {
    let height = h.cx.update(|window, _| window.viewport_size().height);
    h.cx.simulate_resize(size(width, height));
    h.draw();
}

/// The tab bar draws no search of its own: neither the old box nor its
/// collapsed magnifier.
fn assert_no_tab_bar_search(h: &mut Harness) {
    for gone in ["tab-bar-search", "tab-bar-search-button", "tab-bar-search-label", "tab-bar-search-chord"] {
        assert!(!drawn(h, gone), "{gone} is gone");
    }
}

#[gpui::test]
fn the_tab_bar_has_no_search_at_any_width_or_tab_count(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    assert_no_tab_bar_search(&mut h);
    // Every project open, in a narrow window, the sidebar hidden too.
    h.cx.update(|_, cx| cx.global::<Catalog>().set_open(&PROJECTS));
    h.window.update(&mut h.cx, |w, cx| w.sync_tabs(cx));
    assert_eq!(order(&h).len(), 4);
    for width in [px(1400.0), px(640.0)] {
        resize(&mut h, width);
        assert_no_tab_bar_search(&mut h);
    }
    h.click_selector("sidebar-toggle");
    assert!(drawn(&mut h, "tab-bar-sidebar"));
    assert_no_tab_bar_search(&mut h);
}

/// Rests the pointer on `selector` past gpui's tooltip delay (500ms), then
/// says whether a tooltip is drawn.
fn tooltip_on_hover(h: &mut Harness, selector: &'static str) -> bool {
    let at = bounds(h, selector).center();
    h.cx.simulate_mouse_move(at, None, Modifiers::none());
    h.cx.executor().advance_clock(std::time::Duration::from_millis(600));
    h.cx.run_until_parked();
    drawn(h, "tooltip")
}

#[gpui::test]
fn the_sidebar_search_opens_the_palette_and_names_its_chord(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let chord = h.window.read_with(&h.cx, |w, _| w.palette_chord.clone());
    let want = if crate::keys::MAC { "Search (⌘K)" } else { "Search (Ctrl+Shift+K)" };
    assert_eq!(sidebar::search_tip(&chord), want, "the tooltip's text");
    assert!(tooltip_on_hover(&mut h, "sidebar-search"), "the button shows its tooltip");
    h.cx.simulate_mouse_move(point(px(700.0), px(400.0)), None, Modifiers::none());
    h.click_selector("sidebar-search");
    assert!(h.window.read_with(&h.cx, |w, _| w.overlay.is_some()), "Search opens the palette");
}

/// Right-click the middle of `selector`'s element, returning where.
fn right_click(h: &mut Harness, selector: &'static str) -> gpui::Point<Pixels> {
    let at = bounds(h, selector).center();
    h.cx.simulate_mouse_down(at, gpui::MouseButton::Right, Modifiers::none());
    h.cx.simulate_mouse_up(at, gpui::MouseButton::Right, Modifiers::none());
    h.cx.run_until_parked();
    at
}

fn tab_menu_open(h: &Harness) -> bool {
    h.window.read_with(&h.cx, |w, _| w.tab_menu.is_open())
}

fn shown(h: &Harness) -> String {
    h.window.read_with(&h.cx, |w, _| w.project.clone())
}

#[gpui::test]
fn right_clicking_a_tab_opens_its_context_menu_at_the_pointer(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &[]);
    h.take_calls();
    let at = right_click(&mut h, "tab-beta");
    assert!(tab_menu_open(&h));
    assert!(h.take_calls().is_empty(), "a right-click doesn't switch to the tab");
    let menu = bounds(&mut h, "tab-context-menu");
    assert_eq!(menu.left(), at.x.round(), "at the pointer");
    assert_eq!(menu.top(), (at.y + px(2.0)).round(), "just under it");
    for row in ["tab-context-close", "tab-context-close-others"] {
        assert_eq!(bounds(&mut h, row).size.height, px(26.0), "{row}: the menus' row");
    }
    // Esc closes it.
    h.focus_window();
    h.key("escape");
    assert!(!tab_menu_open(&h));
    assert!(!drawn(&mut h, "tab-context-menu"), "gone at once under Reduce Motion");

    // A press outside closes it, and goes no further.
    right_click(&mut h, "tab-gamma");
    assert!(tab_menu_open(&h));
    h.cx.simulate_click(point(px(700.0), px(400.0)), Modifiers::none());
    h.cx.run_until_parked();
    assert!(!tab_menu_open(&h));
    assert!(h.take_calls().is_empty());

    // The `+` tab has none.
    right_click(&mut h, "tab-plus");
    assert!(!tab_menu_open(&h));
    assert!(!drawn(&mut h, "tab-context-menu"));
    assert!(h.take_calls().is_empty(), "nor does a right-click open a New tab");
    assert_eq!(order(&h).len(), 3, "no New tab");
}

#[gpui::test]
fn close_project_closes_the_right_clicked_tab_even_when_it_isnt_shown(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    assert_eq!(shown(&h), "alpha");
    right_click(&mut h, "tab-beta");
    h.click_selector("tab-context-close");
    assert!(!tab_menu_open(&h), "picking a row closes the menu");
    assert_eq!(
        h.cx.pending_prompt().map(|(title, _)| title),
        Some("Close beta app?".to_string()),
        "the tab's project, through the × path's confirmation"
    );
    assert_eq!(shown(&h), "alpha", "the window stays where it is");
    h.cx.simulate_prompt_answer("Cancel");
    h.cx.run_until_parked();
    assert_eq!(order(&h), ["alpha", "beta"], "cancelled: the tab stays");

    // The keyboard reaches it too.
    right_click(&mut h, "tab-beta");
    h.focus_window();
    h.key("down");
    h.key("enter");
    assert_eq!(h.cx.pending_prompt().map(|(t, _)| t), Some("Close beta app?".to_string()));
    h.cx.simulate_prompt_answer("Cancel");
}

#[gpui::test]
fn close_all_other_projects_asks_once_naming_them_then_keeps_the_tab(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &[]);
    // Selecting the kept tab switches for real: its feed is a canned one.
    let (hub, _feeds) = crate::feeds::tests::canned_hub();
    h.cx.update(|_, cx| cx.set_global(hub));
    right_click(&mut h, "tab-beta");
    h.click_selector("tab-context-close-others");
    let (title, detail) = h.cx.pending_prompt().expect("it asks");
    assert_eq!(title, "Close 2 other projects?");
    // The shown project's label is its sidebar's (the fixture's "alpha").
    assert_eq!(detail, "alpha and gamma app close and their agents stop. beta app keeps running.");
    h.cx.simulate_prompt_answer("Close Projects");
    h.cx.run_until_parked();
    h.draw();
    assert!(!h.cx.has_pending_prompt(), "one sheet for both, not one each");
    assert_eq!(shown(&h), "beta", "the right-clicked tab is selected");

    // Cancelled, nothing changes.
    let mut h2 = open(cx, &["alpha", "beta"], &[]);
    right_click(&mut h2, "tab-beta");
    h2.click_selector("tab-context-close-others");
    h2.cx.simulate_prompt_answer("Cancel");
    h2.cx.run_until_parked();
    assert_eq!(shown(&h2), "alpha");
    assert_eq!(order(&h2), ["alpha", "beta"]);
}

#[gpui::test]
fn with_one_tab_close_all_other_projects_is_disabled(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha"], &[]);
    assert_eq!(order(&h), ["alpha"]);
    right_click(&mut h, "tab-alpha");
    assert!(drawn(&mut h, "tab-context-close-others"), "listed, dimmed");
    h.click_selector("tab-context-close-others");
    assert!(!h.cx.has_pending_prompt(), "a dimmed row does nothing");
    // The keys skip it (and Move to Window, with nowhere to go).
    h.window.update(&mut h.cx, |w, _| {
        w.tab_menu.close(Instant::now());
        w.tab_menu.open("alpha", Instant::now());
    });
    h.focus_window();
    for lit in [TabMenuRow::CloseProject, TabMenuRow::Rename, TabMenuRow::CloseProject] {
        h.key("down");
        assert_eq!(h.window.read_with(&h.cx, |w, _| w.tab_menu.highlight()), Some(lit));
    }
    h.key("escape");

    // Nor does the palette offer it: no other project is open.
    let listed = |h: &Harness| {
        let model = h.window.read_with(&h.cx, |w, _| w.command_model());
        CommandRegistry::new().resolve("action:close-other-projects", &model).is_some()
    };
    assert!(!listed(&h));
    let h2 = open(cx, &["alpha", "beta"], &[]);
    assert!(listed(&h2), "with another tab it is");
}

#[gpui::test]
fn the_palettes_close_all_other_projects_keeps_the_shown_one_after_one_sheet(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &[]);
    h.take_calls();
    h.perform(vec![HostCall::CloseOtherProjects]);
    let (title, detail) = h.cx.pending_prompt().expect("it asks");
    assert_eq!(title, "Close 2 other projects?");
    assert!(detail.starts_with("beta app and gamma app close"), "{detail}");
    h.cx.simulate_prompt_answer("Close Projects");
    h.cx.run_until_parked();
    assert!(!h.cx.has_pending_prompt());
    assert_eq!(shown(&h), "alpha");
}

/// Press on `from`'s tab, then drag to `to` with the button held (past the
/// drag threshold first, as a hand would).
pub(super) fn drag_tab(h: &mut Harness, from: &'static str, to: gpui::Point<Pixels>) {
    let start = bounds(h, from).center();
    h.cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    h.cx.simulate_mouse_move(start + point(px(8.0), px(0.0)), Some(MouseButton::Left), Modifiers::none());
    h.draw();
    h.cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    h.draw();
}

pub(super) fn release(h: &mut Harness, at: gpui::Point<Pixels>) {
    h.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    h.cx.run_until_parked();
    h.draw();
}

/// A point in `selector`'s left (`right == false`) or right quarter.
fn quarter(h: &mut Harness, selector: &'static str, right: bool) -> gpui::Point<Pixels> {
    let b = bounds(h, selector);
    let x = if right { b.right() - b.size.width / 4.0 } else { b.left() + b.size.width / 4.0 };
    point(x, b.center().y)
}

/// Each tab's left edge as drawn, in `names`' order.
fn lefts(h: &mut Harness, names: &[&'static str]) -> Vec<Pixels> {
    names.iter().map(|n| bounds(h, n).left()).collect()
}

#[gpui::test]
fn dragging_a_tab_opens_a_slot_where_it_lands_and_the_order_sticks(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["alpha", "beta", "gamma"]);
    h.take_calls();
    let names = ["tab-alpha", "tab-beta", "tab-gamma"];
    let rest = lefts(&mut h, &names);
    let slot = |h: &mut Harness, n: &'static str| bounds(h, n).size.width;
    let gamma_w = slot(&mut h, "tab-gamma");
    // gamma over alpha's left half: the gap before alpha. alpha and beta
    // step right by gamma's slot; gamma's (empty) slot opens where alpha was.
    let to = quarter(&mut h, "tab-alpha", false);
    drag_tab(&mut h, "tab-gamma", to);
    assert!(drawn(&mut h, "tab-drag-ghost"), "a tab-shaped ghost follows the pointer");
    let ghost = bounds(&mut h, "tab-drag-ghost");
    assert_eq!(ghost.size.height, px(48.0), "the tab's slot");
    assert!(ghost.contains(&to), "under the pointer");
    assert!(!drawn(&mut h, "tab-drop-marker"), "no insertion marker: the slot shows it");
    assert_eq!(lefts(&mut h, &names), [rest[0] + gamma_w, rest[1] + gamma_w, rest[0]]);
    let lifted = h.window.read_with(&h.cx, |w, _| w.tab_reorder.project().map(str::to_string));
    assert_eq!(lifted.as_deref(), Some("gamma"));
    assert_eq!(order(&h), ["alpha", "beta", "gamma"], "nothing moves until the drop");

    release(&mut h, to);
    assert_eq!(order(&h), ["gamma", "alpha", "beta"], "the others keep their order");
    assert!(!drawn(&mut h, "tab-drag-ghost") && !drawn(&mut h, "tab-drop-marker"));
    assert_eq!(
        lefts(&mut h, &["tab-gamma", "tab-alpha", "tab-beta"]),
        [rest[0], rest[0] + gamma_w, rest[1] + gamma_w],
        "in the slot, nothing jumps"
    );
    let saved: Vec<String> = h.window.read_with(&h.cx, |w, _| w.window_state.tabs.iter().map(ToString::to_string).collect());
    assert_eq!(saved, order(&h), "saved with the window's state");
    assert!(h.take_calls().is_empty(), "a drag doesn't switch to the tab");
    // ⌘1 to ⌘3 follow the new order.
    h.key(&crate::keys::test_keys::app_spec("cmd-1"));
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("gamma".into())]);
    h.key(&crate::keys::test_keys::app_spec("cmd-3"));
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);

    // gamma over beta's right half: the gap after the last tab.
    let to = quarter(&mut h, "tab-beta", true);
    drag_tab(&mut h, "tab-gamma", to);
    let beta = bounds(&mut h, "tab-beta");
    assert_eq!(bounds(&mut h, "tab-gamma").left(), beta.right(), "the slot after beta");
    release(&mut h, to);
    assert_eq!(order(&h), ["alpha", "beta", "gamma"]);

    // The bar's empty space past the `+` is the end too.
    let plus = bounds(&mut h, "tab-plus");
    let past = point(plus.right() + px(60.0), plus.center().y);
    drag_tab(&mut h, "tab-alpha", past);
    assert_eq!(bounds(&mut h, "tab-beta").left(), rest[0], "beta steps into alpha's place");
    release(&mut h, past);
    assert_eq!(order(&h), ["beta", "gamma", "alpha"]);
}

#[gpui::test]
fn a_drag_that_wouldnt_move_the_tab_leaves_its_slot_in_place_and_changes_nothing(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["alpha", "beta", "gamma"]);
    h.take_calls();
    let names = ["tab-alpha", "tab-beta", "tab-gamma"];
    let rest = lefts(&mut h, &names);
    // Beside itself: its own halves, and its neighbors' near halves.
    for (over, right) in [("tab-beta", false), ("tab-beta", true), ("tab-alpha", true), ("tab-gamma", false)] {
        let to = quarter(&mut h, over, right);
        drag_tab(&mut h, "tab-beta", to);
        assert!(drawn(&mut h, "tab-drag-ghost"));
        assert_eq!(lefts(&mut h, &names), rest, "{over} right={right}: it would stay put");
        release(&mut h, to);
        assert_eq!(order(&h), ["alpha", "beta", "gamma"], "{over} right={right}");
    }
    // Over the `+`: no gap, even after passing over one; the tabs go back.
    let plus = bounds(&mut h, "tab-plus").center();
    let before_alpha = quarter(&mut h, "tab-alpha", false);
    drag_tab(&mut h, "tab-gamma", before_alpha);
    assert_ne!(lefts(&mut h, &names), rest, "a slot opened before alpha");
    h.cx.simulate_mouse_move(plus, Some(MouseButton::Left), Modifiers::none());
    assert_eq!(lefts(&mut h, &names), rest, "none over the +");
    release(&mut h, plus);
    assert_eq!(order(&h), ["alpha", "beta", "gamma"]);
    // Off the bar but within 200pt of it (`tab-tearoff`): still the tab
    // ghost, and the gap follows the pointer there.
    let before_alpha = quarter(&mut h, "tab-alpha", false);
    let under_alpha = before_alpha + point(px(0.0), px(150.0));
    drag_tab(&mut h, "tab-gamma", before_alpha);
    h.cx.simulate_mouse_move(under_alpha, Some(MouseButton::Left), Modifiers::none());
    assert!(drawn(&mut h, "tab-drag-ghost"));
    assert_ne!(lefts(&mut h, &names), rest, "the slot stays open before alpha");
    // Further off, the ghost tears off (its own window draws the card), and
    // the tabs go back.
    let off = point(px(700.0), px(400.0));
    h.cx.simulate_mouse_move(off, Some(MouseButton::Left), Modifiers::none());
    assert!(!drawn(&mut h, "tab-drag-ghost"), "the window's ghost steps aside for the card");
    assert_eq!(lefts(&mut h, &names), rest, "no gap past 200");
    // Esc: the drag ends where it began, and the release lands nowhere.
    h.cx.simulate_mouse_move(under_alpha, Some(MouseButton::Left), Modifiers::none());
    h.draw();
    h.key("escape");
    h.draw();
    assert!(!drawn(&mut h, "tab-drag-ghost"));
    assert_eq!(lefts(&mut h, &names), rest);
    release(&mut h, under_alpha);
    assert_eq!(lefts(&mut h, &names), rest);
    assert_eq!(order(&h), ["alpha", "beta", "gamma"]);
    assert!(h.take_calls().is_empty());

    // A press and release without movement is still a click.
    let beta = bounds(&mut h, "tab-beta").center();
    h.cx.simulate_mouse_down(beta, MouseButton::Left, Modifiers::none());
    release(&mut h, beta);
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);
    assert_eq!(order(&h), ["alpha", "beta", "gamma"]);
}

#[gpui::test]
fn the_tabs_slide_aside_and_back_from_where_they_are(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["alpha", "beta", "gamma"]);
    let now = Rc::new(std::cell::Cell::new(Instant::now()));
    let n = now.clone();
    h.window.update(&mut h.cx, |w, _| {
        w.clock = Rc::new(move || n.get());
        w.reduce_motion = Rc::new(|| false);
    });
    let advance = |h: &mut Harness, ms: u64| {
        now.set(now.get() + std::time::Duration::from_millis(ms));
        h.draw();
    };
    h.draw();
    let alpha = bounds(&mut h, "tab-alpha").left();
    let gamma_w = bounds(&mut h, "tab-gamma").size.width;
    let to = quarter(&mut h, "tab-alpha", false);
    // Where gamma rests (it is drawn elsewhere once its slot moves).
    let home = quarter(&mut h, "tab-gamma", false);
    drag_tab(&mut h, "tab-gamma", to);
    assert_eq!(bounds(&mut h, "tab-alpha").left(), alpha, "starts where it rests");
    advance(&mut h, 50);
    let mid = bounds(&mut h, "tab-alpha").left();
    assert!(mid > alpha && mid < alpha + gamma_w, "on its way: {mid:?}");
    // Back over gamma's own place: alpha turns around from where it is.
    h.cx.simulate_mouse_move(home, Some(MouseButton::Left), Modifiers::none());
    h.draw();
    assert_eq!(bounds(&mut h, "tab-alpha").left(), mid, "no snap");
    advance(&mut h, 50);
    let back = bounds(&mut h, "tab-alpha").left();
    assert!(back < mid && back > alpha, "heading back: {back:?}");
    advance(&mut h, 200);
    assert_eq!(bounds(&mut h, "tab-alpha").left(), alpha, "home");
    release(&mut h, home);
    assert_eq!(order(&h), ["alpha", "beta", "gamma"]);
}

#[gpui::test]
fn the_bars_empty_space_moves_the_window_and_a_tab_never_does(cx: &mut TestAppContext) {
    use crate::elements::window_drag::test_log::{self, Call};
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["alpha", "beta", "gamma"]);
    h.take_calls();
    // The traffic lights' room, up to the first tab, is the bar's own.
    let lead = bounds(&mut h, "tab-bar-drag-lead");
    assert_eq!((lead.left(), lead.right()), (px(0.0), px(tab_bar::LEAD_X)));
    assert_eq!(lead.size.height, px(52.0), "the bar's full height");
    assert_eq!(bounds(&mut h, "tab-alpha").left(), first_x(&h), "the tabs stay put");
    // The traffic lights are native buttons over it; press past them.
    let beside = point(px(sidebar::TRAFFIC_LIGHTS_RIGHT + 4.0), lead.center().y);
    assert_eq!(test_log::drag_from(&mut h.cx, beside), [Call::Move]);
    // Past the `+`, to the window's edge.
    let end = bounds(&mut h, "tab-bar-drag-end");
    assert_eq!(end.left(), bounds(&mut h, "tab-plus").right(), "past the +");
    assert_eq!(test_log::drag_from(&mut h.cx, end.center()), [Call::Move]);
    assert_eq!(test_log::click_at(&mut h.cx, end.center(), 2), [Call::DoubleClick]);
    // The room over a tab, from the lead to the bar's end.
    let top = bounds(&mut h, "tab-bar-drag-top");
    assert_eq!((top.left(), top.top()), (lead.right(), px(0.0)));
    assert_eq!(top.bottom(), bounds(&mut h, "tab-beta").top(), "down to the tabs");
    let above = point(bounds(&mut h, "tab-beta").center().x, top.center().y);
    assert_eq!(test_log::drag_from(&mut h.cx, above), OVER_THE_TABS);
    assert_eq!(order(&h), ["alpha", "beta", "gamma"]);
    assert!(h.take_calls().is_empty(), "nothing switches");

    // A tab dragged (even into the empty space) reorders and never moves
    // the window; nor does a press on the `+`.
    test_log::take();
    let past = point(end.left() + px(60.0), end.center().y);
    drag_tab(&mut h, "tab-alpha", past);
    release(&mut h, past);
    assert_eq!(order(&h), ["beta", "gamma", "alpha"]);
    let plus = bounds(&mut h, "tab-plus").center();
    let mut presses = test_log::take();
    presses.extend(test_log::drag_from(&mut h.cx, plus));
    assert_eq!(presses, [], "no window move from a tab or the +");
    // The tab still clicks; a double click on it isn't the titlebar's.
    let beta = bounds(&mut h, "tab-beta").center();
    assert_eq!(test_log::click_at(&mut h.cx, beta, 2), []);
    assert!(h.take_calls().contains(&HostCall::SwitchProject("beta".into())));
}

#[gpui::test]
fn the_tabs_stay_clear_of_the_windows_own_buttons(cx: &mut TestAppContext) {
    use crate::elements::window_controls::test_log;
    use gpui::WindowControlArea;
    let mut h = open(cx, &PROJECTS, &PROJECTS);
    test_log::assert_clear(&mut h.cx, &["tab-alpha", "tab-beta", "tab-gamma", "tab-delta", "tab-plus"]);
    // Down to a bar far too narrow for its tabs: they are cut off before the
    // buttons, and there is still somewhere to drag the window by.
    for width in [1400.0, 640.0, 360.0] {
        resize(&mut h, px(width));
        test_log::assert_clear(&mut h.cx, &[]);
        let strip = bounds(&mut h, "tab-bar-strip");
        let areas = test_log::areas(&mut h.cx);
        if !cfg!(windows) {
            assert_eq!(areas, []);
            assert_eq!(strip.right(), px(width), "the tabs have the whole bar");
            assert!(!drawn(&mut h, "tab-bar-drag-room"));
            continue;
        }
        let room = bounds(&mut h, "tab-bar-drag-room");
        assert_eq!(strip.right(), room.left(), "{width}");
        assert_eq!(room.right(), px(width - sidebar::WINDOW_CONTROLS_W), "{width}");
        assert!(areas.contains(&(WindowControlArea::Drag, room)), "{width}: {areas:?}");
        let min = areas.iter().find(|(a, _)| *a == WindowControlArea::Min).unwrap().1;
        assert_eq!(min.left(), room.right(), "{width}: the buttons start where the bar ends");
        assert_eq!(min.bottom(), px(tab_bar::TAB_BAR_H), "the bar's height");
    }
}

/// On Windows the press that resizes the window from its top edge reaches the
/// app without its release: it must not pick up the tab under it.
#[cfg(windows)]
#[gpui::test]
fn a_press_on_the_windows_top_edge_never_drags_the_tab_under_it(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &["alpha", "beta"]);
    h.take_calls();
    let tab = bounds(&mut h, "tab-beta");
    for (y, drags) in [(3.0, false), (26.0, true)] {
        let at = point(tab.center().x, px(y));
        h.cx.simulate_mouse_move(at, None, Modifiers::none());
        h.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        h.cx.simulate_mouse_move(at + point(px(30.0), px(0.0)), Some(MouseButton::Left), Modifiers::none());
        assert_eq!(h.cx.update(|_, cx| cx.has_active_drag()), drags, "pressed {y} down");
    }
}

/// The quits a confirmed close sends, held until a test answers each one
/// ([`answer_quit`]), by project name.
type HeldQuits = Rc<std::cell::RefCell<HashMap<String, futures::channel::oneshot::Sender<Result<(), String>>>>>;

/// Hold `h`'s quits in flight (the orchestrator's handoff and shutdown
/// still running) in place of asking the daemon.
fn hold_quits(h: &mut Harness) -> HeldQuits {
    let held = HeldQuits::default();
    let stub = held.clone();
    h.window.update(&mut h.cx, |w, _| {
        w.quit_stub = Some(Rc::new(move |name: &str| {
            let (tx, rx) = futures::channel::oneshot::channel();
            stub.borrow_mut().insert(name.to_string(), tx);
            Box::pin(async move { rx.await.unwrap_or_else(|_| Err("dropped".into())) })
        }));
    });
    held
}

/// `name`'s quit comes back with `result`.
fn answer_quit(h: &mut Harness, held: &HeldQuits, name: &str, result: Result<(), String>) {
    let tx = held.borrow_mut().remove(name).unwrap_or_else(|| panic!("{name}'s quit is in flight"));
    tx.send(result).expect("the close waits on it");
    h.cx.run_until_parked();
    h.draw();
}

fn in_flight(held: &HeldQuits) -> Vec<String> {
    let mut names: Vec<String> = held.borrow().keys().cloned().collect();
    names.sort();
    names
}

fn closing(h: &Harness) -> Vec<String> {
    let mut ids: Vec<String> = h.window.read_with(&h.cx, |w, _| w.closing_tabs.iter().cloned().collect());
    ids.sort();
    ids
}

/// Hover `tab`, click its `×` and confirm.
fn close_tab(h: &mut Harness, tab: &'static str, close: &'static str) {
    let at = bounds(h, tab).center();
    h.cx.simulate_mouse_move(at, None, Modifiers::none());
    h.click_selector(close);
    h.cx.simulate_prompt_answer("Close Project");
    h.cx.run_until_parked();
    h.draw();
}

#[gpui::test]
fn a_closing_tab_shows_a_spinner_and_closing_until_its_project_has_quit(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let held = hold_quits(&mut h);
    let width = bounds(&mut h, "tab-beta").size.width;
    assert!(!drawn(&mut h, "tab-closing-beta"), "no spinner at rest");

    close_tab(&mut h, "tab-beta", "tab-close-beta");
    assert_eq!(in_flight(&held), ["beta"], "its quit is on its way");
    assert_eq!(closing(&h), ["beta"]);
    // Still hovered, the spinner holds the ×'s 16pt slot, and the name
    // reads Closing… at the width the name gave the tab.
    assert!(drawn(&mut h, "tab-closing-beta") && !drawn(&mut h, "tab-close-beta"));
    let spinner = bounds(&mut h, "tab-closing-beta");
    assert_eq!(spinner.size.width, px(16.0), "in the ×'s slot");
    assert!(drawn(&mut h, "tab-closing-label-beta"));
    assert_eq!(bounds(&mut h, "tab-beta").size.width, width, "the tab keeps its width");
    let tabs = h.window.read_with(&h.cx, |w, cx| w.tab_props(cx));
    assert!(tabs.iter().any(|t| t.name == "beta" && t.closing));
    assert!(tabs.iter().any(|t| t.name == "alpha" && !t.closing));

    // The spinner isn't a button, and nothing else closes it again.
    h.take_calls();
    h.click_selector("tab-closing-beta");
    assert!(!h.cx.has_pending_prompt(), "no second close");
    assert!(h.take_calls().is_empty(), "nor does it select the tab");
    right_click(&mut h, "tab-beta");
    h.click_selector("tab-context-close");
    assert!(!h.cx.has_pending_prompt(), "the menu's Close Project waits on the quit too");
    assert_eq!(in_flight(&held), ["beta"], "one quit, not two");

    // Its body still selects it.
    h.click_selector("tab-beta");
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);

    answer_quit(&mut h, &held, "beta", Ok(()));
    assert_eq!(order(&h), ["alpha"], "quit: the tab goes");
    assert!(closing(&h).is_empty());
    assert!(!drawn(&mut h, "tab-closing-beta"));
}

#[gpui::test]
fn a_refused_quit_puts_the_tab_back_as_it_was_and_says_so(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let held = hold_quits(&mut h);
    let width = bounds(&mut h, "tab-beta").size.width;
    close_tab(&mut h, "tab-beta", "tab-close-beta");
    assert!(drawn(&mut h, "tab-closing-beta"));

    answer_quit(&mut h, &held, "beta", Err("the daemon said no".into()));
    assert_eq!(order(&h), ["alpha", "beta"], "refused: the tab stays");
    assert!(closing(&h).is_empty());
    assert!(!drawn(&mut h, "tab-closing-beta") && !drawn(&mut h, "tab-closing-label-beta"));
    assert!(drawn(&mut h, "tab-close-beta"), "hovered, its × is back");
    assert_eq!(bounds(&mut h, "tab-beta").size.width, width);
    let banner = h.window.read_with(&h.cx, |w, _| w.banner.clone().map(|b| b.to_string()));
    assert_eq!(banner.as_deref(), Some("Couldn't close beta app: the daemon said no"));

    // And it can be closed again.
    close_tab(&mut h, "tab-beta", "tab-close-beta");
    assert_eq!(in_flight(&held), ["beta"]);
}

#[gpui::test]
fn close_all_other_projects_shows_each_tab_closing_until_its_own_quit_lands(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &[]);
    let held = hold_quits(&mut h);
    h.perform(vec![HostCall::CloseOtherProjects]);
    h.cx.simulate_prompt_answer("Close Projects");
    h.cx.run_until_parked();
    h.draw();
    // Both show it at once, though they quit one after the other.
    assert_eq!(closing(&h), ["beta", "gamma"]);
    assert!(drawn(&mut h, "tab-closing-beta") && drawn(&mut h, "tab-closing-gamma"));
    assert!(!drawn(&mut h, "tab-closing-alpha"), "the kept tab isn't closing");
    assert_eq!(in_flight(&held), ["beta"], "one at a time");

    answer_quit(&mut h, &held, "beta", Ok(()));
    assert_eq!(order(&h), ["alpha", "gamma"]);
    assert_eq!(closing(&h), ["gamma"], "gamma still waits on its own quit");
    assert!(drawn(&mut h, "tab-closing-gamma"));
    assert_eq!(in_flight(&held), ["gamma"]);

    answer_quit(&mut h, &held, "gamma", Err("busy".into()));
    assert_eq!(order(&h), ["alpha", "gamma"], "refused: gamma stays");
    assert!(closing(&h).is_empty());
    assert!(!drawn(&mut h, "tab-closing-gamma"));
}

/// The tab steps' keys on this platform, as gpui reports them: ⇧⌘] and ⇧⌘[
/// on macOS, Ctrl+PageDown and Ctrl+PageUp elsewhere.
fn step_keys() -> (&'static str, &'static str) {
    if crate::keys::MAC {
        ("cmd-shift-]", "cmd-shift-[")
    } else {
        ("ctrl-pagedown", "ctrl-pageup")
    }
}

#[gpui::test]
fn the_tab_steps_pick_the_next_and_previous_tab(cx: &mut TestAppContext) {
    let (next, previous) = step_keys();
    // On alpha, in the middle.
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["beta", "alpha", "gamma"]);
    h.take_calls();
    h.key(next);
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("gamma".into())]);
    h.key(previous);
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);
    // The other spellings of the same keys.
    let (next_too, previous_too) = if crate::keys::MAC {
        ("cmd-}", "cmd-{")
    } else {
        ("ctrl-tab", "ctrl-shift-tab")
    };
    h.key(next_too);
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("gamma".into())]);
    h.key(previous_too);
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);
}

#[gpui::test]
fn the_tab_steps_wrap_at_the_ends(cx: &mut TestAppContext) {
    let (next, previous) = step_keys();
    // On alpha, the first tab: Previous wraps to the last.
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["alpha", "beta", "gamma"]);
    h.take_calls();
    h.key(previous);
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("gamma".into())]);
    // On alpha, the last tab: Next wraps to the first.
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["beta", "gamma", "alpha"]);
    h.take_calls();
    h.key(next);
    assert_eq!(h.take_calls(), [HostCall::SwitchProject("beta".into())]);
}

#[gpui::test]
fn with_one_tab_the_tab_steps_do_nothing(cx: &mut TestAppContext) {
    let (next, previous) = step_keys();
    let mut h = open(cx, &["alpha"], &[]);
    assert_eq!(order(&h), ["alpha"]);
    h.take_calls();
    h.key(next);
    h.key(previous);
    assert!(h.take_calls().is_empty());
    assert_eq!(shown(&h), "alpha");
}

#[gpui::test]
fn the_window_menu_steps_the_tabs_with_the_keys_on_its_items(cx: &mut TestAppContext) {
    use crate::menus::tree::{AppCommand, MenuAction};
    use crate::menus::MenuInvoke;
    let mut h = open(cx, &["alpha", "beta", "gamma"], &["beta", "alpha", "gamma"]);
    let tree = h.window.read_with(&h.cx, |w, _| crate::menus::tree::build(&w.command_model(), &w.keymaps, w.window_facts()));
    let window_menu = tree.menu("Window").expect("a Window menu");
    let item = |title: &str| {
        window_menu
            .items
            .iter()
            .find_map(|e| match e {
                crate::menus::tree::MenuEntry::Item(i) if i.title == title => Some(i.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{title} is in the Window menu"))
    };
    let (next, previous) = (item("Show Next Tab"), item("Show Previous Tab"));
    assert_eq!(next.action, MenuAction::App(AppCommand::NextTab));
    let display = |i: &crate::menus::tree::MenuItemSpec| i.shortcut.as_ref().map(|s| s.display.clone());
    if crate::keys::MAC {
        assert_eq!(display(&next).as_deref(), Some("⇧⌘]"));
        assert_eq!(display(&previous).as_deref(), Some("⇧⌘["));
    } else {
        assert_eq!(display(&next).as_deref(), Some("Ctrl+PageDown"));
        assert_eq!(display(&previous).as_deref(), Some("Ctrl+PageUp"));
    }
    h.take_calls();
    for (target, project) in [(next.action, "gamma"), (previous.action, "beta")] {
        let entity = h.window.clone();
        h.cx.update(|window, cx| {
            entity.update(cx, |w, cx| w.menu_invoke(&MenuInvoke { target, generation: 0 }, window, cx))
        });
        assert_eq!(h.take_calls(), [HostCall::SwitchProject(project.into())]);
    }
}
