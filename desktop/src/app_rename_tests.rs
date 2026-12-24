//! Renaming a project in place (`rename-shell-tabs`): a double click on its
//! tab or on its name in the sidebar's header, or Rename Project in the menu
//! a right-click on either opens. Return and clicking away save, Esc and an
//! empty name don't, and only the display name in the project's config
//! changes. (A shell tab's rename is `app_shell_tab_tests`'s.)
//!
//! Saves are real: they write the config of a project in a home of the
//! test's own, or a far one over the host fixture's link.

use gpui::{point, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext};

use super::machine_tests::{far_key, open_far_in, FAR};
use super::remote_tests::reach;
use super::window_tests::{
    bounds_in, click_in, draw, frame, open_at, read, right_click_in, tabs_of, taken, tearoff_fixture, update, vcx,
};
use super::*;
use crate::remote_fixture::{FarHost, PROJECT};
use crate::views::workflows_state::tests::Home;

type Win = WindowHandle<ShelbiWindow>;

/// Both clicks of a double click on `selector`, as AppKit counts them.
pub(super) fn double_click(cx: &mut TestAppContext, h: Win, selector: &'static str) {
    for click_count in [1, 2] {
        let position = bounds_in(cx, h, selector).unwrap_or_else(|| panic!("{selector} is drawn")).center();
        let mut v = vcx(cx, h);
        let (button, modifiers) = (MouseButton::Left, Modifiers::none());
        v.simulate_event(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false });
        v.simulate_event(MouseUpEvent { button, position, modifiers, click_count });
        cx.run_until_parked();
        draw(cx, h);
    }
}

/// Type `keys` in the window, then draw.
pub(super) fn keys(cx: &mut TestAppContext, h: Win, keys: &str) {
    vcx(cx, h).simulate_keystrokes(keys);
    cx.run_until_parked();
    draw(cx, h);
}

/// The name being edited, as its field has it. (That all of it starts out
/// selected shows in what typing does: it replaces the name.)
pub(super) fn editing(cx: &mut TestAppContext, h: Win) -> Option<String> {
    read(cx, h, |w, cx| {
        let (_, input) = w.rename_at(NamePlace::Tab).or_else(|| w.rename_at(NamePlace::Header))?;
        Some(input.read(cx).value().to_string())
    })
}

pub(super) fn label(cx: &mut TestAppContext, h: Win, id: &str) -> String {
    read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).expect("its tab").label.to_string())
}

/// alpha (shown) and beta in a window, over a home with `project` in it.
fn setup(cx: &mut TestAppContext, tag: &str, project: &str) -> (Home, super::window_tests::Fixture, Win) {
    let home = Home::with_project(tag, project);
    let f = tearoff_fixture(cx, &["alpha", "beta"]);
    let h = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha", "beta"]);
    // As the user has it: only an active window tells its field that the
    // keyboard left.
    update(cx, h, |_, window, _| window.activate_window());
    draw(cx, h);
    (home, f, h)
}

fn on_disk(project: &str) -> shelbi_core::Project {
    shelbi_state::load_project(project).unwrap()
}

#[gpui::test]
fn double_clicking_a_projects_tab_renames_it_in_place(cx: &mut TestAppContext) {
    let (_home, f, h) = setup(cx, "rn-tab", "alpha");
    let before = on_disk("alpha");
    let other = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    double_click(cx, h, "tab-alpha");
    assert!(bounds_in(cx, h, "tab-rename").is_some(), "its name is a field");
    // With ⌘ held, no shortcut goes over the name being typed.
    update(cx, h, |w, _, cx| {
        w.command_held = true;
        cx.notify();
    });
    draw(cx, h);
    assert!(bounds_in(cx, h, "tab-rename").is_some());
    assert!(bounds_in(cx, h, "tab-hotkey-alpha").is_none(), "none over the field");
    update(cx, h, |w, _, cx| {
        w.command_held = false;
        cx.notify();
    });
    draw(cx, h);
    assert_eq!(editing(cx, h), Some("Alpha".into()));

    // Typing replaces it, `j` and `,` included (the sidebar's keys), and
    // Return saves.
    keys(cx, h, "j , x enter");
    assert_eq!(editing(cx, h), None);
    assert_eq!(label(cx, h, "alpha"), "j,x");
    assert_eq!(read(cx, h, |w, _| sidebar::header_title(&w.model).to_string()), "j,x", "the sidebar's header too");
    assert_eq!(label(cx, other, "alpha"), "j,x", "and the other window's tab");

    // Its display name alone changed.
    let after = on_disk("alpha");
    assert_eq!(after.display_label(), "j,x");
    let unnamed = |p: &shelbi_core::Project| {
        let mut p = p.clone();
        (p.label, p.display_name) = (None, None);
        format!("{p:?}")
    };
    assert_eq!(unnamed(&after), unnamed(&before), "not its ID, folder or branches");
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"], "the tab is still the project's");
}

#[gpui::test]
fn rename_project_in_a_tabs_menu_edits_it_without_switching(cx: &mut TestAppContext) {
    let (_home, _f, h) = setup(cx, "rn-menu", "beta");
    taken(cx, h);
    right_click_in(cx, h, "tab-beta");
    click_in(cx, h, "tab-context-rename");
    assert!(read(cx, h, |w, _| !w.tab_menu.is_open()), "picking it closes the menu");
    assert_eq!(editing(cx, h), Some("Beta".into()));
    keys(cx, h, "b 2 enter");
    assert_eq!(label(cx, h, "beta"), "b2");
    assert_eq!(on_disk("beta").display_label(), "b2");
    assert!(taken(cx, h).is_empty(), "alpha still shows");

    // The keyboard reaches the row: ↓ past the Close rows.
    right_click_in(cx, h, "tab-beta");
    keys(cx, h, "down down down enter");
    assert_eq!(editing(cx, h), Some("b2".into()));
}

#[gpui::test]
fn the_sidebars_project_name_renames_where_it_stands(cx: &mut TestAppContext) {
    let (_home, _f, h) = setup(cx, "rn-header", "alpha");
    let title = bounds_in(cx, h, "sidebar-header-title").unwrap();
    let name = bounds_in(cx, h, "sidebar-header-name").unwrap();
    double_click(cx, h, "sidebar-header-name");
    // The field's box is the label's, its text where the name's was.
    let field = bounds_in(cx, h, "sidebar-header-rename").unwrap();
    assert_eq!((field.left(), field.top(), field.size.height), (title.left(), title.top(), title.size.height));
    assert_eq!(bounds_in(cx, h, "name-field-text").unwrap().left(), name.left());
    assert!(bounds_in(cx, h, "tab-rename").is_none(), "there, not on the tab");
    keys(cx, h, "a 1 enter");
    assert_eq!((label(cx, h, "alpha"), on_disk("alpha").display_label().to_string()), ("a1".into(), "a1".into()));

    right_click_in(cx, h, "sidebar-header-name");
    click_in(cx, h, "tab-context-rename");
    assert!(bounds_in(cx, h, "sidebar-header-rename").is_some(), "its menu's Rename Project does the same");
}

#[gpui::test]
fn escape_and_an_empty_name_keep_the_old_one_and_clicking_away_saves(cx: &mut TestAppContext) {
    let (_home, _f, h) = setup(cx, "rn-keep", "alpha");
    let before = on_disk("alpha").display_label().to_string();
    double_click(cx, h, "tab-alpha");
    keys(cx, h, "x escape");
    assert_eq!((editing(cx, h), label(cx, h, "alpha")), (None, "Alpha".into()));
    for empty in ["backspace enter", "space space enter"] {
        double_click(cx, h, "tab-alpha");
        keys(cx, h, empty);
        assert_eq!((editing(cx, h), label(cx, h, "alpha")), (None, "Alpha".into()), "{empty}");
    }
    assert_eq!(on_disk("alpha").display_label(), before, "nothing was written");

    double_click(cx, h, "tab-alpha");
    keys(cx, h, "n e w");
    vcx(cx, h).simulate_click(point(px(700.0), px(400.0)), Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(editing(cx, h), None);
    assert_eq!((label(cx, h, "alpha"), on_disk("alpha").display_label().to_string()), ("new".into(), "new".into()));
}

#[gpui::test]
fn a_drag_in_the_field_selects_text_instead_of_moving_the_tab(cx: &mut TestAppContext) {
    let (_home, _f, h) = setup(cx, "rn-drag", "alpha");
    double_click(cx, h, "tab-alpha");
    let field = bounds_in(cx, h, "tab-rename").unwrap();
    let mut v = vcx(cx, h);
    v.simulate_mouse_down(field.center(), MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(field.center() + point(px(60.0), px(0.0)), Some(MouseButton::Left), Modifiers::none());
    assert!(v.update(|_, cx| !cx.has_active_drag()));
    v.simulate_mouse_up(field.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
    assert!(editing(cx, h).is_some(), "a click in the field leaves it open");
}

#[gpui::test]
fn a_rename_that_cant_be_saved_puts_the_old_name_back(cx: &mut TestAppContext) {
    // The home has beta alone: alpha's config doesn't read.
    let (_home, _f, h) = setup(cx, "rn-fail", "beta");
    double_click(cx, h, "tab-alpha");
    keys(cx, h, "x enter");
    assert_eq!(label(cx, h, "alpha"), "Alpha");
    assert!(read(cx, h, |w, cx| w.toast_showing(cx).is_some_and(|t| t.text.starts_with("Couldn't rename Alpha: "))));
}

#[gpui::test]
fn a_project_on_another_machine_is_renamed_there(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("rn-far");
    reach(cx, &far);
    let h = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, h);
    assert!(read(cx, h, |w, _| w.shows_key(&far_key())));
    update(cx, h, |w, window, cx| w.begin_rename(FAR, NamePlace::Tab, window, cx));
    draw(cx, h);
    keys(cx, h, "z e d enter");
    assert_eq!(label(cx, h, FAR), "zed");
    assert_eq!(on_disk(PROJECT).display_label(), "zed", "written on its machine");
}

#[gpui::test]
fn a_name_being_typed_keeps_the_tab_steps(cx: &mut TestAppContext) {
    let (_home, _f, h) = setup(cx, "rn-steps", "alpha");
    double_click(cx, h, "tab-alpha");
    assert_eq!(editing(cx, h), Some("Alpha".into()));
    taken(cx, h);
    let (next, previous) = if crate::keys::MAC {
        ("cmd-shift-]", "cmd-shift-[")
    } else {
        ("ctrl-pagedown", "ctrl-pageup")
    };
    keys(cx, h, next);
    keys(cx, h, previous);
    let calls = taken(cx, h);
    assert!(calls.is_empty(), "the tab stays: {calls:?}");
    assert_eq!(editing(cx, h), Some("Alpha".into()), "and its name is still being typed");
}
