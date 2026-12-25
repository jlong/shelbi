//! What a tab shows sits [`card::EDGE`] in from the window's left, right and
//! bottom edges, whichever screen it is and whether the project's sidebar was
//! open or hidden (`shell-tab-left-gap`): a tab that draws no sidebar must
//! not count on the sidebar for its left gap.

use gpui::{size, Bounds, Pixels, TestAppContext};
use shelbi_app::launch::machines::RECONNECT_GRACE;
use shelbi_app::settings::workspaces::Intent;

use super::machine_tests::{far_key, open_far_in, restored_on, tick, watch_with_clock};
use super::new_tab_tests::with_new_tab;
use super::remote_tests::reach;
use super::shell_tab_tests::{setup as shell_setup, split_shell, with_shell};
use super::window_tests::{bounds_in, draw, draw_only, frame, open_at, read, tearoff_fixture, update, vcx};
use super::*;
use crate::machine_registry::REMOTE_WATCH;
use crate::remote_fixture::{FarHost, HOST};
use boot_view::MachineScreenKind;

/// Hide or show the sidebar at once, without letting any other work run.
fn sidebar(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, open: bool) {
    cx.update(|cx| {
        h.update(cx, |w, _, cx| {
            w.reduce_motion = Rc::new(|| true);
            if w.collapsed == open {
                w.toggle_sidebar(cx);
            }
        })
        .unwrap()
    });
}

/// `region`, in the frame last drawn, is the same distance from the window's
/// left, right and bottom edges.
fn assert_at_the_edges(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, region: Bounds<Pixels>, what: &str) {
    let window = cx.update(|cx| h.update(cx, |_, window, _| window.viewport_size()).unwrap());
    let gaps = (region.left(), window.width - region.right(), window.height - region.bottom());
    assert_eq!(gaps, (px(card::EDGE), px(card::EDGE), px(card::EDGE)), "{what}: left, right, bottom");
}

fn assert_shown_at_the_edges(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str, open: bool) {
    let region = vcx(cx, h).debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"));
    assert_at_the_edges(cx, h, region, &format!("{selector}, sidebar open: {open}"));
    assert!(vcx(cx, h).debug_bounds("leading-room").is_none(), "{selector} has no sidebar");
}

#[gpui::test]
fn a_shell_tab_keeps_the_gap_with_one_pane_and_split(cx: &mut TestAppContext) {
    let (f, shells) = shell_setup(cx);
    let (h, id) = with_shell(cx, &f);
    let first = shells.last_pane();
    let mut second = None;
    for split in [false, true] {
        if split {
            second = Some(split_shell(cx, h));
        }
        for open in [true, false] {
            // As the user leaves it on the project's tab before this one.
            update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
            sidebar(cx, h, open);
            draw(cx, h);
            assert_eq!(bounds_in(cx, h, "leading-room").is_some(), open);
            update(cx, h, |w, window, cx| w.switch_to(&id, window, cx));
            draw(cx, h);
            assert_shown_at_the_edges(cx, h, "shell-tab", open);
            // The panes themselves, from the first's left to the last's right.
            if let Some(second) = &second {
                let mut pane = |id: &shelbi_app::panes::PaneId| {
                    bounds_in(cx, h, Box::leak(format!("pane-{id}").into_boxed_str())).expect("the pane is drawn")
                };
                let both = pane(&first).union(&pane(second));
                assert_at_the_edges(cx, h, both, "both panes");
            }
        }
    }
}

#[gpui::test]
fn the_new_tab_and_the_chooser_keep_the_gap(cx: &mut TestAppContext) {
    let (f, _) = shell_setup(cx);
    let h = with_new_tab(cx, &f);
    for open in [true, false] {
        update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
        sidebar(cx, h, open);
        draw(cx, h);
        update(cx, h, |w, window, cx| w.switch_to(NEW_TAB, window, cx));
        draw(cx, h);
        assert_shown_at_the_edges(cx, h, "new-tab", open);
    }
    // Its last tab closed: the chooser.
    update(cx, h, |w, window, cx| {
        w.tabs = ProjectTabs::new([]);
        w.tabs_changed(cx);
        w.close_window(window, cx);
    });
    for open in [true, false] {
        sidebar(cx, h, open);
        draw(cx, h);
        assert_shown_at_the_edges(cx, h, "chooser", open);
    }
}

#[gpui::test]
fn a_remotes_connecting_and_error_screens_keep_the_gap(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("wg-connect");
    reach(cx, &far);
    far.remote.fail_host(
        HOST,
        RemoteError::Unreachable {
            host: HOST.into(),
            reason: "ssh: Could not resolve hostname devbox".into(),
        },
    );
    let h = restored_on(cx, &f, &far_key(), 0);
    let kind = |cx: &mut TestAppContext| read(cx, h, |w, cx| w.machine_screen(cx)).expect("the machine screen").kind;
    // Nothing else runs meanwhile, so the connect stays in the air.
    for open in [true, false] {
        sidebar(cx, h, open);
        draw_only(cx, h);
        assert_eq!(kind(cx), MachineScreenKind::Connecting);
        assert_shown_at_the_edges(cx, h, "remote-tab", open);
    }
    cx.run_until_parked();
    for open in [true, false] {
        sidebar(cx, h, open);
        draw(cx, h);
        assert_eq!(kind(cx), MachineScreenKind::Unreachable);
        assert_shown_at_the_edges(cx, h, "remote-tab", open);
    }
}

/// The machine goes away under a project's tab with a dialog open: its screen
/// takes the sidebar's place too, and the dialog centers over what shows.
#[gpui::test]
fn a_dialog_centers_over_the_machine_screen_that_replaces_the_sidebar(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("wg-dialog");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let h = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, h);
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    sidebar(cx, h, true);
    update(cx, h, |w, window, cx| w.open_settings(Some(SettingsPage::Workspaces), window, cx));
    update(cx, h, |w, window, cx| {
        let Route::Settings(view) = &w.route else { panic!("Settings is open") };
        view.clone().update(cx, |v, cx| v.open_pool_form(&Intent::AddMachine, window, cx));
    });
    draw(cx, h);
    // Over the page, beside the sidebar.
    let main = bounds_in(cx, h, "main-area").expect("the project's main area");
    let dialog = bounds_in(cx, h, "machine-form").expect("the dialog");
    let off = |dialog: Bounds<Pixels>, over: Bounds<Pixels>| (dialog.center().x - over.center().x).as_f32().abs();
    assert!(off(dialog, main) <= card::EDGE, "{dialog:?} over {main:?}");
    assert!(main.left() > px(card::EDGE * 2.0));

    far.drop_link();
    tick(cx, &clock, (RECONNECT_GRACE.as_secs() / REMOTE_WATCH.as_secs()) as usize + 2);
    draw(cx, h);
    assert_shown_at_the_edges(cx, h, "remote-tab", true);
    let screen = bounds_in(cx, h, "remote-tab").unwrap();
    let dialog = bounds_in(cx, h, "machine-form").expect("the dialog is still open");
    assert!(off(dialog, screen) <= card::EDGE, "{dialog:?} over {screen:?}");
}
