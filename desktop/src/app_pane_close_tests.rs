//! The keyboard as a pane changes by itself (`pane-close-focus`): its program
//! ends, its attach fails, a restore finds it ended, a split's load menu is
//! ready. What the user is typing in keeps the keyboard, and what is typed
//! next goes there; otherwise the pane that had it hands it on.

use shelbi_app::launch::{FakeRemote, RecentRemotes};
use shelbi_app::panes::Direction;

use super::*;
use crate::views::connect_remote::test_services;
use crate::views::session_view::SessionViewEvent;

/// What the user is in as the pane changes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Busy {
    Palette,
    NewTask,
    ContactUs,
    Connect,
    Rename,
    Sidebar,
}

impl Busy {
    const ALL: [Busy; 6] =
        [Busy::Palette, Busy::NewTask, Busy::ContactUs, Busy::Connect, Busy::Rename, Busy::Sidebar];

    fn start(self, w: &mut ShelbiWindow, window: &mut Window, cx: &mut Context<ShelbiWindow>) {
        match self {
            Busy::Palette => w.open_palette(window, cx),
            Busy::NewTask => w.open_new_task(window, cx),
            Busy::ContactUs => w.open_feedback(window, cx),
            Busy::Connect => w.open_connect(window, cx),
            Busy::Rename => w.begin_rename("alpha", NamePlace::Tab, window, cx),
            Busy::Sidebar => w.focus_sidebar(window, cx),
        }
    }

    fn open(self, cx: &mut TestAppContext, h: Win) {
        update(cx, h, |w, window, cx| self.start(w, window, cx));
        draw(cx, h);
        draw(cx, h);
        assert!(self.has_keys(cx, h), "{self:?} has the keyboard to start with");
    }

    /// Everything typed in it so far (the sidebar takes no text).
    fn text(self, cx: &mut TestAppContext, h: Win) -> String {
        read(cx, h, |w, cx| match self {
            Busy::Palette => match &w.overlay {
                Some(ActiveOverlay::Palette { palette, .. }) if !palette.menu_open() => palette.query().to_string(),
                _ => "(no palette)".into(),
            },
            Busy::NewTask => w.new_task().map_or("(closed)".into(), |d| {
                let (title, text) = d.read(cx).inputs();
                format!("{}{}", title.read(cx).value(), text.read(cx).value())
            }),
            Busy::ContactUs => w.feedback().map_or("(closed)".into(), |d| {
                let (name, email, text) = d.read(cx).inputs();
                format!("{}{}{}", name.read(cx).value(), email.read(cx).value(), text.read(cx).value())
            }),
            Busy::Connect => w.connect_dialog().map_or("(closed)".into(), |d| d.read(cx).flow().host().to_string()),
            Busy::Rename => match w.rename_at(NamePlace::Tab) {
                Some((_, input)) => input.read(cx).value().to_string(),
                None => "(closed)".into(),
            },
            Busy::Sidebar => String::new(),
        })
    }

    /// Whether what is typed goes to it. Types a letter to see.
    fn has_keys(self, cx: &mut TestAppContext, h: Win) -> bool {
        if self == Busy::Sidebar {
            return nav_has_keys(cx, h);
        }
        if self == Busy::Palette && !update(cx, h, |w, window, _| w.focus_handle.is_focused(window)) {
            return false;
        }
        let before = self.text(cx, h);
        keys(cx, h, "x");
        let after = self.text(cx, h);
        // A name starts out selected: the first letter replaces it.
        after == format!("{before}x") || (self == Busy::Rename && after == "x")
    }

    /// The user is done with it.
    fn leave(self, cx: &mut TestAppContext, h: Win) {
        match self {
            Busy::Sidebar => update(cx, h, |w, window, cx| w.focus_main(window, cx)),
            Busy::NewTask | Busy::ContactUs | Busy::Connect => update(cx, h, |w, _, cx| w.dismiss_dialog(cx)),
            Busy::Rename => keys(cx, h, "escape"),
            Busy::Palette => update(cx, h, |w, window, cx| w.close_overlay(window, cx)),
        }
        draw(cx, h);
        draw(cx, h);
        assert!(
            read(cx, h, |w, _| w.overlay.is_none() && !w.modal_open() && !w.renaming()),
            "{self:?} is closed"
        );
    }
}

/// What the pane does by itself.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Change {
    /// Its shell exits cleanly: it closes.
    Exits,
    /// Its shell fails: its card shows.
    Fails,
    /// Its attach fails, its session still there: its card says so.
    CantAttach,
    /// Its attach fails, its shell having exited cleanly: it closes.
    AttachFindsItGone,
    /// A restore finds its shell exited cleanly: it closes.
    RestoredGone,
    /// A restore finds its shell failed: its card shows.
    RestoredFailed,
    /// A restore finds it running: it attaches.
    RestoredLive,
}

impl Change {
    const ALL: [Change; 7] = [
        Change::Exits,
        Change::Fails,
        Change::CantAttach,
        Change::AttachFindsItGone,
        Change::RestoredGone,
        Change::RestoredFailed,
        Change::RestoredLive,
    ];

    fn closes(self) -> bool {
        matches!(self, Change::Exits | Change::AttachFindsItGone | Change::RestoredGone)
    }

    fn happens(self, cx: &mut TestAppContext, h: Win, state: &State, id: &PaneId) {
        match self {
            Change::Exits => {
                age(cx, h, id);
                state.exit(id, Some(0), None);
            }
            Change::Fails => state.exit(id, Some(1), None),
            Change::CantAttach => {
                state.finds(id, Ok(Found::Live));
                attach_fails(cx, h, id);
            }
            Change::AttachFindsItGone => {
                state.finds(id, gone(Some(0), None));
                attach_fails(cx, h, id);
            }
            Change::RestoredGone => restore(cx, h, state, id, gone(Some(0), None)),
            Change::RestoredFailed => restore(cx, h, state, id, gone(Some(1), None)),
            Change::RestoredLive => restore(cx, h, state, id, Ok(Found::Live)),
        }
        cx.run_until_parked();
        draw(cx, h);
        draw(cx, h);
        let kept = layout(cx, h).pane(id).is_some();
        assert_eq!(kept, !self.closes(), "{self:?}: whether its pane stays");
        let card = card(cx, h, id).is_some();
        assert_eq!(card, !self.closes() && self != Change::RestoredLive, "{self:?}: whether its card shows");
    }
}

/// Pane `id`'s connect gave up.
fn attach_fails(cx: &mut TestAppContext, h: Win, id: &PaneId) {
    let view = read(cx, h, |w, _| w.shown_panes().unwrap().sessions[id].view.clone());
    cx.update(|cx| view.update(cx, |_, cx| cx.emit(SessionViewEvent::PaneFailed("it refused".into()))));
}

/// Pane `id` is looked for as a restored one is, and `found`.
fn restore(cx: &mut TestAppContext, h: Win, state: &State, id: &PaneId, found: Result<Found, String>) {
    state.finds(id, found);
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        let set = w.panes.get_mut(&at).unwrap();
        set.sessions.remove(id);
        set.shown.release(id);
        w.look_for_pane(&at, id, window, cx);
    });
}

/// Whether pane `id` has the keyboard: its terminal, or its card.
fn has_keys(cx: &mut TestAppContext, h: Win, id: &PaneId) -> bool {
    update(cx, h, |w, window, cx| {
        let target = w.shown_panes().and_then(|s| s.focus_target(id, cx));
        w.client.focus() == Focus::Main && target.is_some_and(|f| f.contains_focused(window, cx))
    })
}

fn focus_pane(cx: &mut TestAppContext, h: Win, id: &PaneId) {
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_clicked(&at, id, window, cx);
    });
    draw(cx, h);
}

fn close_pane(cx: &mut TestAppContext, h: Win, id: &PaneId) {
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_close(&at, id, window, cx);
    });
    draw(cx, h);
}

/// The Orchestrator with a shell beside it, the keyboard in the shell.
fn rig(cx: &mut TestAppContext) -> (Fixture, Win, Arc<State>, Scratch, PaneId) {
    cx.update(|cx| cx.set_global(test_services(FakeRemote::new(), RecentRemotes::none())));
    let (f, h, state, scratch) = pages(cx);
    // Only an active window tells the name's field that the keyboard left.
    update(cx, h, |w, window, _| {
        w.reduce_motion = Rc::new(|| true);
        window.activate_window()
    });
    let shell = shell_pane(cx, h);
    assert!(has_keys(cx, h, &shell));
    (f, h, state, scratch, shell)
}

/// While the user is in `busy`, a pane beside the shell does each
/// [`Change`], with the keyboard to go back to it and with it to go back to
/// the shell.
fn keeps_the_keyboard(cx: &mut TestAppContext, busy: Busy) {
    let (_f, h, state, _s, shell) = rig(cx);
    for change in Change::ALL {
        for had_keys in [true, false] {
            let what = format!("{busy:?}, {change:?}, the pane had the keyboard: {had_keys}");
            focus_pane(cx, h, &shell);
            let pane = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
            if !had_keys {
                focus_pane(cx, h, &shell);
            }
            busy.open(cx, h);
            state.take_typed();
            change.happens(cx, h, &state, &pane);
            assert!(busy.has_keys(cx, h), "{what}: it keeps the keyboard");
            assert_eq!(state.take_typed(), [], "{what}: nothing typed reached a program");
            // Done with it: the pane it was opened over, or the next one.
            busy.leave(cx, h);
            let next = if had_keys && !change.closes() { &pane } else { &shell };
            assert!(has_keys(cx, h, next), "{what}: then where it goes back to");
            if !change.closes() {
                close_pane(cx, h, &pane);
            }
        }
    }
}

#[gpui::test]
fn the_palette_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    keeps_the_keyboard(cx, Busy::Palette);
}

#[gpui::test]
fn new_task_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    keeps_the_keyboard(cx, Busy::NewTask);
}

#[gpui::test]
fn contact_us_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    keeps_the_keyboard(cx, Busy::ContactUs);
}

#[gpui::test]
fn connect_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    keeps_the_keyboard(cx, Busy::Connect);
}

#[gpui::test]
fn a_rename_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    keeps_the_keyboard(cx, Busy::Rename);
}

#[gpui::test]
fn the_sidebar_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    keeps_the_keyboard(cx, Busy::Sidebar);
}

/// Nothing else in use: the pane with the keyboard hands it to the next one,
/// or to its card. One without it moves nothing.
#[gpui::test]
fn a_pane_that_ends_hands_on_only_its_own_keyboard(cx: &mut TestAppContext) {
    let (_f, h, state, _s, shell) = rig(cx);
    for change in Change::ALL {
        for had_keys in [true, false] {
            let what = format!("{change:?}, it had the keyboard: {had_keys}");
            focus_pane(cx, h, &shell);
            let pane = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
            if !had_keys {
                focus_pane(cx, h, &shell);
            }
            change.happens(cx, h, &state, &pane);
            let next = if had_keys && !change.closes() { &pane } else { &shell };
            assert!(has_keys(cx, h, next), "{what}");
            state.take_typed();
            keys(cx, h, "x");
            let card = !change.closes() && had_keys && change != Change::RestoredLive;
            let typed = if card { vec![] } else { vec![(next.clone(), b"x".to_vec())] };
            assert_eq!(state.take_typed(), typed, "{what}: what is typed next");
            if !change.closes() {
                close_pane(cx, h, &pane);
            }
        }
    }
}

/// The user's own close moves the keyboard to the next pane, from the
/// sidebar too: ⌘W, and the card's Close Pane.
#[gpui::test]
fn closing_a_pane_yourself_moves_the_keyboard_as_before(cx: &mut TestAppContext) {
    let (_f, h, state, _s, shell) = rig(cx);
    let pane = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    draw(cx, h);
    assert!(layout(cx, h).pane(&pane).is_none() && has_keys(cx, h, &shell));
    let pane = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    Change::Fails.happens(cx, h, &state, &pane);
    Busy::Sidebar.open(cx, h);
    close_pane(cx, h, &pane);
    assert!(has_keys(cx, h, &shell));
}

/// A provider panel opened by its key over a page, the keyboard having been
/// in a pane beside it.
#[gpui::test]
fn a_provider_panel_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    let (_f, h, state, _s, shell) = rig(cx);
    for change in Change::ALL {
        focus_pane(cx, h, &shell);
        let pane = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
        update(cx, h, |w, window, cx| assert!(w.open_shown_session_switch(window, cx)));
        draw(cx, h);
        let on_panel = |cx: &mut TestAppContext| {
            update(cx, h, |w, window, cx| w.orchestrator_switch().is_some_and(|p| p.read(cx).has_keys(window, cx)))
        };
        assert!(on_panel(cx), "{change:?}: to start with");
        change.happens(cx, h, &state, &pane);
        assert!(on_panel(cx), "{change:?}");
        keys(cx, h, "escape");
        focus_pane(cx, h, &shell);
        if !change.closes() {
            close_pane(cx, h, &pane);
        }
    }
}

// ----- a split's load menu ------------------------------------------------------

/// Ask for a split, and be in `busy` before what it needs is read.
fn split_then(cx: &mut TestAppContext, h: Win, busy: Busy) {
    update(cx, h, |w, window, cx| {
        w.run_pane_command(PaneCommand::SplitDown, window, cx);
        busy.start(w, window, cx);
    });
    for _ in 0..3 {
        cx.run_until_parked();
        draw(cx, h);
    }
}

#[gpui::test]
fn a_load_menu_waits_for_what_was_opened_meanwhile(cx: &mut TestAppContext) {
    let (_f, h, state, _s, shell) = rig(cx);
    for busy in Busy::ALL {
        focus_pane(cx, h, &shell);
        state.take_typed();
        split_then(cx, h, busy);
        assert!(!menu_open(cx, h), "{busy:?}: no menu over it");
        assert!(busy.has_keys(cx, h), "{busy:?}: it keeps the keyboard");
        assert_eq!(state.take_typed(), [], "{busy:?}");
        // The pane is there, still choosing, and offers its menu again.
        assert_eq!(layout(cx, h).len(), 3, "{busy:?}");
        busy.leave(cx, h);
        let pane = focused(cx, h);
        assert!(pane != shell && has_keys(cx, h, &pane), "{busy:?}: then the new pane");
        keys(cx, h, "enter");
        assert!(menu_open(cx, h), "{busy:?}: its menu");
        keys(cx, h, "escape");
        close_pane(cx, h, &pane);
    }
}

/// Nor over a ⋮ menu opened as the split was on its way.
#[gpui::test]
fn a_load_menu_doesnt_open_over_a_panes_menu(cx: &mut TestAppContext) {
    let (_f, h, _, _s, _) = rig(cx);
    update(cx, h, |w, window, cx| {
        assert!(w.toggle_pane_menu(window, cx));
        let set = w.shown_panes_mut().unwrap();
        set.facts = Some(FakePanes(Arc::default()).facts("alpha").unwrap());
        set.split_waiting = Some(crate::panes::set::WaitingSplit {
            how: shelbi_app::panes::SplitDir::Down,
            dir: "/repo/alpha".into(),
            run: None,
            asked_in: Focus::Main,
        });
    });
    draw(cx, h);
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 3, "the split is made");
    assert!(read(cx, h, |w, _| w.pane_menu().is_open()), "the menu stays");
    assert!(!menu_open(cx, h));
}

/// A split asked for from the sidebar opens its menu, as before.
#[gpui::test]
fn a_split_from_the_sidebar_opens_its_load_menu(cx: &mut TestAppContext) {
    let (_f, h, _, _s, _) = rig(cx);
    Busy::Sidebar.open(cx, h);
    chord(cx, h, PaneCommand::SplitDown);
    assert!(menu_open(cx, h));
    keys(cx, h, "escape");
    assert!(!nav_has_keys(cx, h), "the new pane has the keyboard");
}

/// A workspace's Shell takes the keyboard as it opens, unless something was
/// opened meanwhile: then once that closes.
#[gpui::test]
fn a_workspaces_shell_waits_for_what_was_opened_meanwhile(cx: &mut TestAppContext) {
    let (_f, h, state, _s, _) = rig(cx);
    go(cx, h, &ws("one"));
    for busy in Busy::ALL {
        update(cx, h, |w, window, cx| {
            w.open_workspace_shell(window, cx);
            busy.start(w, window, cx);
        });
        for _ in 0..3 {
            cx.run_until_parked();
            draw(cx, h);
        }
        assert!(busy.has_keys(cx, h), "{busy:?}: it keeps the keyboard");
        assert_eq!(state.take_typed(), [], "{busy:?}");
        busy.leave(cx, h);
        let shell = focused(cx, h);
        assert!(shell != main_id(cx, h) && has_keys(cx, h, &shell), "{busy:?}: then the shell");
        close_pane(cx, h, &shell);
        chord(cx, h, PaneCommand::Focus(Direction::Left));
    }
}

// ----- Settings' dialogs ---------------------------------------------------------

/// A workspace's dialog is over Settings, where no pane shows: a page's pane
/// that changes under it moves nothing.
#[gpui::test]
fn a_workspace_dialog_keeps_the_keyboard_as_a_pane_ends(cx: &mut TestAppContext) {
    let _home = crate::views::workflows_state::tests::Home::with_project("pane-close", "alpha");
    let (_f, h, state, _s, shell) = rig(cx);
    let at = read(cx, h, |w, _| w.pane_home()).unwrap();
    let view = read(cx, h, |w, _| w.shown_panes().unwrap().sessions[&shell].view.clone());
    update(cx, h, |w, window, cx| w.open_settings(Some(SettingsPage::Workspaces), window, cx));
    draw(cx, h);
    update(cx, h, |w, window, cx| {
        let Route::Settings(settings) = &w.route else { panic!("Settings is open") };
        settings.read(cx).workspaces().update(cx, |p, cx| p.load(window, cx));
    });
    draw(cx, h);
    update(cx, h, |w, window, cx| {
        w.open_pool_form(shelbi_app::settings::workspaces::Intent::NewWorkspace, window, cx)
    });
    draw(cx, h);
    let dialog = read(cx, h, |w, _| w.pool_dialog()).expect("New workspace is open");
    let typing = |cx: &mut TestAppContext| {
        keys(cx, h, "x");
        read(cx, h, |_, cx| {
            let name = dialog.read(cx).input(shelbi_app::settings::workspace_form::Focus::Name);
            name.read(cx).value().to_string()
        })
    };
    let before = typing(cx);
    assert!(before.ends_with('x'), "its name has the keyboard: {before}");
    state.take_typed();
    let exited = |code| crate::views::session_view::PaneExit {
        exited: Some(shelbi_proto::Exited { code: Some(code), signal: None, reason: None }),
        lines: Vec::new(),
    };
    state.finds(&shell, gone(Some(1), None));
    cx.update(|cx| view.update(cx, |_, cx| cx.emit(SessionViewEvent::PaneFailed("it refused".into()))));
    cx.run_until_parked();
    let failed = typing(cx);
    assert_eq!(failed, format!("{before}x"), "its attach failed");
    cx.update(|cx| view.update(cx, |_, cx| cx.emit(SessionViewEvent::PaneEnded(exited(1)))));
    cx.run_until_parked();
    let ended = typing(cx);
    assert_eq!(ended, format!("{failed}x"), "it ended");
    update(cx, h, |w, _, cx| {
        let s = w.panes.get_mut(&at).unwrap().sessions.get_mut(&shell).unwrap();
        s.started = cx.background_executor().now() - Duration::from_secs(10);
    });
    cx.update(|cx| view.update(cx, |_, cx| cx.emit(SessionViewEvent::PaneEnded(exited(0)))));
    cx.run_until_parked();
    assert!(read(cx, h, |w, _| !w.panes[&at].sessions.contains_key(&shell)), "it closed");
    assert_eq!(typing(cx), format!("{ended}x"), "it closed");
    assert_eq!(state.take_typed(), []);
}
