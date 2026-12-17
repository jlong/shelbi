//! Settings ▸ General ▸ Tailscale (`tn-setting`): how the group shows for
//! what was found, its writes, the line in Settings ▸ Workspaces that leads to
//! it, and that it opens whatever the window shows: a remote project, the New
//! tab, or nothing at all. The model is `shelbi_app::settings::tailscale`'s.

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;

use gpui::TestAppContext;
use gpui_kit::component::input::InputState;
use shelbi_app::settings::general::SaveStatus;
use shelbi_app::settings::tailscale::{Reading, Tailscale};
use shelbi_state::test_support::CountingTailscale;
use shelbi_state::{TailscaleConfig, UserConfig};

use super::new_tab_tests::launch_deps;
use super::smoke::Harness;
use super::window_tests::{bounds_in, click_in, draw, fixture, open, read, tabs_of, update, vcx};
use super::*;
use crate::views::settings::{SettingsView, TailscaleReader};

const SWITCH: &str = "settings-tailscale-switch";
const TAG: &str = "settings-tailscale-tag";
const CARD: &str = "settings-general-tailscale-card";
const POINTER: &str = "machines-tailscale-link";

pub(super) fn config(enabled: bool) -> UserConfig {
    let mut tailscale = TailscaleConfig::default();
    tailscale.set_enabled(enabled);
    UserConfig { tailscale, ..Default::default() }
}

fn settings_of(w: &ShelbiWindow) -> Entity<SettingsView> {
    match &w.route {
        Route::Settings(view) => view.clone(),
        _ => panic!("Settings is open"),
    }
}

/// Settings ▸ General over `cfg`, after a look that found `found`.
pub(super) fn general(cx: &mut TestAppContext, cfg: UserConfig, found: Tailscale) -> (Harness, Entity<SettingsView>) {
    cx.update(|cx| cx.set_global(TerminalSettings::default()));
    let mut h = Harness::open(cx);
    h.perform(vec![HostCall::OpenSettings]);
    let view = h.window.read_with(&h.cx, |w, _| settings_of(w));
    h.cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.load_config(cfg, window, cx);
            v.tailscale_read(Some(reading(found)), cx);
        })
    });
    h.draw();
    h.draw();
    (h, view)
}

fn reading(found: Tailscale) -> Reading {
    Reading { found, machines: Vec::new(), again: std::time::Duration::from_secs(20) }
}

pub(super) fn saved(h: &mut Harness, view: &Entity<SettingsView>) -> TailscaleConfig {
    view.read_with(&h.cx, |v, _| v.saved().tailscale.clone())
}

fn tag_field(h: &Harness, view: &Entity<SettingsView>) -> Entity<InputState> {
    view.read_with(&h.cx, |v, _| v.tag_input())
}

/// Type `text` as the whole tag, then Return.
fn type_tag(h: &mut Harness, view: &Entity<SettingsView>, text: &str) {
    let input = tag_field(h, view);
    h.cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
        window.focus(&focus, cx);
        input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
    });
    h.key("enter");
    h.draw();
}

#[gpui::test]
fn the_group_shows_by_what_was_found(cx: &mut TestAppContext) {
    let (on, off) = ("settings-tailscale-switch-on", "settings-tailscale-switch-off");
    for (enabled, found, switch, tag, title) in [
        (true, Tailscale::Running, on, true, true),
        (false, Tailscale::Installed, off, false, true),
        (true, Tailscale::NotRunning, on, false, false),
        // Off, and dimmed, whatever the setting says.
        (true, Tailscale::NotFound, off, false, false),
    ] {
        let (mut h, _) = general(cx, config(enabled), found);
        let mut drawn = |s: &'static str| h.cx.debug_bounds(s).is_some();
        assert!(drawn(CARD), "{found:?}");
        assert_eq!((drawn(switch), drawn(TAG)), (true, tag), "{found:?}");
        // The card is one row tall without its title, help and footer.
        let card = h.cx.debug_bounds(CARD).unwrap().size.height;
        assert_eq!(card > gpui::px(60.0), title, "{found:?}: {card:?}");
    }
}

#[gpui::test]
fn the_switch_saves_at_once_unless_there_is_no_tailscale(cx: &mut TestAppContext) {
    let (mut h, view) = general(cx, config(true), Tailscale::Running);
    h.click_selector(SWITCH);
    h.draw();
    assert!(!saved(&mut h, &view).enabled());
    assert!(h.cx.debug_bounds(TAG).is_none(), "off, the tag goes");

    // Stopped, it can still be turned off.
    let (mut h, view) = general(cx, config(true), Tailscale::NotRunning);
    h.click_selector(SWITCH);
    assert!(!saved(&mut h, &view).enabled());

    let (mut h, view) = general(cx, config(true), Tailscale::NotFound);
    h.click_selector(SWITCH);
    assert!(saved(&mut h, &view).enabled(), "dimmed: nothing to turn off");
}

#[gpui::test]
fn a_failed_write_puts_the_switch_back_and_retry_writes_it(cx: &mut TestAppContext) {
    let (mut h, view) = general(cx, config(true), Tailscale::Running);
    view.update(&mut h.cx, |v, _| v.fail_tool_save = Some("disk full".into()));
    h.click_selector(SWITCH);
    h.draw();
    assert!(h.cx.debug_bounds(TAG).is_some(), "on again");
    view.read_with(&h.cx, |v, _| {
        assert!(v.tools().tailscale().enabled() && v.saved().tailscale.enabled());
        assert_eq!(v.tools().status(), &SaveStatus::Failed("disk full".into()));
    });
    h.cx.update(|window, cx| view.update(cx, |v, cx| v.retry_general(false, window, cx)));
    assert!(!saved(&mut h, &view).enabled());
}

#[gpui::test]
fn the_tag_is_typed_checked_and_put_back(cx: &mut TestAppContext) {
    let (mut h, view) = general(cx, config(true), Tailscale::Running);
    let shown = |h: &Harness| tag_field(h, &view).read_with(&h.cx, |s, _| s.value().to_string());
    assert_eq!(shown(&h), "tag:shelbi");

    type_tag(&mut h, &view, "my-devices");
    assert_eq!((saved(&mut h, &view).tag(), shown(&h).as_str()), ("tag:my-devices", "tag:my-devices"));

    type_tag(&mut h, &view, "my devices");
    assert_eq!(saved(&mut h, &view).tag(), "tag:my-devices");
    assert_eq!(shown(&h), "my devices", "what was typed stays, to fix");
    assert!(view.read_with(&h.cx, |v, _| v.tools().draft_error().is_some()));
    h.key("escape");
    h.draw();
    assert_eq!(shown(&h), "tag:my-devices");
    assert!(h.window.read_with(&h.cx, |w, _| matches!(w.route, Route::Settings(_))), "Esc stays in Settings");

    // A failed write puts it back too, and blank is the default.
    view.update(&mut h.cx, |v, _| v.fail_tool_save = Some("disk full".into()));
    type_tag(&mut h, &view, "other");
    assert_eq!(shown(&h), "tag:my-devices");
    type_tag(&mut h, &view, "");
    assert_eq!((saved(&mut h, &view).tag.clone(), shown(&h).as_str()), (None, "tag:shelbi"));
}

#[gpui::test]
fn workspaces_leads_to_general_while_tailscale_is_in_use(cx: &mut TestAppContext) {
    for (enabled, found, shown) in [
        (true, Tailscale::NotFound, false),
        (false, Tailscale::Installed, false),
        (true, Tailscale::NotRunning, false),
        (true, Tailscale::Running, true),
    ] {
        let (mut h, _) = general(cx, config(enabled), found);
        h.window.update(&mut h.cx, |w, cx| w.show_settings_page(SettingsPage::Workspaces, cx));
        h.draw();
        assert_eq!(h.cx.debug_bounds(POINTER).is_some(), shown, "{found:?}");
        if shown {
            h.click_selector(POINTER);
            h.draw();
            assert!(h.cx.debug_bounds(CARD).is_some(), "General shows");
        }
    }
}

/// What opens in any window: General with the group, its sidebar without a
/// project's pages when there's no project.
fn assert_opens_alone(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) {
    update(cx, h, |w, window, cx| w.perform(HostCall::OpenSettings, window, cx));
    let view = read(cx, h, |w, _| settings_of(w));
    update(cx, h, |_, window, cx| {
        view.update(cx, |v, cx| {
            v.load_config(config(true), window, cx);
            v.tailscale_read(Some(reading(Tailscale::Running)), cx);
        })
    });
    draw(cx, h);
    update(cx, h, |_, _, cx| view.update(cx, |v, cx| v.offscreen_scroll_to_end(cx)));
    draw(cx, h);
    for (selector, shown) in [
        (CARD, true),
        (TAG, true),
        ("settings-nav-general", true),
        ("settings-nav-terminal", true),
        ("settings-project", false),
        ("settings-nav-workspaces", false),
    ] {
        assert_eq!(bounds_in(cx, h, selector).is_some(), shown, "{selector}");
    }
    assert!(read(cx, h, |w, _| w.nav_is_dark()), "its sidebar has the keys, and the dark background");
    click_in(cx, h, SWITCH);
    assert!(!view.read_with(cx, |v, _| v.saved().tailscale.enabled()), "and works");
    // The rows take the keys, and a project's page stays out of reach.
    let row = |n: u8| crate::keys::test_keys::row_spec(&format!("ctrl-{n}"));
    vcx(cx, h).simulate_keystrokes(&row(3));
    assert_eq!(view.read_with(cx, |v, _| v.page()), SettingsPage::Keybindings);
    vcx(cx, h).simulate_keystrokes(&row(5));
    assert_eq!(view.read_with(cx, |v, _| v.page()), SettingsPage::Keybindings);
}

#[gpui::test]
fn it_opens_over_the_new_tab(cx: &mut TestAppContext) {
    let f = fixture(cx);
    cx.update(|cx| cx.set_global(TerminalSettings::default()));
    launch_deps(cx);
    let h = open(cx, &f, "alpha", 0);
    update(cx, h, |w, window, cx| w.open_settings(Some(SettingsPage::Workspaces), window, cx));
    click_in(cx, h, "tab-plus");
    assert!(read(cx, h, |w, _| w.on_new_tab()));
    draw(cx, h);
    assert!(bounds_in(cx, h, "settings-sidebar").is_none(), "the tab's own Settings goes with it");
    assert_opens_alone(cx, h);
    // Esc, the switch let go of the keys: the launch screen again, the New tab
    // still selected.
    update(cx, h, |w, window, cx| w.focus_handle.focus(window, cx));
    vcx(cx, h).simulate_keystrokes("escape");
    draw(cx, h);
    assert!(bounds_in(cx, h, CARD).is_none() && bounds_in(cx, h, "settings-sidebar").is_none());
    assert!(read(cx, h, |w, _| w.on_new_tab() && matches!(w.route, Route::View)));
    assert_eq!(tabs_of(cx, h), ["alpha", NEW_TAB]);

    // Left for a project, its pages are back.
    update(cx, h, |w, window, cx| w.perform(HostCall::OpenSettings, window, cx));
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    update(cx, h, |w, window, cx| w.open_settings(Some(SettingsPage::Workspaces), window, cx));
    draw(cx, h);
    assert_eq!(read(cx, h, |w, cx| settings_of(w).read(cx).page()), SettingsPage::Workspaces);
    assert!(bounds_in(cx, h, "settings-nav-workspaces").is_some());
}

#[gpui::test]
fn it_opens_with_no_project(cx: &mut TestAppContext) {
    let f = fixture(cx);
    cx.update(|cx| cx.set_global(TerminalSettings::default()));
    let h = open(cx, &f, "alpha", 0);
    update(cx, h, |w, window, cx| w.after_quit_project(ProjectKey::local("alpha"), window, cx));
    assert!(read(cx, h, |w, _| w.chooser));
    assert_opens_alone(cx, h);
    click_in(cx, h, "settings-back");
    draw(cx, h);
    assert!(bounds_in(cx, h, "chooser").is_some(), "back to choosing a project");
}

/// A home whose `tailscale` counts its runs, read by the app's real look for
/// it, for the smoke test's window: with the setting off, nothing in the app
/// may run it, whatever later work adds. Dropped, the home is put back.
pub(super) struct Counted {
    home: std::path::PathBuf,
    before: Option<std::ffi::OsString>,
    tailscale: CountingTailscale,
    looks: Arc<AtomicUsize>,
    _env: std::sync::MutexGuard<'static, ()>,
}

impl Counted {
    /// Before the window opens.
    pub(super) fn off(cx: &mut TestAppContext) -> Counted {
        let env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shb-desktop-ts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let before = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &home);
        let tailscale = CountingTailscale::install(&home, false);
        let looks = Arc::new(AtomicUsize::new(0));
        let seen = looks.clone();
        cx.update(|cx| {
            cx.set_global(TerminalSettings::default());
            cx.set_global(TailscaleReader(Arc::new(move || {
                let reading = shelbi_app::settings::tailscale::read(&|_, _| None);
                seen.fetch_add(1, SeqCst);
                reading
            })));
        });
        Counted { home, before, tailscale, looks, _env: env }
    }

    /// Open Settings on `page`, as its command does, and let the look it
    /// starts land.
    fn look(&self, h: &mut Harness, page: SettingsPage) {
        let (window, looked) = (h.window.clone(), self.looks.load(SeqCst));
        h.cx.update(|w, cx| window.update(cx, |this, cx| this.open_settings(Some(page), w, cx)));
        h.draw();
        assert!(self.looks.load(SeqCst) > looked, "{page:?} looks for Tailscale");
        h.cx.update(|w, cx| window.update(cx, |this, cx| this.leave_settings(w, cx)));
        h.draw();
    }

    /// After the window has done all it does: nothing ran `tailscale`, though
    /// what it looks for is there to run.
    pub(super) fn check(self, h: &mut Harness) {
        self.look(h, SettingsPage::General);
        self.look(h, SettingsPage::Workspaces);
        assert_eq!(self.tailscale.runs(), [""; 0]);
        // That it would count a run: the stub is `#!/bin/sh`, which Windows
        // can't start.
        if cfg!(unix) {
            self.tailscale.set(true);
            self.look(h, SettingsPage::General);
            assert_eq!(self.tailscale.runs().len(), 1, "it counts: on, the same look runs it");
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        match self.before.take() {
            Some(home) => std::env::set_var("SHELBI_HOME", home),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}
