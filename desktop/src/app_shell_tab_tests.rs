//! A shell tab (`desktop-open-shell`): the New tab's Open Shell turns the tab
//! into a login shell, its tab marked with the terminal icon where a
//! project's has its dot. Its session stays attached while another tab
//! shows, its exit closes the tab, and so does ⌘W or its `×` (ending the
//! session). Its context menu is Rename Tab alone, and it never drags.
//!
//! The palette's Open shell commands (`desktop-palette-open-shell`) open one
//! in a new tab after the others: in the home folder, the project's root,
//! or the selected workspace's worktree, listed only where that folder is
//! on this machine.
//!
//! Since `sp-desktop-restore` a shell tab is a tab of panes: its exit rules
//! are a pane's (a clean exit after the quick-exit window closes it), ⌘W
//! closes its focused pane (the tab with its last), and it comes back after
//! ⌘Q, saved with the window.
//!
//! Windows are the window tests' inert ones; the shell's panes are the pane
//! fakes ([`super::pane_tests::FakePanes`]) and where it opens a fake config
//! ([`TestShellPlaces`]), so nothing spawns a process or reaches the Shelbi
//! home.

use std::sync::Mutex;

use gpui::{Modifiers, TestAppContext};
use shelbi_app::panes::{PaneCommand, PaneId};

use super::new_tab_tests::{click, launch_deps, with_new_tab};
use super::rename_tests::{double_click, editing, keys, label};
use super::window_tests::{
    bounds_in, click_in, draw, fixture, open, read, right_click_in, shown, tabs_of, update, vcx, windows, Fixture,
};
use super::*;
use crate::panes::PaneHome;
use super::pane_tests::{painted_in, pane_has_keys, FakePanes, State as PaneState};
use crate::panes::store::Found;
use shelbi_app::panes::LaunchKind;
use crate::panes::TestPanes;
use crate::project_tabs::is_shell_tab;
use crate::views::session_view::SessionPhase;
use crate::views::shell_tab::TestShellPlaces;
use shelbi_app::command::CommandRegistry;
use shelbi_app::launch::shell::{ShellPlace, ShellSpec};

/// The shells' panes: the pane fakes ([`super::pane_tests::FakePanes`]).
pub(super) struct FakeShells {
    pub(super) panes: Arc<PaneState>,
    /// Each place looked up, with the project it was looked up in.
    places: Mutex<Vec<(Option<String>, ShellPlace)>>,
}

impl FakeShells {
    fn lock_places(&self) -> std::sync::MutexGuard<'_, Vec<(Option<String>, ShellPlace)>> {
        self.places.lock().unwrap()
    }

    /// The folder the last shell opened started in.
    fn last_dir(&self) -> std::path::PathBuf {
        self.panes.linked().last().map(|(_, launch)| launch.dir.clone()).expect("a shell opened")
    }

    /// The last pane linked.
    pub(super) fn last_pane(&self) -> PaneId {
        self.panes.linked().last().map(|(id, _)| id.clone()).expect("a shell opened")
    }

    /// Every connect any shell's pane made.
    fn connects(&self) -> usize {
        let ids: std::collections::HashSet<PaneId> = self.panes.linked().into_iter().map(|(id, _)| id).collect();
        ids.iter().map(|id| self.panes.connects(id)).sum()
    }

    fn ended(&self) -> usize {
        self.panes.ended().len()
    }

    /// The last shell exits (`exit` typed in it).
    fn exit(&self) {
        self.panes.exit(&self.last_pane(), Some(0), None);
    }
}

pub(super) fn setup(cx: &mut TestAppContext) -> (Fixture, Arc<FakeShells>) {
    let f = fixture(cx);
    launch_deps(cx);
    let panes = Arc::new(PaneState::default());
    let shells = Arc::new(FakeShells {
        panes: panes.clone(),
        places: Mutex::new(Vec::new()),
    });
    let places = shells.clone();
    cx.update(|cx| {
        // The project's checkout is /repo/<project>; a workspace named
        // `far` is on another machine.
        cx.set_global(TestShellPlaces(Arc::new(move |project, place| {
            places.lock_places().push((project.map(str::to_string), place.clone()));
            let login = ShellSpec::from_env(Some("/bin/zsh".into()), Some("/Users/me".into()));
            let root = format!("/repo/{}", project.ok_or("no project")?);
            match place {
                ShellPlace::Home => Ok(login),
                ShellPlace::Project => Ok(login.in_dir(root.into(), "Alpha")),
                ShellPlace::Workspace(ws) if ws == "far" => Err("far's worktree is on devbox".into()),
                ShellPlace::Workspace(ws) => Ok(login.in_dir(format!("{root}/.shelbi/wt/{ws}").into(), ws.clone())),
            }
        })));
        cx.set_global(TestPanes(Arc::new(FakePanes(panes))));
    });
    (f, shells)
}

/// Let shell tab `id`'s programs have run past the quick-exit window (a
/// clean exit then closes the pane, not a card).
fn age(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) {
    update(cx, h, |w, _, cx| {
        for s in w.panes.get_mut(&PaneHome::shell(id)).unwrap().sessions.values_mut() {
            s.started = cx.background_executor().now() - std::time::Duration::from_secs(10);
        }
    });
}

/// alpha, beta, then a shell opened from the New tab after them.
pub(super) fn with_shell(cx: &mut TestAppContext, f: &Fixture) -> (WindowHandle<ShelbiWindow>, String) {
    let h = with_new_tab(cx, f);
    click(cx, h, "launch-open-shell");
    let id = tabs_of(cx, h).into_iter().find(|t| is_shell_tab(t)).expect("a shell's tab");
    (h, id)
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn drawn(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: String) -> bool {
    bounds_in(cx, h, leak(selector)).is_some()
}

/// Shell tab `id`'s (first) pane's session phase.
fn phase(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) -> SessionPhase {
    read(cx, h, |w, cx| w.panes[&PaneHome::shell(id)].sessions.values().next().expect("a pane").view.read(cx).phase())
}

#[gpui::test]
fn open_shell_turns_the_new_tab_into_a_shell(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()], "in the New tab's place");
    assert_eq!(shells.last_dir(), ShellSpec::login().cwd, "the login shell, in $HOME");
    assert!(shells.lock_places().is_empty(), "no project read for it");
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id) && !w.on_new_tab()));
    assert_eq!(phase(cx, h, &id), SessionPhase::Live, "its terminal is attached");
    assert_eq!(shells.connects(), 1);
    assert!(bounds_in(cx, h, "shell-tab").is_some(), "the terminal fills the window");
    assert!(bounds_in(cx, h, "tab-plus").is_some(), "and a fresh `+` is back");

    // Its tab: the shell's name, the terminal mark in a dot's place.
    let tab = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap());
    assert_eq!((tab.label.as_ref(), tab.shell, tab.selected, tab.working), ("zsh", true, true, false));
    assert!(drawn(cx, h, format!("tab-shell-{id}")));
    assert!(!drawn(cx, h, format!("tab-dot-{id}")));
    // The project tabs are as they were.
    assert!(drawn(cx, h, "tab-dot-alpha".into()) && drawn(cx, h, "tab-dot-beta".into()));
    assert!(!drawn(cx, h, "tab-shell-alpha".into()));
    assert!(read(cx, h, |w, cx| w.tab_props(cx).iter().filter(|t| t.shell).count() == 1));

    // Not a project tab of the window's: saved as a shell tab, at its place.
    let saved = read(cx, h, |w, _| w.window_state.tabs.clone());
    assert_eq!(saved, [ProjectKey::local("alpha"), ProjectKey::local("beta")]);
    let shells_saved = read(cx, h, |w, _| w.window_state.shell_tabs.clone());
    assert_eq!(shells_saved.len(), 1);
    assert_eq!((shells_saved[0].index, shells_saved[0].label.as_str()), (2, "zsh"));
}

#[gpui::test]
fn the_shell_keeps_running_while_another_tab_shows(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    draw(cx, h);
    assert_eq!(shown(cx, h), "alpha");
    assert!(read(cx, h, |w, _| !w.on_shell_tab() && !w.shows(&id)));
    assert!(bounds_in(cx, h, "shell-tab").is_none());
    assert_eq!(phase(cx, h, &id), SessionPhase::Live, "still attached");

    // A click on its tab brings the same shell back, no second session.
    click(cx, h, leak(format!("tab-{id}")));
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id)));
    assert!(bounds_in(cx, h, "shell-tab").is_some());
    assert_eq!((shells.connects(), shells.ended()), (1, 0));
}

#[gpui::test]
fn exiting_the_shell_closes_its_tab(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    age(cx, h, &id);
    shells.exit();
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert!(read(cx, h, |w, _| !w.on_shell_tab() && !w.shells.contains_key(&id)));
    assert_eq!(shown(cx, h), "beta", "its neighbor shows");
    assert_eq!(windows(cx).len(), 1);
}

/// A shell that exits while the user is in something over its tab (the
/// palette, Contact Us, a tab's name, Settings or a dialog there) leaves the
/// keyboard to it: the tab closes once they are done (`pane-close-focus`).
#[gpui::test]
fn a_shell_exiting_under_something_in_use_closes_its_tab_after_it(cx: &mut TestAppContext) {
    use crate::views::overlay::ActiveOverlay;
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |_, window, _| window.activate_window());
    let palette = |cx: &mut TestAppContext| {
        read(cx, h, |w, _| match &w.overlay {
            Some(ActiveOverlay::Palette { palette, .. }) => Some(palette.query().to_string()),
            _ => None,
        })
    };
    let message = |cx: &mut TestAppContext| {
        read(cx, h, |w, cx| {
            let (name, email, text) = w.feedback()?.read(cx).inputs();
            Some(format!("{}{}{}", name.read(cx).value(), email.read(cx).value(), text.read(cx).value()))
        })
    };
    let settings = |cx: &mut TestAppContext| read(cx, h, |w, _| w.settings_alone().then(String::new));
    let mut id = id;
    for what in ["the palette", "Contact Us", "a name", "Settings"] {
        age(cx, h, &id);
        update(cx, h, |w, window, cx| match what {
            "the palette" => w.open_palette(window, cx),
            "Contact Us" => w.open_feedback(window, cx),
            "a name" => w.begin_rename("beta", NamePlace::Tab, window, cx),
            _ => w.open_settings(None, window, cx),
        });
        draw(cx, h);
        let text = |cx: &mut TestAppContext| match what {
            "the palette" => palette(cx),
            "Contact Us" => message(cx),
            "a name" => editing(cx, h),
            _ => settings(cx),
        };
        keys(cx, h, "x");
        let before = text(cx).unwrap_or_else(|| panic!("{what} is open"));
        shells.panes.take_typed();
        shells.exit();
        cx.run_until_parked();
        draw(cx, h);
        draw(cx, h);
        keys(cx, h, "x");
        let typed = if what == "Settings" { String::new() } else { format!("{before}x") };
        assert_eq!(text(cx), Some(typed), "{what} keeps the keyboard");
        assert_eq!(shells.panes.take_typed(), []);
        assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()], "{what}: the tab waits");
        assert!(read(cx, h, |w, _| w.saved_shell_tabs().is_empty()), "{what}: nothing to bring back");
        update(cx, h, |w, window, cx| match what {
            "the palette" => w.close_overlay(window, cx),
            "Contact Us" => w.dismiss_dialog(cx),
            "a name" => w.cancel_rename(window, cx),
            _ => w.leave_settings(window, cx),
        });
        draw(cx, h);
        draw(cx, h);
        assert_eq!(tabs_of(cx, h), ["alpha", "beta"], "{what} closed: so does the tab");
        assert_eq!(shown(cx, h), "beta", "{what}: its neighbor shows");
        // The next round's shell.
        click(cx, h, "tab-plus");
        click(cx, h, "launch-open-shell");
        id = tabs_of(cx, h).into_iter().find(|t| is_shell_tab(t)).expect("a shell's tab");
    }
}

/// The Tailscale SSH dialog, over Settings over a shell's tab, whose shell
/// exits: the dialog stays, with the keyboard.
#[gpui::test]
fn a_shell_exiting_under_the_ssh_dialog_leaves_it_the_keyboard(cx: &mut TestAppContext) {
    use shelbi_app::settings::tailscale::{Reading, Tailscale};
    use shelbi_app::settings::tailscale_ssh::test_support::{machine, FakeSsh};
    use shelbi_app::settings::tailscale_ssh::{Offers, Turn};
    let (f, shells) = setup(cx);
    cx.update(|cx| {
        cx.set_global(TerminalSettings::default());
        cx.set_global(crate::platform::launch::StagedSsh(Arc::new(FakeSsh::default())));
    });
    let (h, id) = with_shell(cx, &f);
    age(cx, h, &id);
    update(cx, h, |w, window, cx| w.open_settings(Some(SettingsPage::General), window, cx));
    draw(cx, h);
    update(cx, h, |w, window, cx| {
        let Route::Settings(view) = &w.route else { panic!("Settings is open") };
        view.clone().update(cx, |v, cx| {
            let machines = vec![machine("ohmacky", Offers::No)];
            let again = std::time::Duration::from_secs(20);
            v.tailscale_read(Some(Reading { found: Tailscale::Running, machines, again }), cx);
            v.ask_ssh("n-ohmacky", Turn::On, window, cx);
        });
    });
    draw(cx, h);
    let focus = update(cx, h, |w, window, cx| {
        assert!(w.ssh_dialog(cx).is_some(), "the dialog is open");
        window.focused(cx)
    });
    shells.exit();
    cx.run_until_parked();
    draw(cx, h);
    draw(cx, h);
    assert!(read(cx, h, |w, cx| w.ssh_dialog(cx).is_some()), "it stays");
    assert_eq!(update(cx, h, |_, window, cx| window.focused(cx)), focus, "with the keyboard");
    keys(cx, h, "escape");
    assert!(read(cx, h, |w, cx| w.ssh_dialog(cx).is_none()), "its Esc reaches it");
    update(cx, h, |w, window, cx| w.leave_settings(window, cx));
    draw(cx, h);
    draw(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
}

#[gpui::test]
fn a_shell_exiting_behind_another_tab_closes_it_too(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    age(cx, h, &id);
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    shells.exit();
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert_eq!(shown(cx, h), "alpha", "the tab shown stays");
}

#[gpui::test]
fn command_w_or_its_x_closes_the_shell(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    // ⌘W on it: the tab goes and its session ends; the window stays.
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert_eq!(shells.ended(), 1);
    assert_eq!(windows(cx).len(), 1);
    assert_eq!(shown(cx, h), "beta");
    let _ = id;

    // Its `×`, hovered: nothing to confirm.
    update(cx, h, |w, window, cx| w.open_new_tab(window, cx));
    draw(cx, h);
    click(cx, h, "launch-open-shell");
    let id = tabs_of(cx, h).into_iter().find(|t| is_shell_tab(t)).unwrap();
    let tab = bounds_in(cx, h, leak(format!("tab-{id}"))).unwrap();
    vcx(cx, h).simulate_mouse_move(tab.center(), None, Modifiers::none());
    draw(cx, h);
    assert!(!drawn(cx, h, format!("tab-shell-{id}")), "hovered, its mark is the `×`");
    click(cx, h, leak(format!("tab-close-{id}")));
    assert!(!cx.has_pending_prompt());
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert_eq!(shells.ended(), 2);
}

#[gpui::test]
fn the_only_tab_closing_leaves_the_chooser(cx: &mut TestAppContext) {
    let (f, _) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |w, window, cx| {
        w.tabs = ProjectTabs::new([id.clone()]);
        w.tabs_changed(cx);
        w.close_window(window, cx);
    });
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.chooser && w.shell.is_none() && w.tabs.order().is_empty()));
    assert!(bounds_in(cx, h, "chooser").is_some());
}

#[gpui::test]
fn a_shell_tabs_menu_is_rename_tab_alone_and_it_never_drags(cx: &mut TestAppContext) {
    let (f, _) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    right_click_in(cx, h, leak(format!("tab-{id}")));
    assert!(read(cx, h, |w, _| w.tab_menu.is_open()));
    assert!(bounds_in(cx, h, "tab-context-rename").is_some());
    for gone in ["tab-context-close", "tab-context-close-others", "tab-context-move"] {
        assert!(bounds_in(cx, h, gone).is_none(), "{gone} is a project's");
    }
    click_in(cx, h, "tab-context-rename");
    assert_eq!(editing(cx, h), Some("zsh".into()), "the same editing a double click starts");
    keys(cx, h, "escape");
    assert_eq!((editing(cx, h), label(cx, h, &id)), (None, "zsh".into()));
    update(cx, h, |w, window, cx| w.sidebar_event(SidebarEvent::DragTab(id.clone()), window, cx));
    assert!(read(cx, h, |w, _| !w.tab_reorder.ghost_alive()));
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()]);
}

/// The palette's Open shell commands listed for `h` as it is now.
fn shell_commands(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Vec<String> {
    let model = read(cx, h, |w, _| w.command_model());
    CommandRegistry::new()
        .commands(&model)
        .into_iter()
        .filter(|c| matches!(c.kind(), CommandKind::OpenShell { .. }))
        .map(|c| c.id().to_string())
        .collect()
}

/// Run the registry's command `id` as the palette does: the real dispatch,
/// not the inert window's tap.
fn run_id(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) {
    let kind = CommandKind::from_id(id).unwrap_or_else(|| panic!("{id} resolves"));
    update(cx, h, |w, window, cx| {
        w.tap = None;
        w.run(kind, window, cx)
    });
    draw(cx, h);
}

/// Select workspace `name` as a click on its row does: the main area shows
/// it (no pane attaches in an inert window).
fn select_workspace(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, name: &str) {
    update(cx, h, |w, _, cx| {
        w.client.set_view(View::Session(name.into()));
        cx.notify();
    });
}

fn shell_tab(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> String {
    tabs_of(cx, h).into_iter().rfind(|t| is_shell_tab(t)).expect("a shell's tab")
}

#[gpui::test]
fn the_palettes_open_shell_opens_one_in_home_after_the_tabs(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    run_id(cx, h, "action:open-shell");
    let id = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()], "a tab of its own, replacing none");
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id)));
    assert_eq!(phase(cx, h, &id), SessionPhase::Live);
    assert_eq!(shells.last_dir(), ShellSpec::login().cwd, "the login shell, in $HOME");
    assert!(shells.lock_places().is_empty(), "no project read for it");
    let tab = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap());
    assert_eq!(tab.label.as_ref(), "zsh");

    // From the New tab too: the New tab stays, the shell goes before it.
    click(cx, h, "tab-plus");
    run_id(cx, h, "action:open-shell");
    let second = shell_tab(cx, h);
    assert_ne!(second, id);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str(), second.as_str(), NEW_TAB]);
    assert!(read(cx, h, |w, _| w.shows(&second) && !w.on_new_tab()));
    assert_eq!(shells.connects(), 2);
}

#[gpui::test]
fn open_shell_in_the_project_or_workspace_opens_in_its_folder(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    run_id(cx, h, "action:open-shell-project");
    let id = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", id.as_str()]);
    assert_eq!(shells.lock_places().last().cloned(), Some((Some("alpha".into()), ShellPlace::Project)));
    assert_eq!(shells.last_dir(), std::path::PathBuf::from("/repo/alpha"));
    let label = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap().label);
    assert_eq!(label.as_ref(), "zsh · Alpha", "it says where on its tab");

    // The selected workspace's worktree.
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    select_workspace(cx, h, "alpha-1");
    assert_eq!(read(cx, h, |w, _| w.command_model().shell_workspace), Some("alpha-1".into()));
    run_id(cx, h, "action:open-shell-workspace:alpha-1");
    let ws = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", id.as_str(), ws.as_str()]);
    assert_eq!(
        shells.lock_places().last().cloned(),
        Some((Some("alpha".into()), ShellPlace::Workspace("alpha-1".into())))
    );
    assert_eq!(shells.last_dir(), std::path::PathBuf::from("/repo/alpha/.shelbi/wt/alpha-1"));
    assert!(read(cx, h, |w, _| w.shows(&ws)));
}

#[gpui::test]
fn a_shell_place_that_cant_be_found_opens_nothing(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    run_id(cx, h, "action:open-shell-workspace:far");
    assert_eq!(tabs_of(cx, h), ["alpha"]);
    assert_eq!(shown(cx, h), "alpha");
    assert_eq!(shells.connects(), 0);
    let toast = read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text));
    assert!(toast.is_some_and(|t| t.contains("devbox")), "says why");
}

#[gpui::test]
fn the_project_and_workspace_shells_are_listed_only_where_they_are(cx: &mut TestAppContext) {
    let (f, _) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    // A project tab, no workspace selected.
    update(cx, h, |w, _, _| w.client.set_view(View::Issues));
    assert_eq!(shell_commands(cx, h), ["action:open-shell", "action:open-shell-project"]);

    // A workspace on this machine selected.
    select_workspace(cx, h, "alpha-1");
    assert_eq!(
        shell_commands(cx, h),
        ["action:open-shell", "action:open-shell-project", "action:open-shell-workspace:alpha-1"]
    );
    // The same workspace on another machine: the shell runs here, so none.
    update(cx, h, |w, _, _| w.model.workspaces.iter_mut().for_each(|r| r.is_remote = true));
    assert_eq!(shell_commands(cx, h), ["action:open-shell", "action:open-shell-project"]);

    // The New tab and a shell's tab are no project: only the home folder's.
    click(cx, h, "tab-plus");
    assert_eq!(shell_commands(cx, h), ["action:open-shell"]);
    click(cx, h, "launch-open-shell");
    assert!(read(cx, h, |w, _| w.on_shell_tab()));
    assert_eq!(shell_commands(cx, h), ["action:open-shell"]);
}

/// Catalog row 22 (`ms-window-machine`): a shell tab is this Mac's, but
/// the window moving to a remote doesn't end it: it waits with this Mac's
/// tabs, attached, and is there on the way back.
#[gpui::test]
fn a_shell_tab_keeps_running_while_the_window_is_on_a_remote(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let far = crate::remote_fixture::FarHost::new("wm-shell");
    super::remote_tests::reach(cx, &far);
    super::machine_tests::open_far_in(cx, &far, h);
    assert!(read(cx, h, |w, _| w.shows_key(&super::machine_tests::far_key()) && w.is_remote()));
    assert!(!tabs_of(cx, h).contains(&id), "not among devbox's tabs");
    assert_eq!(shells.ended(), 0, "never ended");
    assert_eq!(phase(cx, h, &id), SessionPhase::Live, "still attached");

    update(cx, h, |w, window, cx| w.switch_machine(shelbi_app::launch::machines::MachineId::Local, window, cx));
    draw(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()]);
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id)), "back on the shell, where it was left");
    assert_eq!(phase(cx, h, &id), SessionPhase::Live);
    assert_eq!(shells.connects(), 1, "the same session, never reconnected");
}

// ----- a tab of panes (sp-desktop-restore) ------------------------------------------------------

/// Split the shown shell tab to the right, and load a Shell in it: the new
/// pane.
pub(super) fn split_shell(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> PaneId {
    split_shell_with(cx, h, PaneCommand::SplitRight)
}

/// Split the shown shell tab with pane chord `cmd`, and load a Shell in it:
/// the new pane.
fn split_shell_with(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, cmd: PaneCommand) -> PaneId {
    vcx(cx, h).simulate_resize(gpui::size(px(1600.0), px(1000.0)));
    draw(cx, h);
    vcx(cx, h).simulate_keystrokes(&crate::keys::test_keys::pane_spec(cmd));
    cx.run_until_parked();
    draw(cx, h);
    draw(cx, h);
    let id = read(cx, h, |w, _| w.shown_panes().map(|s| s.layout().focused().clone())).expect("a set");
    update(cx, h, |w, window, cx| {
        w.apply_overlay_event(crate::views::overlay::OverlayEvent::LoadPane(shelbi_app::panes::LaunchKind::Shell), window, cx)
    });
    draw(cx, h);
    id
}

#[gpui::test]
fn a_shell_tab_splits_and_its_last_pane_closes_it(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let first = shells.last_pane();
    let header = |cx: &mut TestAppContext, pane: &PaneId| {
        let bar = bounds_in(cx, h, leak(format!("pane-header-pane-{pane}"))).expect("a shell's pane has a header");
        assert_eq!(bar.size.height, px(crate::panes::header::HEADER_H));
        assert!(drawn(cx, h, format!("pane-more-pane-{pane}")));
        (bar.top(), drawn(cx, h, format!("pane-line-pane-{pane}")))
    };
    let (top, line) = header(cx, &first);
    assert!(line, "alone, it has the focus");
    let second = split_shell(cx, h);
    assert_ne!(first, second);
    update(cx, h, |w, _, _| w.land_card());
    draw(cx, h);
    assert_eq!((header(cx, &first), header(cx, &second)), ((top, false), (top, true)), "the line went with the focus");
    assert_eq!(read(cx, h, |w, _| w.panes[&PaneHome::shell(&id)].layout().len()), 2);
    assert!(read(cx, h, |w, _| w.panes[&PaneHome::shell(&id)].layout().main_pane().is_none()), "no main pane");
    assert_eq!(shells.panes.connects(&second), 1);
    // ⌘W closes the focused pane, then the tab with its last.
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()], "one pane left: the tab stays");
    assert_eq!(shells.panes.ended(), [second]);
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert_eq!(shells.ended(), 2);
    assert!(read(cx, h, |w, _| !w.panes.contains_key(&PaneHome::shell(&id))), "its set went with it");
}

#[gpui::test]
fn a_shell_tab_comes_back_after_quit(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let first = shells.last_pane();
    let second = split_shell(cx, h);
    let before = read(cx, h, |w, _| w.panes[&PaneHome::shell(&id)].layout().save());
    // ⌘Q: the layouts are written with the window, nothing ends.
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    let mut state = read(cx, h, |w, _| w.window_state.clone());
    assert_eq!(state.shell_tabs.len(), 1);
    assert_eq!(state.shell_tabs[0].layout, before);
    assert_eq!(shells.ended(), 0, "its panes keep running");
    update(cx, h, |_, window, _| window.remove_window());

    // The next launch: the window as it was saved.
    state.tabs = vec![ProjectKey::local("alpha"), ProjectKey::local("beta")];
    let h = cx.update(|cx| {
        open_window("alpha", 0, state, None, cx);
        cx.global::<Shell>().windows.last().unwrap().handle
    });
    draw(cx, h);
    draw(cx, h);
    let tabs = tabs_of(cx, h);
    assert_eq!(tabs.len(), 3);
    let back = tabs[2].clone();
    assert!(is_shell_tab(&back), "at its place: {tabs:?}");
    let tab = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == back).unwrap());
    assert_eq!((tab.label.as_ref(), tab.shell), ("zsh", true));
    assert_eq!(read(cx, h, |w, _| w.panes[&PaneHome::shell(&back)].layout().save()), before, "its panes, as they were");
    for pane in [&first, &second] {
        assert_eq!(shells.panes.spawned(pane), [true, false], "reattached, never started again");
        assert_eq!(shells.panes.connects(pane), 2);
    }
    // It shows as it did.
    click(cx, h, leak(format!("tab-{back}")));
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&back)));
    assert!(bounds_in(cx, h, "shell-tab").is_some());
}

/// A folder of this test's own, made now and removed when it drops.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("shelbi-shell-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// After a reboot (`restore-session`) a shell tab's sessions are gone: the
/// tab comes back at its place with its layout, each gone pane a fresh
/// shell in the folder its shell was last in, and a pane whose session
/// still runs reattaches, never started twice.
#[gpui::test]
fn a_shell_tab_comes_back_after_a_reboot(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let first = shells.last_pane();
    let second = split_shell(cx, h);
    let before = read(cx, h, |w, _| w.panes[&PaneHome::shell(&id)].layout().save());

    // The shells `cd` somewhere; the window asks where they are.
    let went = TempDir::new("went");
    shells.panes.answers_cwd(Some(went.0.clone()));
    update(cx, h, |w, _, cx| w.note_pane_cwds_now(cx));
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    let mut state = read(cx, h, |w, _| w.window_state.clone());
    let saved = &state.shell_tabs[0];
    assert_eq!(
        saved.cwds,
        std::collections::BTreeMap::from([(first.clone(), went.0.clone()), (second.clone(), went.0.clone())]),
        "each pane's folder, saved with the tab"
    );
    assert!(saved.selected, "it was the selected tab");
    update(cx, h, |_, window, _| window.remove_window());

    // The reboot ended the first pane's session; the second's still runs.
    shells.panes.finds(&first, Ok(Found::Gone(shelbi_app::session::PaneEnded::default())));
    shells.panes.answers_cwd(None);
    state.tabs = vec![ProjectKey::local("alpha"), ProjectKey::local("beta")];
    let h = cx.update(|cx| {
        open_window("alpha", 0, state, None, cx);
        cx.global::<Shell>().windows.last().unwrap().handle
    });
    draw(cx, h);
    draw(cx, h);
    let back = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", back.as_str()], "at its place");
    assert_eq!(read(cx, h, |w, _| w.panes[&PaneHome::shell(&back)].layout().save()), before, "its panes, as they were");
    assert_eq!(shells.panes.spawned(&first), [true, true], "a fresh shell under its name");
    let fresh = shells.panes.linked().into_iter().rfind(|(p, _)| *p == first).unwrap().1;
    assert_eq!((fresh.kind, fresh.dir), (LaunchKind::Shell, went.0.clone()), "where it was last");
    assert_eq!(shells.panes.spawned(&second), [true, false], "reattached, never started again");
    let ended = read(cx, h, |w, _| w.panes[&PaneHome::shell(&back)].sessions.values().filter(|s| s.ended.is_some()).count());
    assert_eq!(ended, 0, "no card: both panes run");
    // The folders it knew are kept for the next save.
    let kept = read(cx, h, |w, _| w.saved_shell_tabs()[0].1.cwds.clone());
    assert_eq!(kept.get(&second), Some(&went.0));
}

/// A shell tab whose layout doesn't read when the app opens again: its shells
/// still run, so they come back in it, side by side, none started twice.
#[gpui::test]
fn the_shells_of_a_tab_that_doesnt_read_are_attached_to_again(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, _) = with_shell(cx, &f);
    let first = shells.last_pane();
    let second = split_shell_with(cx, h, PaneCommand::SplitDown);
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    update(cx, h, |w, _, cx| w.record_slot(cx));
    let slot = cx.update(|cx| cx.global::<Shell>().session.slots[0].clone());
    update(cx, h, |_, window, _| window.remove_window());

    // One pane is of a kind this build doesn't have.
    let mut file = serde_json::to_value(window_state::WindowSession { slots: vec![slot] }).unwrap();
    file["slots"][0]["shell_tabs"][0]["layout"]["panes"][second.as_str()] = serde_json::json!({ "kind": "hologram" });
    let dir = TempDir::new("unread");
    let path = dir.0.join("desktop-windows.json");
    std::fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
    let session = window_state::WindowSession::load_from(&path).unwrap();
    let mut plan = window_state::launch_plan(Some(&session), None, None, &|_| true, &|_| WindowState::default());
    let mut state = plan.remove(0).state;
    state.tabs = vec![ProjectKey::local("alpha"), ProjectKey::local("beta")];
    let h = cx.update(|cx| {
        open_window_as(Opening::Blank, 0, state, None, cx);
        cx.global::<Shell>().windows.last().unwrap().handle
    });
    draw(cx, h);
    draw(cx, h);
    let back = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", back.as_str()], "at its place");
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&back)), "the tab it was left on");
    assert_eq!(read(cx, h, |w, _| w.panes[&PaneHome::shell(&back)].layout().leaves()), [first.clone(), second.clone()]);
    for pane in [&first, &second] {
        assert_eq!(shells.panes.spawned(pane), [true, false], "reattached, never started again");
    }
    assert_eq!(shells.ended(), 0);
    // Closing it ends them, as it does any tab's.
    update(cx, h, |w, window, cx| w.end_shell_tab_panes(&back, window, cx));
    cx.run_until_parked();
    assert_eq!(shells.ended(), 2);
}

/// A window left on a shell tab (`restore-session`) comes back at launch
/// on no project, showing that tab, its project tabs beside it.
#[gpui::test]
fn a_window_left_on_a_shell_tab_comes_back_on_it(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, _) = with_shell(cx, &f);
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    update(cx, h, |w, _, cx| w.record_slot(cx));
    let slot = cx.update(|cx| cx.global::<Shell>().session.slots[0].clone());
    assert_eq!(slot.project, None, "a shell tab shows no project");
    update(cx, h, |_, window, _| window.remove_window());

    let mut session = window_state::WindowSession::default();
    session.set(0, slot);
    let plan = window_state::launch_plan(Some(&session), None, None, &|_| true, &|_| WindowState::default());
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].project, None);
    let mut state = plan[0].state.clone();
    state.tabs = vec![ProjectKey::local("alpha"), ProjectKey::local("beta")];
    let h = cx.update(|cx| {
        open_window_as(Opening::Blank, 0, state, None, cx);
        cx.global::<Shell>().windows.last().unwrap().handle
    });
    draw(cx, h);
    draw(cx, h);
    let back = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", back.as_str()]);
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&back)), "the tab it was left on");
    assert!(bounds_in(cx, h, "shell-tab").is_some());
    let _ = shells;
}

/// Quitting keeps a shell tab's panes for the next launch; with Restore
/// previous session on launch off nothing would bring them back, so they
/// end (`restore-session`).
#[gpui::test]
fn quitting_with_restore_off_ends_the_shell_tabs(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, _) = with_shell(cx, &f);
    split_shell(cx, h);
    update(cx, h, |w, _, cx| w.quit_panes(cx));
    assert_eq!(shells.ended(), 0, "restore on: they keep running");
    assert!(cx.update(|cx| crate::app::restores_session(cx)));

    cx.update(|cx| cx.global_mut::<Shell>().fresh = true);
    assert!(!cx.update(|cx| crate::app::restores_session(cx)));
    assert!(!cx.update(|cx| saves_session(cx)), "the window slots aren't written");
    update(cx, h, |w, _, cx| w.quit_panes(cx));
    assert_eq!(shells.ended(), 2, "restore off: both panes end");
}

#[gpui::test]
fn a_renamed_shell_tab_keeps_its_name_through_titles_and_a_relaunch(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    double_click(cx, h, leak(format!("tab-{id}")));
    assert_eq!(editing(cx, h), Some("zsh".into()));
    keys(cx, h, "d e v space 1 enter");
    assert_eq!((editing(cx, h), label(cx, h, &id)), (None, "dev 1".into()));

    // A program in it sets the terminal's title.
    shells.panes.output(&shells.last_pane(), "\x1b]0;vim notes.md\x07");
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(label(cx, h, &id), "dev 1");

    // ⌘Q and the next launch.
    let mut state = read(cx, h, |w, _| w.window_state.clone());
    update(cx, h, |_, window, _| window.remove_window());
    state.tabs = vec![ProjectKey::local("alpha"), ProjectKey::local("beta")];
    let h = cx.update(|cx| {
        open_window("alpha", 0, state, None, cx);
        cx.global::<Shell>().windows.last().unwrap().handle
    });
    draw(cx, h);
    draw(cx, h);
    let back = shell_tab(cx, h);
    assert_eq!(label(cx, h, &back), "dev 1");
}

/// What shell pane `pane`'s header says, and the shown shell tab's mark and
/// label: each an icon's name or a glyph, and a title.
type Said = (String, String);

fn says(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str, pane: &PaneId) -> (Said, Said) {
    draw(cx, h);
    read(cx, h, |w, cx| {
        let (icon, name) = w.panes[&PaneHome::shell(id)].header_says(pane, cx);
        let tab = w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap();
        assert!(tab.shell);
        let mark = tab.program.map_or("command-line".to_string(), |glyph| glyph.to_string());
        ((icon.unwrap(), name), (mark, tab.label.to_string()))
    })
}

fn said(icon: &str, title: &str) -> Said {
    (icon.to_string(), title.to_string())
}

const VIM: &str = "\u{e62b}";
const GIT: &str = "\u{e702}";
const SHELL: &str = "command-line";

fn window_title(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Option<String> {
    draw(cx, h);
    vcx(cx, h).window_title()
}

/// The program in front of a shell (`shell-app-titles`): its name and mark
/// lead its pane's header and its tab, and go when the shell is back.
#[gpui::test]
fn a_shells_program_titles_its_pane_and_its_tab(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let pane = shells.last_pane();
    let idle = (said(SHELL, "Shell"), said(SHELL, "zsh"));
    assert_eq!(says(cx, h, &id, &pane), idle);
    assert_eq!(window_title(cx, h).as_deref(), Some("zsh"));

    shells.panes.runs(&pane, Some("vim"));
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &pane), (said(VIM, "Vim"), said(VIM, "Vim")));
    assert_eq!(window_title(cx, h).as_deref(), Some("Vim"));
    // Drawn in both, each in the box the terminal's mark has.
    for side in [20.0, 16.0] {
        let mark = bounds_in(cx, h, leak(format!("program-icon-e62b-{side}"))).expect("its mark");
        assert_eq!(mark.size, gpui::size(px(side), px(side)));
    }

    // One with no mark of its own, then one nothing knows.
    for name in ["ls", "MyTool"] {
        shells.panes.runs(&pane, Some(name));
        cx.run_until_parked();
        assert_eq!(says(cx, h, &id, &pane), (said(SHELL, name), said(SHELL, name)));
    }
    shells.panes.runs(&pane, None);
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &pane), idle);
    assert_eq!(window_title(cx, h).as_deref(), Some("zsh"));
}

#[gpui::test]
fn a_split_shell_tab_is_titled_by_its_focused_pane(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let first = shells.last_pane();
    let second = split_shell(cx, h);
    shells.panes.runs(&first, Some("vim"));
    shells.panes.runs(&second, Some("git"));
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &second), (said(GIT, "Git"), said(GIT, "Git")), "the new pane has the focus");
    focus(cx, h, &first);
    assert_eq!(says(cx, h, &id, &first), (said(VIM, "Vim"), said(VIM, "Vim")));
    assert_eq!(says(cx, h, &id, &second).0, said(GIT, "Git"), "the other pane says its own");
    assert_eq!(window_title(cx, h).as_deref(), Some("Vim"));

    // The other's program ends: only its own header changes. Then this one's.
    shells.panes.runs(&second, None);
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &second), (said(SHELL, "Shell"), said(VIM, "Vim")));
    focus(cx, h, &second);
    assert_eq!(says(cx, h, &id, &first), (said(VIM, "Vim"), said(SHELL, "zsh")), "an idle shell's tab says zsh");
}

/// It is titled behind another tab too, and a connection that goes takes the
/// program with it.
#[gpui::test]
fn a_shell_tab_behind_another_is_titled_too(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let pane = shells.last_pane();
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    cx.run_until_parked();
    assert!(!read(cx, h, |w, _| w.on_shell_tab()));
    let project = window_title(cx, h);
    assert_ne!(project.as_deref(), Some("zsh"));
    shells.panes.runs(&pane, Some("vim"));
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &pane).1, said(VIM, "Vim"));
    assert_eq!(window_title(cx, h), project, "the window is its project's");
    shells.panes.exit(&pane, Some(1), None);
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &pane).1, said(SHELL, "zsh"));
}

#[gpui::test]
fn a_shell_tab_the_user_named_keeps_its_name_and_has_its_programs_mark(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let pane = shells.last_pane();
    double_click(cx, h, leak(format!("tab-{id}")));
    keys(cx, h, "d e v enter");
    shells.panes.runs(&pane, Some("vim"));
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &pane), (said(VIM, "Vim"), said(VIM, "dev")));

    // After a relaunch the name is still the user's.
    let mut state = read(cx, h, |w, _| w.window_state.clone());
    update(cx, h, |_, window, _| window.remove_window());
    state.tabs = vec![ProjectKey::local("alpha"), ProjectKey::local("beta")];
    let h = cx.update(|cx| {
        open_window("alpha", 0, state, None, cx);
        cx.global::<Shell>().windows.last().unwrap().handle
    });
    draw(cx, h);
    draw(cx, h);
    let back = shell_tab(cx, h);
    shells.panes.runs(&pane, Some("git"));
    cx.run_until_parked();
    assert_eq!(says(cx, h, &back, &pane), (said(GIT, "Git"), said(GIT, "dev")));
}

/// A program that starts or ends while the name is in its field isn't the
/// user's edit: left as it was, the tab keeps following its programs.
#[gpui::test]
fn a_program_starting_under_the_name_field_renames_nothing(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let pane = shells.last_pane();
    double_click(cx, h, leak(format!("tab-{id}")));
    assert_eq!(editing(cx, h), Some("zsh".into()));
    shells.panes.runs(&pane, Some("vim"));
    cx.run_until_parked();
    keys(cx, h, "enter");
    assert_eq!(says(cx, h, &id, &pane).1, said(VIM, "Vim"));
    shells.panes.runs(&pane, None);
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &pane).1, said(SHELL, "zsh"));
}

/// A tab focused on something other than a shell says what that pane's header
/// does.
#[gpui::test]
fn a_shell_tab_focused_on_an_editor_says_so(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let first = shells.last_pane();
    split_shell_with(cx, h, PaneCommand::SplitRight);
    vcx(cx, h).simulate_keystrokes(&crate::keys::test_keys::pane_spec(PaneCommand::SplitDown));
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(label(cx, h, &id), "zsh", "a pane that is choosing");
    update(cx, h, |w, window, cx| {
        w.apply_overlay_event(crate::views::overlay::OverlayEvent::LoadPane(LaunchKind::Editor), window, cx)
    });
    draw(cx, h);
    let editor = shells.last_pane();
    assert_eq!(says(cx, h, &id, &editor).1, said(SHELL, "Editor"));
    // An editor's program isn't a shell's to name.
    shells.panes.runs(&editor, Some("less"));
    cx.run_until_parked();
    assert_eq!(says(cx, h, &id, &editor), (said("pencil-square", "Editor"), said(SHELL, "Editor")));
    focus(cx, h, &first);
    assert_eq!(label(cx, h, &id), "zsh");
}

#[gpui::test]
fn a_shell_that_exits_while_its_renamed_takes_the_field_with_it(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    age(cx, h, &id);
    double_click(cx, h, leak(format!("tab-{id}")));
    shells.exit();
    cx.run_until_parked();
    draw(cx, h);
    draw(cx, h);
    assert!(read(cx, h, |w, _| !w.tabs.contains(&id) && w.rename.is_none()));
}

#[gpui::test]
fn closing_a_window_ends_its_shell_tabs_unless_its_the_last(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    cx.update(|cx| cx.on_window_closed(|cx, id| window_closed(id, cx)).detach());
    let (h, _) = with_shell(cx, &f);
    let other = open(cx, &f, "gamma", 1);
    draw(cx, other);
    // Another window stays: this one's slot won't come back, nor its shells.
    update(cx, h, |_, window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(shells.ended(), 1);

    // The last window closing is the app quitting: they keep running.
    update(cx, other, |w, window, cx| w.open_shell_tab(ShellSpec::login(), ShellTabAt::End, window, cx));
    update(cx, other, |_, window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!(shells.ended(), 1);
}

/// Settings over a shell's tab shows in the shell's place, not under its
/// panes, and leaving it brings the shell back with the keys.
#[gpui::test]
fn settings_opens_in_the_place_of_a_shell(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    cx.update(|cx| cx.set_global(TerminalSettings::default()));
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |w, window, cx| w.perform(HostCall::OpenSettings, window, cx));
    draw(cx, h);
    assert!(drawn(cx, h, "settings-sidebar".into()) && drawn(cx, h, "settings".into()), "the page shows");
    assert!(!drawn(cx, h, "panes".into()), "in place of the shell");
    assert!(read(cx, h, |w, _| w.nav_is_dark()), "its sidebar has the keys");

    // ⌘W closes Settings, not the shell out of sight.
    update(cx, h, |w, window, cx| w.close_window(window, cx));
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.on_shell_tab() && matches!(w.route, Route::View)));
    assert!(drawn(cx, h, "shell-tab".into()) && drawn(cx, h, "panes".into()));
    assert_eq!(phase(cx, h, &id), SessionPhase::Live);
    assert_eq!((shells.connects(), shells.ended()), (1, 0), "the same shell");
    let has_keys = update(cx, h, |w, window, cx| w.focused_pane_target(cx).is_some_and(|f| f.is_focused(window)));
    assert!(has_keys);
}

// ----- Ctrl+H, J, K and L (`shell-tab-focus-keys`) ----------------------------------------------

/// What each of the four types in a shell, when it is the shell's.
const HJKL: [(&str, &[u8]); 4] = [("ctrl-h", b"\x08"), ("ctrl-j", b"\n"), ("ctrl-k", b"\x0b"), ("ctrl-l", b"\x0c")];

/// A shell tab whose highlight is where the focus is at once (no slide),
/// and its pane.
fn focus_rig(cx: &mut TestAppContext) -> (Fixture, Arc<FakeShells>, WindowHandle<ShelbiWindow>, PaneId) {
    let (f, shells) = setup(cx);
    let (h, _) = with_shell(cx, &f);
    update(cx, h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    let pane = shells.last_pane();
    (f, shells, h, pane)
}

/// Click shell pane `id`: it has the focus and the keyboard.
fn focus(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) {
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_clicked(&at, id, window, cx);
    });
    draw(cx, h);
    assert!(pane_has_keys(cx, h, id));
}

/// Press `key` in the shell tab: the pane that has the focus after it (in
/// the layout, by the keyboard, and highlighted alone), and what the
/// tab's programs were sent.
fn press(
    cx: &mut TestAppContext,
    h: WindowHandle<ShelbiWindow>,
    shells: &FakeShells,
    key: &str,
) -> (PaneId, Vec<(PaneId, Vec<u8>)>) {
    shells.panes.take_typed();
    keys(cx, h, key);
    draw(cx, h);
    let (at, all) = read(cx, h, |w, _| {
        let layout = w.shown_panes().expect("the shell's panes").layout();
        (layout.focused().clone(), layout.panes().map(|(id, _)| id.clone()).collect::<Vec<_>>())
    });
    assert!(pane_has_keys(cx, h, &at), "{key}: the focused pane has the keyboard");
    let canvas = cx.update(|cx| cx.global::<Theme>().canvas);
    let lit: Vec<&PaneId> = all.iter().filter(|id| painted_in(cx, h, format!("pane-{id}")) == canvas).collect();
    if all.len() > 1 {
        assert_eq!(lit, [&at], "{key}: the highlight is on the focused pane");
    }
    (at, shells.panes.take_typed())
}

/// Each key from pane `from`: `Some(to)` moves (or stays, `to` being
/// `from`) and types nothing; `None` types itself in `from` once.
fn check_keys(
    cx: &mut TestAppContext,
    h: WindowHandle<ShelbiWindow>,
    shells: &FakeShells,
    from: &PaneId,
    want: [Option<&PaneId>; 4],
) {
    for ((key, bytes), to) in HJKL.into_iter().zip(want) {
        focus(cx, h, from);
        // On Linux a terminal keeps every plain Ctrl key.
        let want = match to.filter(|_| crate::keys::MAC) {
            Some(to) => (to.clone(), vec![]),
            None => (from.clone(), vec![(from.clone(), bytes.to_vec())]),
        };
        assert_eq!(press(cx, h, shells, key), want, "{key} from {from}");
    }
}

#[gpui::test]
fn one_shell_gets_all_four_focus_keys_once_each(cx: &mut TestAppContext) {
    let (_f, shells, h, a) = focus_rig(cx);
    check_keys(cx, h, &shells, &a, [None, None, None, None]);
}

#[gpui::test]
fn ctrl_h_and_l_move_between_a_shell_tabs_panes_side_by_side(cx: &mut TestAppContext) {
    let (_f, shells, h, a) = focus_rig(cx);
    let b = split_shell(cx, h);
    // At each edge focus stays, and the shell gets nothing.
    check_keys(cx, h, &shells, &a, [Some(&a), None, None, Some(&b)]);
    check_keys(cx, h, &shells, &b, [Some(&a), None, None, Some(&b)]);
}

#[gpui::test]
fn ctrl_j_and_k_move_between_a_shell_tabs_stacked_panes(cx: &mut TestAppContext) {
    let (_f, shells, h, a) = focus_rig(cx);
    let b = split_shell_with(cx, h, PaneCommand::SplitDown);
    check_keys(cx, h, &shells, &a, [None, Some(&b), Some(&a), None]);
    check_keys(cx, h, &shells, &b, [None, Some(&b), Some(&a), None]);
}

/// Split both ways, A on the left of B over C: each pane by what is beside,
/// above and below it.
#[gpui::test]
fn the_focus_keys_go_by_what_is_around_the_focused_shell(cx: &mut TestAppContext) {
    let (_f, shells, h, a) = focus_rig(cx);
    let b = split_shell(cx, h);
    let c = split_shell_with(cx, h, PaneCommand::SplitDown);
    check_keys(cx, h, &shells, &c, [Some(&a), Some(&c), Some(&b), Some(&c)]);
    check_keys(cx, h, &shells, &b, [Some(&a), Some(&c), Some(&b), Some(&b)]);
    // B had the focus last, so Ctrl+L from A goes there.
    check_keys(cx, h, &shells, &a, [Some(&a), None, None, Some(&b)]);
}

/// Linux's Ctrl+Shift+H, which a terminal never keeps, steps left.
#[gpui::test]
fn ctrl_shift_h_steps_left_through_a_shell_tab_on_linux(cx: &mut TestAppContext) {
    if crate::keys::MAC {
        return;
    }
    let (_f, shells, h, a) = focus_rig(cx);
    let b = split_shell(cx, h);
    focus(cx, h, &b);
    assert_eq!(press(cx, h, &shells, "ctrl-shift-h"), (a.clone(), vec![]));
    assert_eq!(press(cx, h, &shells, "ctrl-shift-h"), (a, vec![]), "the edge");
}

/// The user's own keys move the focus, the default then being the shell's;
/// the project's global actions (Zen, Switch Provider) stay off.
#[gpui::test]
fn a_shell_tabs_focus_keys_are_the_keymaps(cx: &mut TestAppContext) {
    let (_f, shells, h, a) = focus_rig(cx);
    let b = split_shell(cx, h);
    let yaml = "defaults:\n  global:\n    focus_sidebar: alt-y\n    zen_toggle: f5\n    switch_provider: f6\n";
    let keymaps = shelbi_state::keymap::validate_keymaps_yaml(yaml, None).0;
    update(cx, h, |w, _, _| w.keymaps = keymaps);
    focus(cx, h, &b);
    let ran = Rc::new(std::cell::RefCell::new(Vec::new()));
    let tap = ran.clone();
    update(cx, h, |w, _, _| w.tap = Some(tap));
    assert_eq!(press(cx, h, &shells, "alt-y"), (a, vec![]));
    focus(cx, h, &b);
    assert_eq!(press(cx, h, &shells, "ctrl-h"), (b.clone(), vec![(b.clone(), b"\x08".to_vec())]));
    for key in ["f5", "f6"] {
        let (at, typed) = press(cx, h, &shells, key);
        assert_eq!((at, typed.len()), (b.clone(), 1), "{key} is the shell's");
    }
    assert_eq!(ran.borrow().len(), 0, "no command ran");
    assert!(read(cx, h, |w, _| w.overlay.is_none()));
}

/// The New tab keeps its own keys: none of the four does anything there.
#[gpui::test]
fn the_focus_keys_do_nothing_on_the_new_tab(cx: &mut TestAppContext) {
    let (_f, shells, h, _) = focus_rig(cx);
    split_shell(cx, h);
    let before = read(cx, h, |w, _| w.panes.values().next().unwrap().layout().save());
    update(cx, h, |w, window, cx| w.open_new_tab(window, cx));
    draw(cx, h);
    shells.panes.take_typed();
    for (key, _) in HJKL {
        keys(cx, h, key);
        assert!(read(cx, h, |w, _| w.on_new_tab()), "{key}");
    }
    assert!(shells.panes.take_typed().is_empty());
    assert_eq!(read(cx, h, |w, _| w.panes.values().next().unwrap().layout().save()), before);
}

/// A shell tab's panes are dragged by their headers as a page's are
/// (`pane-header-drag`), and come back where they were put.
#[gpui::test]
fn a_shell_tabs_panes_are_dragged_by_their_headers(cx: &mut TestAppContext) {
    let (f, shells, h, first) = focus_rig(cx);
    let id = tabs_of(cx, h).into_iter().find(|t| is_shell_tab(t)).unwrap();
    let second = split_shell(cx, h);
    let bar = bounds_in(cx, h, leak(format!("pane-header-pane-{second}"))).unwrap().center();
    let over = bounds_in(cx, h, leak(format!("pane-{first}"))).unwrap();
    let at = gpui::point(over.center().x, over.top() + px(20.0));
    vcx(cx, h).simulate_mouse_down(bar, gpui::MouseButton::Left, Modifiers::none());
    vcx(cx, h).simulate_mouse_move(at, gpui::MouseButton::Left, Modifiers::none());
    assert!(drawn(cx, h, "pane-drop".into()));
    vcx(cx, h).simulate_mouse_up(at, gpui::MouseButton::Left, Modifiers::none());
    draw(cx, h);
    let layout = read(cx, h, |w, _| w.panes[&PaneHome::shell(&id)].layout().clone());
    assert_eq!(layout.leaves(), [second.clone(), first.clone()], "over it now");
    assert_eq!(layout.focused(), &second);
    assert!(pane_has_keys(cx, h, &second));

    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    let state = read(cx, h, |w, _| w.window_state.clone());
    assert_eq!(state.shell_tabs[0].layout, layout.save());
    update(cx, h, |_, window, _| window.remove_window());
    let h = cx.update(|cx| {
        open_window("alpha", 0, state, None, cx);
        cx.global::<Shell>().windows.last().unwrap().handle
    });
    draw(cx, h);
    draw(cx, h);
    let back = tabs_of(cx, h).into_iter().find(|t| is_shell_tab(t)).expect("its tab");
    assert_eq!(read(cx, h, |w, _| w.panes[&PaneHome::shell(&back)].layout().save()), layout.save());
    for pane in [&first, &second] {
        assert_eq!(shells.panes.spawned(pane), [true, false], "reattached, never started again");
    }
    drop(f);
}
