//! Settings in its own sidebar (`dt-settings-sections`): opening it pushes
//! the settings sidebar into the leading column on the General page (or the
//! last page used), ⌃1 to ⌃8 and ↑ / ↓ plus Enter switch its pages while it
//! is open (⌘N stays the tabs', and ⌃N keeps its sidebar meaning outside), and Back or Esc
//! return to the view it was opened over with the app sidebar back and its
//! selection on that view's row (`dt-back-syncs-sidebar`).
//!
//! The window is the smoke test's headless one ([`Harness`]) with an
//! injected clock for the push. The settings view reads no disk under test,
//! except the Workflows and Agents tests, which read a throwaway
//! `SHELBI_HOME`.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{px, Bounds, Pixels, TestAppContext};
use shelbi_app::settings::general::{SaveStatus, ToolSetting};
use shelbi_app::view::ReviewState;

use super::smoke::Harness;
use super::*;
use crate::elements::controls::Slider;
use crate::views::column_swap::SLIDE;
use crate::views::sidebar_reveal::REVEAL;
use crate::views::review::tests::{fake_deps, info, row};

struct Settings {
    h: Harness,
    now: Rc<Cell<Instant>>,
}

impl Settings {
    fn open(cx: &mut TestAppContext) -> Settings {
        cx.update(|cx| cx.set_global(TerminalSettings::default()));
        let mut h = Harness::open(cx);
        let now = Rc::new(Cell::new(Instant::now()));
        let n = now.clone();
        let (deps, _sessions, ops) = fake_deps();
        h.window.update(&mut h.cx, |w, _| {
            w.clock = Rc::new(move || n.get());
            w.reduce_motion = Rc::new(|| false);
            w.review_ops = Some(ops);
            w.review_deps = Some(deps);
            w.model.reviews.push(row(ReviewState::Serving));
        });
        h.focus_window();
        h.take_calls();
        Settings { h, now }
    }

    fn update<R>(
        &mut self,
        f: impl FnOnce(&mut ShelbiWindow, &mut Window, &mut Context<ShelbiWindow>) -> R,
    ) -> R {
        let window = self.h.window.clone();
        let r = self
            .h
            .cx
            .update(|win, cx| window.update(cx, |w, cx| f(w, win, cx)));
        self.h.cx.run_until_parked();
        r
    }

    fn read<R>(&self, f: impl FnOnce(&ShelbiWindow, &App) -> R) -> R {
        self.h.window.read_with(&self.h.cx, f)
    }

    /// Open Settings as ⌘, does, and let the push run out.
    fn open_settings(&mut self) {
        self.update(|w, window, cx| w.open_settings(None, window, cx));
        self.settle();
    }

    /// Move the clock past the push's end (and a sidebar hide or show's)
    /// and draw.
    fn settle(&mut self) {
        self.h.draw();
        self.now
            .set(self.now.get() + SLIDE.max(REVEAL) + Duration::from_millis(1));
        self.h.draw();
        // The card's slide goes by frames, however long each took.
        if self.update(|w, _, _| w.land_card()) {
            self.h.draw();
        }
    }

    fn key(&mut self, keystroke: &str) {
        self.h.key(keystroke);
        self.settle();
    }

    fn click(&mut self, selector: &'static str) {
        self.reveal(selector);
        self.h.click_selector(selector);
        self.settle();
    }

    /// Scroll Settings' page until `selector` sits inside it, as a user
    /// would before reaching for it (Appearance's galleries under Display
    /// start below a test window's fold).
    fn reveal(&mut self, selector: &'static str) {
        let (Some(target), Some(view)) = (self.bounds(selector), self.bounds("settings")) else {
            return;
        };
        let dy = if target.bottom() > view.bottom() {
            f32::from(target.bottom() - view.bottom()) + 40.0
        } else if target.top() < view.top() {
            f32::from(target.top() - view.top()) - 40.0
        } else {
            return;
        };
        let page = self.read(|w, _| match &w.route {
            Route::Settings(view) => Some(view.clone()),
            _ => None,
        });
        if let Some(page) = page {
            self.update(|_, _, cx| page.update(cx, |v, cx| v.scroll_by(dy, cx)));
            self.settle();
        }
    }

    fn bounds(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
        self.h.cx.debug_bounds(selector)
    }

    fn drawn(&mut self, selector: &'static str) -> bool {
        self.bounds(selector).is_some()
    }

    /// The page the settings view shows (and its sidebar has marked).
    fn page(&self) -> Option<SettingsPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => Some(view.read(cx).page()),
            _ => None,
        })
    }

    /// The settings sidebar row the selection chip is on.
    fn selected_row(&mut self) -> Option<SettingsPage> {
        let at = self.bounds("settings-nav-selection")?.origin;
        shelbi_app::settings::pages().find(|p| self.bounds(p.selector()).is_some_and(|b| b.contains(&at)))
    }

    /// Whether the page itself has the keys, no control on it.
    fn page_focused(&mut self) -> bool {
        let page = self.read(|w, cx| w.settings_page(cx)).expect("a page shows");
        let page = self.read(|_, cx| gpui::Focusable::focus_handle(page.read(cx), cx));
        self.h.cx.update(|window, _| page.is_focused(window))
    }

    fn window_focused(&mut self) -> bool {
        let handle = self.read(|w, _| w.focus_handle.clone());
        self.h.cx.update(|window, _| handle.is_focused(window))
    }
}

#[gpui::test]
fn settings_takes_the_column_with_its_own_sidebar(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    let column_w = s.bounds("leading-column").expect("the column").size.width;
    s.open_settings();

    assert!(s.drawn("column-settings") && s.drawn("settings-sidebar"));
    assert!(!s.drawn("sidebar"), "the app sidebar is out of the column");
    assert_eq!(
        s.bounds("leading-column").expect("the column").size.width,
        column_w
    );
    for selector in [
        "settings-back",
        "settings-nav-general",
        "settings-nav-keybindings",
        "settings-nav-terminal",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    // The frame's sidebar has no footer: no Zen pill, no settings gear.
    assert!(!s.drawn("sidebar-zen") && !s.drawn("sidebar-settings"));
    // Its header row has Search and Toggle sidebar (State=Settings,
    // 2252:27533), 4pt apart; the tab bar over it has no search.
    assert!(s.drawn("settings-search") && s.drawn("settings-toggle"));
    let (search, toggle) = (s.bounds("settings-search").unwrap(), s.bounds("settings-toggle").unwrap());
    assert_eq!(search.right() + gpui::px(4.0), toggle.left());
    // The frame's insets (2252:27532): the back button and the rows 12pt in,
    // each row's icon 8pt and its hotkey 12pt inside it, and the section
    // labels over the icons.
    let sidebar = s.bounds("settings-sidebar").unwrap();
    let (back, row) = (s.bounds("settings-back").unwrap(), s.bounds("settings-nav-general").unwrap());
    assert_eq!((back.left() - sidebar.left(), row.left() - sidebar.left()), (gpui::px(12.0), gpui::px(12.0)));
    assert_eq!(sidebar.right() - row.right(), gpui::px(12.0));
    let (icon, end) = (s.bounds("nav-item-icon-General").unwrap(), s.bounds("nav-item-end-General").unwrap());
    assert_eq!((icon.left() - row.left(), row.right() - end.right()), (gpui::px(8.0), gpui::px(12.0)));
    assert_eq!(s.bounds("settings-section-text").unwrap().left(), icon.left(), "the labels over the icons");
    assert!(!s.drawn("tab-bar-search") && !s.drawn("tab-bar-sidebar"));
    assert_eq!(s.page(), Some(SettingsPage::General));
    assert_eq!(s.selected_row(), Some(SettingsPage::General));
    assert!(s.drawn("settings-page-general"));
    assert!(s.window_focused(), "the settings sidebar has the keys");
}

#[gpui::test]
fn each_page_shows_its_controls(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    assert!(s.drawn("settings-cli-path") && s.drawn("settings-cli-browse"));
    assert!(s.drawn("settings-notify-A task is ready for review"));
    assert!(!s.drawn("settings-font-size") && !s.drawn("settings-open-keys"));
    // Display, the theme and the App icon are Appearance's.
    assert!(!s.drawn("settings-contrast"));
    assert!(!s.drawn("settings-theme-Auto") && !s.drawn("settings-theme-gallery") && !s.drawn("settings-app-icon-retro"));
    s.key(&crate::keys::test_keys::row_spec("ctrl-2"));
    assert!(s.drawn("settings-page-appearance"));
    assert!(s.drawn("settings-contrast") && s.drawn("settings-window-opacity"));
    assert!(s.drawn("settings-theme-Auto") && s.drawn("settings-theme-gallery") && s.drawn("settings-app-icon-retro"));
    assert!(!s.drawn("settings-cli-path"));

    s.key(&crate::keys::test_keys::row_spec("ctrl-3"));
    // Open keys.yaml is the header's ⋯ menu's.
    assert!(s.drawn("settings-page-keybindings") && !s.drawn("settings-open-keys"));
    s.click("settings-keybindings-menu");
    assert!(s.drawn("settings-open-keys"));
    assert!(!s.drawn("settings-cli-path") && !s.drawn("settings-font-size"));

    s.key(&crate::keys::test_keys::row_spec("ctrl-4"));
    assert!(s.drawn("settings-page-terminal"));
    assert!(
        s.drawn("settings-font-size")
            && s.drawn("settings-font-size-up")
    );
    // The Option key setting is macOS's: Linux's Alt is always Meta.
    assert_eq!(s.drawn("settings-option-button"), crate::keys::MAC);
    assert!(!s.drawn("settings-open-keys") && !s.drawn("settings-theme-Auto"));

    s.click("settings-nav-workflows");
    assert!(s.drawn("settings-page-workflows") && s.drawn("settings-workflows"));
    assert!(s.drawn("workflows-new") && s.drawn("statuses-new") && s.drawn("statuses-edit-yaml"));
    assert!(s.drawn("status-categories"));
    assert!(!s.drawn("settings-font-size"));
}

#[gpui::test]
fn the_numbered_chords_switch_pages_inside_settings_only(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.key(&crate::keys::test_keys::row_spec("ctrl-4"));
    assert_eq!(
        (s.page(), s.selected_row()),
        (Some(SettingsPage::Terminal), Some(SettingsPage::Terminal))
    );
    s.key(&crate::keys::test_keys::row_spec("ctrl-3"));
    assert_eq!(s.page(), Some(SettingsPage::Keybindings));
    // ⌃5 is Phones, the last Global page; ⌃6 to ⌃9 are the project's
    // pages in sidebar order, Navigation right under Project (Issues and
    // the pages under it have none).
    for (key, page) in [
        ("ctrl-2", SettingsPage::Appearance),
        ("ctrl-5", SettingsPage::Phones),
        ("ctrl-6", SettingsPage::Properties),
        ("ctrl-7", SettingsPage::Navigation),
        ("ctrl-8", SettingsPage::Orchestrator),
        ("ctrl-9", SettingsPage::Agents),
    ] {
        s.key(&crate::keys::test_keys::row_spec(key));
        assert_eq!(s.page(), Some(page), "{key}");
    }
    s.key(&crate::keys::test_keys::row_spec("ctrl-3"));
    s.key(&crate::keys::test_keys::row_spec("ctrl-0"));
    assert_eq!(s.page(), Some(SettingsPage::Keybindings), "no page is ⌃0");
    assert!(s.h.take_calls().is_empty(), "no sidebar row opened");

    // ⌘N stays the tabs': it opens no page.
    s.key(&crate::keys::test_keys::app_spec("cmd-1"));
    assert_eq!(s.page(), Some(SettingsPage::Keybindings));
    assert!(s.h.take_calls().is_empty());

    // Outside Settings, ⌘1 is the first tab (the shown project's: nothing
    // to switch to) and ⌃1 the sidebar's first numbered row.
    s.key("escape");
    s.h.take_calls();
    s.key(&crate::keys::test_keys::app_spec("cmd-1"));
    assert!(s.h.take_calls().is_empty(), "already on the first tab");
    s.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    let mut calls = Vec::new();
    commands::dispatch_command(
        &CommandKind::FocusWorkspace {
            workspace: "alpha-1".into(),
        },
        &mut calls,
    );
    assert_eq!(s.h.take_calls(), calls);
    assert_eq!(s.page(), None);
}

#[gpui::test]
fn up_down_and_enter_walk_the_settings_rows(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.key("down");
    assert_eq!(
        s.selected_row(),
        Some(SettingsPage::Appearance),
        "the selection moves"
    );
    assert_eq!(
        s.page(),
        Some(SettingsPage::General),
        "but opens nothing yet"
    );
    s.key("down");
    assert_eq!(s.selected_row(), Some(SettingsPage::Keybindings));
    s.key("down");
    s.key("down");
    assert_eq!(s.selected_row(), Some(SettingsPage::Phones), "Phones is the last Global page");
    s.key("down");
    assert_eq!(
        s.selected_row(),
        Some(SettingsPage::Properties),
        "it crosses into the project section, Project first"
    );
    for page in [
        SettingsPage::Navigation,
        SettingsPage::Orchestrator,
        SettingsPage::Agents,
        SettingsPage::Issues,
        SettingsPage::Docs,
        SettingsPage::Changelog,
        SettingsPage::Workflows,
        SettingsPage::Workspaces,
    ] {
        s.key("down");
        assert_eq!(s.selected_row(), Some(page));
    }
    s.key("down");
    assert_eq!(
        s.selected_row(),
        Some(SettingsPage::Workspaces),
        "it stops at the last row"
    );
    s.key("enter");
    assert_eq!(s.page(), Some(SettingsPage::Workspaces));
    for _ in 0..10 {
        s.key("up");
    }
    s.key("enter");
    assert_eq!(
        (s.page(), s.selected_row()),
        (Some(SettingsPage::Terminal), Some(SettingsPage::Terminal))
    );
    assert!(
        s.h.take_calls().is_empty(),
        "the app sidebar's rows stay shut"
    );
}

#[gpui::test]
fn a_row_click_shows_its_page(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.click("settings-nav-terminal");
    assert_eq!(
        (s.page(), s.selected_row()),
        (Some(SettingsPage::Terminal), Some(SettingsPage::Terminal))
    );
}

#[gpui::test]
fn back_and_esc_return_to_the_view_with_its_sidebar_row_selected(cx: &mut TestAppContext) {
    for leave in ["back", "escape"] {
        let mut s = Settings::open(cx);
        s.update(|w, _, _| w.client.set_view(View::Issues));
        s.h.draw();
        assert_eq!(
            s.read(|w, cx| w.selected(cx)),
            Some(SidebarTarget::View(View::Issues))
        );
        s.open_settings();
        assert_eq!(
            s.read(|w, cx| w.selected(cx)),
            None,
            "{leave}: no app row while Settings is up"
        );

        if leave == "back" {
            s.click("settings-back");
        } else {
            s.key("escape");
        }
        assert_eq!(
            s.h.take_calls(),
            vec![HostCall::ShowView(View::Issues)],
            "{leave}"
        );
        assert!(
            s.drawn("sidebar") && !s.drawn("column-settings"),
            "{leave}: the app sidebar is back"
        );
        assert_eq!(s.page(), None);
        assert_eq!(
            s.read(|w, cx| w.selected(cx)),
            Some(SidebarTarget::View(View::Issues)),
            "{leave}: its row is selected again"
        );
        assert_eq!(s.read(|w, _| w.client.focus()), Focus::Sidebar, "{leave}");
        assert!(s.window_focused(), "{leave}: the sidebar's keys");
        // The app sidebar's keys work again.
        s.key("down");
        assert_ne!(
            s.read(|w, cx| w.selected(cx)),
            Some(SidebarTarget::View(View::Issues)),
            "{leave}"
        );
    }
}

#[gpui::test]
fn settings_reopens_on_the_page_last_used(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.key(&crate::keys::test_keys::row_spec("ctrl-4"));
    s.key("escape");
    s.open_settings();
    assert_eq!(
        (s.page(), s.selected_row()),
        (Some(SettingsPage::Terminal), Some(SettingsPage::Terminal))
    );
}

#[gpui::test]
fn settings_over_a_review_returns_to_the_review(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.update(|w, window, cx| w.open_review(info(), window, cx));
    s.settle();
    assert!(s.drawn("column-review"));
    s.open_settings();
    assert!(s.drawn("column-settings") && !s.drawn("column-review"));
    s.key("escape");
    s.settle();
    assert!(
        s.drawn("column-review") && !s.drawn("column-settings"),
        "the review panel is back"
    );
    assert!(s.read(|w, _| matches!(w.route, Route::Review)));
    assert_eq!(s.read(|w, cx| w.shown_review(cx)), Some("t-1".into()));
}

#[gpui::test]
fn the_settings_search_opens_the_palette(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.click("settings-search");
    assert!(s.read(|w, _| w.overlay.is_some()), "Search opens the palette over Settings");
}

#[gpui::test]
fn toggle_sidebar_collapses_the_settings_sidebar(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    let full = s.bounds("settings-sidebar").expect("drawn").size.width;
    // Its header's toggle slides it out like the app's sidebar: clipped at
    // its full width.
    s.h.click_selector("settings-toggle");
    s.now.set(s.now.get() + Duration::from_millis(30));
    s.h.draw();
    let column = s.bounds("leading-room").expect("still going").size.width;
    let slid = s.bounds("settings-sidebar").expect("still drawn");
    assert!(column > px(0.0) && column < full, "{column:?}");
    assert_eq!(slid.size.width, full, "never laid out narrower");
    assert!(slid.origin.x < px(0.0), "slid left");
    s.settle();
    assert!(!s.drawn("settings-sidebar") && !s.drawn("leading-column"));
    assert!(s.drawn("settings-page-general"), "the page stays");
    assert!(s.drawn("tab-bar-sidebar"), "the tab bar keeps the toggle");
    s.click("tab-bar-sidebar");
    assert!(s.drawn("settings-sidebar"));
}

#[gpui::test]
fn a_typed_letter_in_a_field_stays_the_fields(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.key(&crate::keys::test_keys::row_spec("ctrl-4"));
    s.click("settings-font-size");
    assert!(!s.window_focused(), "the field has focus");
    s.key("j");
    assert_eq!(
        s.selected_row(),
        Some(SettingsPage::Terminal),
        "j didn't move the settings selection"
    );
}

/// The Shelbi CLI field's text, as the General page shows it.
fn cli_shown(s: &mut Settings, view: &Entity<SettingsView>) -> String {
    s.h.cx.update(|_, cx| view.read(cx).cli_shown(cx))
}

/// Bootstrap found `automatic` at launch, as the app's shell keeps it.
fn launched_with(s: &mut Settings, automatic: Option<&str>) {
    s.h.cx.update(|_, cx| {
        cx.set_global(Shell::default());
        let mut ready = inert_ready();
        ready.automatic = automatic.map(std::path::PathBuf::from);
        crate::app::share_ready(ready, cx);
    });
}

#[gpui::test]
fn the_cli_field_is_read_only_and_shows_the_cli_found_at_launch(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    launched_with(&mut s, Some("/opt/homebrew/bin/shelbi"));
    s.open_settings();
    let view = general_page(&mut s, shelbi_state::UserConfig::default());
    assert_eq!(cli_shown(&mut s, &view), "/opt/homebrew/bin/shelbi");
    assert!(s.drawn("settings-cli-browse") && !s.drawn("settings-cli-reset"), "no override to reset");

    // Nothing in it takes the keys: a click gives them to the page, and a
    // typed letter goes there, not into it.
    s.click("settings-cli-path");
    assert!(s.page_focused(), "the field can't be focused");
    s.key("j");
    assert_eq!(cli_shown(&mut s, &view), "/opt/homebrew/bin/shelbi");

    // A save that isn't a Browse pick never writes the path it shows.
    // (Notifications sit below the window's fold: scroll to them.)
    s.update(|_, _, cx| view.update(cx, |v, cx| v.offscreen_scroll_to_end(cx)));
    s.settle();
    s.click("settings-notify-A task is ready for review");
    let saved = s.h.cx.update(|_, cx| view.read(cx).saved().clone());
    assert!(!saved.desktop.notifications.review_ready(), "the switch saved");
    assert_eq!(saved.desktop.cli_path, None, "discovery stays in effect");
}

/// General's Startup switch (`restore-session`): on by default, a click
/// saves `desktop.restore_session: false`, another removes the key, and a
/// config that says off shows off.
#[gpui::test]
fn restore_previous_session_on_launch_is_on_by_default_and_saves_off(cx: &mut TestAppContext) {
    use crate::views::settings::{RESTORE_SESSION_ID, RESTORE_SESSION_LABEL};
    let mut s = Settings::open(cx);
    launched_with(&mut s, None);
    s.open_settings();
    let view = general_page(&mut s, shelbi_state::UserConfig::default());
    assert!(s.drawn(RESTORE_SESSION_ID), "{RESTORE_SESSION_LABEL} shows on General");
    assert!(s.h.cx.update(|_, cx| view.read(cx).restores_session()), "on by default");

    s.click(RESTORE_SESSION_ID);
    assert!(!s.h.cx.update(|_, cx| view.read(cx).restores_session()));
    let off = saved(&mut s, &view);
    assert_eq!(off.desktop.restore_session, Some(false), "off is written");
    assert!(!off.desktop.restores_session());

    s.click(RESTORE_SESSION_ID);
    assert_eq!(saved(&mut s, &view).desktop.restore_session, None, "on is the default: the key goes");

    // A config that says off shows off.
    let mut cfg = shelbi_state::UserConfig::default();
    cfg.desktop.restore_session = Some(false);
    let view = general_page(&mut s, cfg);
    assert!(!s.h.cx.update(|_, cx| view.read(cx).restores_session()));
}

#[gpui::test]
fn browse_sets_the_override_and_reset_clears_it(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    launched_with(&mut s, Some("/opt/homebrew/bin/shelbi"));
    s.open_settings();
    let view = general_page(&mut s, shelbi_state::UserConfig::default());

    // What Browse does with the file the dialog picked.
    s.update(|_, _, cx| view.update(cx, |v, cx| v.pick_cli(std::path::Path::new("/Users/me/bin/shelbi"), cx)));
    s.settle();
    assert_eq!(cli_shown(&mut s, &view), "/Users/me/bin/shelbi");
    let saved = s.h.cx.update(|_, cx| view.read(cx).saved().desktop.cli_path.clone());
    assert_eq!(saved, Some("/Users/me/bin/shelbi".into()));
    assert!(s.drawn("settings-cli-reset"));

    s.click("settings-cli-reset");
    assert_eq!(cli_shown(&mut s, &view), "/opt/homebrew/bin/shelbi", "back to the found CLI");
    let saved = s.h.cx.update(|_, cx| view.read(cx).saved().desktop.cli_path.clone());
    assert_eq!(saved, None, "the key is removed");
    assert!(!s.drawn("settings-cli-reset"));
}

#[gpui::test]
fn an_override_from_config_shows_with_reset(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    launched_with(&mut s, None);
    s.open_settings();
    let mut cfg = shelbi_state::UserConfig::default();
    cfg.desktop.cli_path = Some("~/bin/shelbi".into());
    let view = general_page(&mut s, cfg);
    assert_eq!(cli_shown(&mut s, &view), "~/bin/shelbi");
    assert!(s.drawn("settings-cli-reset"));

    // Reset with nothing found says so rather than showing a blank field.
    s.click("settings-cli-reset");
    assert_eq!(cli_shown(&mut s, &view), crate::views::settings::CLI_NOT_FOUND);
}

/// The installed tools a test's pickers list: Neovim (CLI) and Zed (an app)
/// for the editor, Kaleidoscope for the diff.
fn detected_tools() -> shelbi_state::tools::DetectedTools {
    use shelbi_state::tools::ToolOption;
    use shelbi_state::ToolChoice;
    let option = |name: &str, choice: ToolChoice| ToolOption { name: name.into(), ..ToolOption::custom(&choice) };
    shelbi_state::tools::DetectedTools {
        editors: vec![
            option("Neovim", ToolChoice::Command("nvim".into())),
            option("Zed", ToolChoice::app("/Applications/Zed.app")),
        ],
        diff_tools: vec![option("Kaleidoscope", ToolChoice::app("/Applications/Kaleidoscope.app"))],
        git_difftool: Some("vimdiff".into()),
        ..Default::default()
    }
}

/// General, read as `cfg`, its pickers listing [`detected_tools`].
fn tools_page(s: &mut Settings, cfg: shelbi_state::UserConfig) -> Entity<SettingsView> {
    let view = general_page(s, cfg);
    s.update(|_, _, cx| view.update(cx, |v, cx| v.set_detected_tools(detected_tools(), cx)));
    s.settle();
    view
}

/// Open `setting`'s picker (it has the keys then).
fn open_picker(s: &mut Settings, view: &Entity<SettingsView>, setting: ToolSetting) {
    s.update(|_, window, cx| {
        let select = view.read(cx).tool_select(setting);
        select.update(cx, |p, cx| p.open(window, cx));
    });
    s.settle();
}

fn saved(s: &mut Settings, view: &Entity<SettingsView>) -> shelbi_state::UserConfig {
    s.h.cx.update(|_, cx| view.read(cx).saved().clone())
}

#[gpui::test]
fn the_editor_picker_lists_the_choices_and_a_pick_saves_it(cx: &mut TestAppContext) {
    use shelbi_state::ToolChoice;
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = tools_page(&mut s, shelbi_state::UserConfig::default());
    assert!(s.drawn("settings-editor-button") && s.drawn("settings-diff-tool-button"));
    let label = |s: &mut Settings, setting| {
        s.h.cx.update(|_, cx| view.read(cx).tools().picker(setting).current_label())
    };
    assert_eq!(label(&mut s, ToolSetting::Editor), "Default ($EDITOR or vim)");
    assert_eq!(label(&mut s, ToolSetting::DiffTool), "Shelbi's diff view");

    // Default, Neovim, Zed, Browse…, Other command….
    open_picker(&mut s, &view, ToolSetting::Editor);
    assert!(s.drawn("settings-editor-menu"));
    assert!(s.drawn("settings-editor-option-4") && !s.drawn("settings-editor-option-5"));
    // ↓ ↓ to Zed; Return saves it, and only it.
    s.key("down");
    s.key("down");
    s.key("enter");
    assert!(!s.drawn("settings-editor-menu"), "a pick closes the menu");
    let cfg = saved(&mut s, &view);
    assert_eq!(cfg.editor, Some(ToolChoice::app("/Applications/Zed.app")));
    assert_eq!(cfg.diff_tool, None);
    assert_eq!(label(&mut s, ToolSetting::Editor), "Zed");

    // Back to the default clears the key.
    open_picker(&mut s, &view, ToolSetting::Editor);
    s.key("up");
    s.key("up");
    s.key("enter");
    assert_eq!(saved(&mut s, &view).editor, None);
}

/// Shells for the Default shell's picker: PowerShell 7 (the default) and
/// Git Bash.
fn with_shells(mut detected: shelbi_state::tools::DetectedTools) -> shelbi_state::tools::DetectedTools {
    use shelbi_state::shells::{InstalledShell, ShellKind};
    detected.shells = vec![
        InstalledShell { kind: ShellKind::Pwsh, path: r"C:\Program Files\PowerShell\7\pwsh.exe".into() },
        InstalledShell { kind: ShellKind::GitBash, path: r"C:\Program Files\Git\bin\bash.exe".into() },
    ];
    detected.default_shell = Some(r"C:\Program Files\PowerShell\7\pwsh.exe".into());
    detected
}

#[gpui::test]
fn the_default_shell_lists_the_installed_shells_on_windows_only(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = general_page(&mut s, shelbi_state::UserConfig::default());
    s.update(|_, _, cx| view.update(cx, |v, cx| v.set_detected_tools(with_shells(detected_tools()), cx)));
    s.settle();
    let windows = shelbi_state::shells::offers_setting();
    assert_eq!(s.drawn("settings-default-shell-row"), windows, "the row is Windows' alone");
    let label = |s: &mut Settings| s.h.cx.update(|_, cx| view.read(cx).tools().shell_picker().current_label());
    assert_eq!(label(&mut s), "PowerShell 7 (pwsh)", "unset shows what the default runs");

    // Git Bash saves its id, and only it.
    s.update(|_, _, cx| view.update(cx, |v, cx| v.pick_shell(1, cx)));
    s.settle();
    let cfg = saved(&mut s, &view);
    assert_eq!((cfg.shell.as_deref(), cfg.editor.as_ref()), (Some("git-bash"), None));
    assert_eq!(label(&mut s), "Git Bash");
    assert!(!s.drawn("settings-default-shell-missing"));
}

#[gpui::test]
fn an_uninstalled_default_shell_says_what_runs_instead(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    let cfg = shelbi_state::UserConfig { shell: Some("wsl".into()), ..Default::default() };
    let view = general_page(&mut s, cfg);
    s.update(|_, _, cx| view.update(cx, |v, cx| v.set_detected_tools(with_shells(detected_tools()), cx)));
    s.settle();
    let label = s.h.cx.update(|_, cx| view.read(cx).tools().shell_picker().current_label());
    assert_eq!(label, "WSL (not installed)");
    assert_eq!(s.drawn("settings-default-shell-missing"), shelbi_state::shells::offers_setting());
    // Picking the missing entry again saves nothing.
    s.update(|_, _, cx| view.update(cx, |v, cx| v.pick_shell(2, cx)));
    s.settle();
    assert_eq!(saved(&mut s, &view).shell.as_deref(), Some("wsl"));
}

#[gpui::test]
fn a_failed_tool_save_goes_back_and_says_why(cx: &mut TestAppContext) {
    use shelbi_state::ToolChoice;
    let mut s = Settings::open(cx);
    s.open_settings();
    let cfg = shelbi_state::UserConfig { diff_tool: Some(ToolChoice::Command("difft".into())), ..Default::default() };
    let view = tools_page(&mut s, cfg);
    s.update(|_, _, cx| view.update(cx, |v, _| v.fail_tool_save = Some("Couldn't save config.yaml: disk full".into())));
    open_picker(&mut s, &view, ToolSetting::DiffTool);
    // The current setting (difft) is listed as yours; ↑ to Kaleidoscope.
    s.key("up");
    s.key("enter");
    s.h.cx.update(|_, cx| {
        let v = view.read(cx);
        assert_eq!(v.tools().diff_tool_choice(), Some(&ToolChoice::Command("difft".into())), "a failed save doesn't look saved");
        assert_eq!(v.tools().status(), &SaveStatus::Failed("Couldn't save config.yaml: disk full".into()));
    });
}

#[gpui::test]
fn other_command_takes_a_typed_command_line(cx: &mut TestAppContext) {
    use shelbi_state::ToolChoice;
    let mut s = Settings::open(cx);
    s.open_settings();
    let cfg = shelbi_state::UserConfig { editor: Some(ToolChoice::Command("code --wait".into())), ..Default::default() };
    let view = tools_page(&mut s, cfg);
    // A custom command shows as the setting, and Other command… starts from it.
    assert_eq!(
        s.h.cx.update(|_, cx| view.read(cx).tools().picker(ToolSetting::Editor).current_label()),
        "Visual Studio Code"
    );
    open_picker(&mut s, &view, ToolSetting::Editor);
    s.key("down");
    s.key("down");
    s.key("enter");
    assert!(s.drawn("settings-editor-command"), "the field opens under the picker");
    let typed = s.h.cx.update(|_, cx| view.read(cx).tools().draft().map(|d| d.text()));
    assert_eq!(typed.as_deref(), Some("code --wait"));

    // Escape cancels, keeping the setting.
    s.key("escape");
    assert!(!s.drawn("settings-editor-command"));
    assert_eq!(saved(&mut s, &view).editor, Some(ToolChoice::Command("code --wait".into())), "nothing written");

    // Typed and committed with Return, it's saved as a command.
    s.update(|_, window, cx| view.update(cx, |v, cx| v.begin_command(ToolSetting::DiffTool, window, cx)));
    s.settle();
    assert!(s.drawn("settings-diff-tool-command"));
    s.h.cx.simulate_input("ksdiff --wait");
    s.key("enter");
    assert!(!s.drawn("settings-diff-tool-command"));
    assert_eq!(saved(&mut s, &view).diff_tool, Some(ToolChoice::Command("ksdiff --wait".into())));
}

#[gpui::test]
fn browse_saves_an_app_and_refuses_what_isnt_a_tool(cx: &mut TestAppContext) {
    use shelbi_state::ToolChoice;
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = tools_page(&mut s, shelbi_state::UserConfig::default());
    let dir = std::env::temp_dir().join(format!("shelbi-browse-{}", std::process::id()));
    let app = dir.join("Nova.app");
    std::fs::create_dir_all(app.join("Contents")).unwrap();
    std::fs::write(app.join("Contents/Info.plist"), "<plist/>").unwrap();

    s.update(|_, _, cx| view.update(cx, |v, cx| v.browse_picked(ToolSetting::Editor, &app, cx)));
    assert_eq!(saved(&mut s, &view).editor, Some(ToolChoice::app(&app)));
    assert_eq!(
        s.h.cx.update(|_, cx| view.read(cx).tools().picker(ToolSetting::Editor).current_label()),
        "Nova"
    );

    let missing = dir.join("Gone.app");
    s.update(|_, _, cx| view.update(cx, |v, cx| v.browse_picked(ToolSetting::Editor, &missing, cx)));
    s.h.cx.update(|_, cx| {
        let v = view.read(cx);
        assert!(matches!(v.save_status(), SaveStatus::Failed(e) if e.contains("doesn't exist")));
        assert_eq!(v.tools().editor_choice(), Some(&ToolChoice::app(&app)), "the setting stays");
    });
    std::fs::remove_dir_all(&dir).ok();
}

/// The Terminal page's view, with `config.yaml` "read" as `cfg`.
fn terminal_page(s: &mut Settings, cfg: shelbi_state::UserConfig) -> Entity<SettingsView> {
    s.key(&crate::keys::test_keys::row_spec("ctrl-4"));
    let view = s.read(|w, _| match &w.route {
        Route::Settings(view) => view.clone(),
        _ => panic!("settings is open"),
    });
    s.update(|_, window, cx| view.update(cx, |v, cx| v.load_config(cfg, window, cx)));
    s.settle();
    view
}

fn live_ansi(s: &mut Settings) -> crate::elements::terminal::colors::AnsiOverrides {
    s.h.cx.update(|_, cx| TerminalSettings::current(cx).ansi)
}

#[gpui::test]
fn the_terminal_page_edits_colors_live_saves_them_and_resets(cx: &mut TestAppContext) {
    use shelbi_term::render::Rgb;
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = terminal_page(&mut s, shelbi_state::UserConfig::default());
    for selector in [
        "settings-ansi-black-regular",
        "settings-ansi-white-bold",
        "settings-ansi-reset",
        "settings-terminal-preview",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert_eq!(s.drawn("settings-option-button"), crate::keys::MAC, "the Option key setting is macOS's");
    let default_red = s.read(|_, cx| cx.global::<crate::theme::Theme>().terminal.ansi[1]);
    let text = |s: &mut Settings, slot| s.read(|_, cx| view.read(cx).color_text(slot, cx));
    assert_eq!(text(&mut s, 1), crate::elements::terminal::colors::hex(default_red));
    assert!(!s.read(|_, cx| view.read(cx).can_reset()), "nothing to reset");

    // A color applies to every terminal at once and is saved, as the table
    // writes it.
    s.update(|_, window, cx| view.update(cx, |v, cx| v.type_color(1, "123abc", window, cx)));
    assert_eq!(live_ansi(&mut s)[1], Some(Rgb::hex(0x123abc)));
    assert_eq!(text(&mut s, 1), "#123ABC");
    let saved = s.read(|_, cx| view.read(cx).saved().desktop.terminal_colors.clone());
    assert_eq!(saved.red.regular.as_deref(), Some("#123ABC"));
    assert!(s.read(|_, cx| view.read(cx).can_reset()));
    // The preview pane draws with it.
    let preview = s.read(|_, cx| view.read(cx).preview());
    assert_eq!(s.read(|_, cx| preview.read(cx).settings.ansi[1]), Some(Rgb::hex(0x123abc)));

    // Text that isn't a color marks the field and changes nothing.
    s.update(|_, window, cx| view.update(cx, |v, cx| v.type_color(9, "#12345", window, cx)));
    s.settle();
    assert!(s.drawn("settings-ansi-invalid"));
    assert_eq!(text(&mut s, 9), "#12345", "the text stays for the user to fix");
    assert_eq!(live_ansi(&mut s)[9], None);
    let saved_after = s.read(|_, cx| view.read(cx).saved().desktop.terminal_colors.clone());
    assert_eq!(saved_after, saved, "not saved");

    // The theme's own color isn't the user's: nothing is written for it.
    let default_green = s.read(|_, cx| cx.global::<crate::theme::Theme>().terminal.ansi[2]);
    let hex = crate::elements::terminal::colors::hex(default_green).to_lowercase();
    s.update(|_, window, cx| view.update(cx, |v, cx| v.type_color(2, &hex, window, cx)));
    assert_eq!(live_ansi(&mut s)[2], None);
    let saved = s.read(|_, cx| view.read(cx).saved().desktop.terminal_colors.clone());
    assert!(saved.green.is_empty());

    // Reset puts every color back and clears the mark.
    s.click("settings-ansi-reset");
    assert_eq!(live_ansi(&mut s), [None; 16]);
    assert!(s.read(|_, cx| view.read(cx).saved().desktop.terminal_colors.is_empty()));
    assert_eq!(text(&mut s, 1), crate::elements::terminal::colors::hex(default_red));
    assert!(!s.drawn("settings-ansi-invalid"));
    assert!(!s.read(|_, cx| view.read(cx).can_reset()));
}

/// dt-terminal-scrollbar-overlay: Show scrollbar shows the saved choice,
/// and a pick applies to every terminal at once and is saved (Automatic,
/// the default, isn't written). The preview's scrollbar overlays its inset.
#[gpui::test]
fn the_terminal_page_picks_when_the_scrollbar_shows(cx: &mut TestAppContext) {
    use shelbi_state::TerminalScrollbar;
    let mut s = Settings::open(cx);
    s.open_settings();
    let mut cfg = shelbi_state::UserConfig::default();
    cfg.desktop.terminal_scrollbar = Some(TerminalScrollbar::Always);
    let view = terminal_page(&mut s, cfg);
    for selector in ["settings-scrollbar-Automatic", "settings-scrollbar-When scrolling", "settings-scrollbar-Always"] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert_eq!(s.read(|_, cx| view.read(cx).scrollbar()), TerminalScrollbar::Always);
    let live = |s: &mut Settings| s.h.cx.update(|_, cx| TerminalSettings::current(cx).scrollbar);
    let saved = |s: &mut Settings| s.read(|_, cx| view.read(cx).saved().desktop.terminal_scrollbar);

    s.click("settings-scrollbar-When scrolling");
    assert_eq!(live(&mut s), TerminalScrollbar::Scrolling, "every terminal follows at once");
    assert_eq!(saved(&mut s), Some(TerminalScrollbar::Scrolling));
    let preview = s.read(|_, cx| view.read(cx).preview());
    assert_eq!(s.read(|_, cx| preview.read(cx).settings.scrollbar), TerminalScrollbar::Scrolling);

    s.click("settings-scrollbar-Automatic");
    assert_eq!(live(&mut s), TerminalScrollbar::Auto);
    assert_eq!(saved(&mut s), None, "the default isn't written");

    // Changed elsewhere (another window's Settings): the control follows.
    s.h.cx.update(|_, cx| {
        TerminalSettings::set(TerminalSettings { scrollbar: TerminalScrollbar::Always, ..TerminalSettings::current(cx) }, cx)
    });
    s.settle();
    assert_eq!(s.read(|_, cx| view.read(cx).scrollbar()), TerminalScrollbar::Always);

    let inset = crate::views::settings::PREVIEW_INSET;
    assert_eq!(
        s.read(|_, cx| preview.read(cx).scrollbar_padding()),
        crate::elements::terminal::scrollbar::Padding { top: inset, right: inset, bottom: inset }
    );
}

/// terminal-settings-two-column: in a 1440pt window, Terminal's sections
/// (Font, Behavior, Colors) sit in a column with the preview beside them.
/// terminal-settings-header-left: the header (and its ⋯ menu) sits over the
/// sections' column only, and the untitled preview runs from the header's
/// top to 40 above the main area's foot, holding still while the sections
/// scroll. The size field shows the number, its unit drawn inside the field.
#[gpui::test]
fn the_terminal_page_sets_its_preview_beside_font_behavior_and_colors(cx: &mut TestAppContext) {
    use crate::views::settings_ui as ui;
    let mut s = Settings::open(cx);
    s.h.cx.simulate_resize(gpui::size(px(1440.0), px(900.0)));
    s.settle();
    s.open_settings();
    let view = terminal_page(&mut s, shelbi_state::UserConfig::default());
    for selector in ["settings-terminal-title", "settings-terminal-menu"] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert!(!s.drawn("settings-terminal-pinned"), "nothing is pinned over the sections");
    let preview = s.bounds("settings-terminal-preview").expect("the preview draws");
    let aside = s.bounds("settings-terminal-aside").expect("the aside column");
    assert!(!s.drawn("settings-terminal-aside-title"), "the preview is untitled");
    let column = s.bounds("settings-terminal-column").unwrap();
    let header = s.bounds("settings-terminal-header").unwrap();
    let font = s.bounds("settings-terminal-font").unwrap();
    let colors = s.bounds("settings-terminal-colors").unwrap();
    let main = s.bounds("settings-terminal").unwrap();
    let menu = s.bounds("settings-terminal-menu").unwrap();

    // The header sits over the sections' column only, its ⋯ menu at that
    // column's right edge.
    assert_eq!(header.size.width, column.size.width);
    assert_eq!((column.origin.x, column.size.width), (font.origin.x, font.size.width));
    assert_eq!(menu.origin.x + menu.size.width, font.origin.x + font.size.width);
    assert!(header.origin.y < font.origin.y);
    // Side by side: the sections left, the aside right, 40 apart.
    let gap = aside.origin.x - (font.origin.x + font.size.width);
    assert_eq!(gap, px(ui::ASIDE_GAP));
    assert_eq!(colors.size.width, font.size.width, "Colors in the sections' column");
    assert!(font.size.width >= px(ui::SECTIONS_MIN_W) && aside.size.width >= px(ui::ASIDE_MIN_W));
    let expected = ui::aside_width(f32::from(main.size.width)).expect("a 1440pt window has two columns");
    assert_eq!(aside.size.width, px(expected));
    // The preview starts level with the header's top and fills the column
    // to 40 above the main area's foot.
    assert_eq!(preview.origin.y, header.origin.y);
    assert_eq!(aside.origin.y, header.origin.y);
    assert_eq!(header.origin.y, main.origin.y + px(ui::PAGE_PAD_TOP));
    assert_eq!(preview.origin.x, aside.origin.x);
    assert_eq!(preview.size.width, aside.size.width);
    assert_eq!(
        preview.origin.y + preview.size.height,
        main.origin.y + main.size.height - px(ui::ASIDE_PAD_BOTTOM)
    );
    assert!(preview.size.height > px(crate::views::settings::TERMINAL_PREVIEW_H));
    let y = |s: &mut Settings, selector| s.bounds(selector).unwrap_or_else(|| panic!("{selector}")).origin.y;
    let (behavior, colors_y) = (y(&mut s, "settings-terminal-behavior"), y(&mut s, "settings-terminal-colors"));
    assert!(font.origin.y < behavior && behavior < colors_y, "Font, Behavior, Colors");
    assert!(s.drawn("settings-ansi-black-regular") && s.drawn("settings-colors-row-black"));
    assert_eq!(s.read(|_, cx| view.read(cx).font_size_text(cx)), "14", "the unit is drawn inside the field");

    // Scrolled to the end, the preview hasn't moved.
    s.update(|_, _, cx| view.update(cx, |v, cx| v.scroll_terminal_to_end(cx)));
    s.settle();
    assert_eq!(s.bounds("settings-terminal-preview"), Some(preview));
    assert_eq!(s.bounds("settings-terminal-column"), Some(column), "the header stays");
    assert!(y(&mut s, "settings-terminal-font") < font.origin.y, "the sections scrolled");

    // The ⋯ menu opens under its button, right-aligned to it, clear of the
    // preview.
    s.click("settings-terminal-menu");
    let panel = s.bounds("settings-terminal-menu-panel").expect("the menu opens");
    assert_eq!(panel.origin.x + panel.size.width, menu.origin.x + menu.size.width);
    assert!(panel.origin.y > menu.origin.y + menu.size.height);
    assert!(s.drawn("settings-terminal-open-file"));
}

/// settings-redesign c06's one column, in a window too narrow for two: the
/// preview sits under the header, 240 tall, untitled and full width, and
/// stays there while the sections (Font, Behavior, Colors) scroll under it.
/// Widening the window puts it beside them.
#[gpui::test]
fn a_narrow_window_holds_the_terminal_preview_over_font_behavior_and_colors(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.narrow();
    s.open_settings();
    let view = terminal_page(&mut s, shelbi_state::UserConfig::default());
    assert!(!s.drawn("settings-terminal-aside") && !s.drawn("settings-terminal-aside-title"));
    let preview = s.bounds("settings-terminal-preview").expect("the preview draws");
    assert_eq!(preview.size.height, gpui::px(crate::views::settings::TERMINAL_PREVIEW_H));
    let column = s.bounds("settings-terminal-column").unwrap();
    assert_eq!(preview.size.width, column.size.width, "full width");
    let pinned = s.bounds("settings-terminal-pinned").expect("pinned under the header");
    assert_eq!(pinned, preview);
    let y = |s: &mut Settings, selector| s.bounds(selector).unwrap_or_else(|| panic!("{selector}")).origin.y;
    let (font, behavior, colors) = (
        y(&mut s, "settings-terminal-font"),
        y(&mut s, "settings-terminal-behavior"),
        y(&mut s, "settings-terminal-colors"),
    );
    assert!(preview.origin.y < font && font < behavior && behavior < colors, "preview, then Font, Behavior, Colors");
    let font_w = s.bounds("settings-terminal-font").unwrap().size.width;
    assert_eq!(font_w, column.size.width, "the sections take the column");

    // Scrolled to the end, the preview hasn't moved.
    s.update(|_, _, cx| view.update(cx, |v, cx| v.scroll_terminal_to_end(cx)));
    s.settle();
    assert_eq!(s.bounds("settings-terminal-preview").map(|b| b.origin.y), Some(preview.origin.y));
    assert!(y(&mut s, "settings-terminal-font") < font, "the sections scrolled");

    // A wide window: beside them.
    s.h.cx.simulate_resize(gpui::size(px(1440.0), px(900.0)));
    s.settle();
    assert!(s.drawn("settings-terminal-aside") && !s.drawn("settings-terminal-pinned"));
    let (preview, font) = (s.bounds("settings-terminal-preview").unwrap(), s.bounds("settings-terminal-font").unwrap());
    assert!(preview.origin.x > font.origin.x + font.size.width, "the preview right of the sections");
}

/// The Option key is a Select (macOS only): a pick applies and is saved.
#[gpui::test]
fn the_terminal_page_picks_the_option_key_from_its_select(cx: &mut TestAppContext) {
    if !crate::keys::MAC {
        return;
    }
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = terminal_page(&mut s, shelbi_state::UserConfig::default());
    s.click("settings-option-button");
    s.key("down");
    s.key("enter");
    let saved = s.read(|_, cx| view.read(cx).saved().desktop.option_as_meta);
    assert_eq!(saved, Some(shelbi_state::OptionAsMeta::Both), "Acts as Meta");
    assert_eq!(
        s.h.cx.update(|_, cx| TerminalSettings::current(cx).option_as_meta),
        shelbi_state::OptionAsMeta::Both,
        "every terminal follows at once"
    );
}

#[gpui::test]
fn the_terminal_page_shows_saved_colors(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    let mut cfg = shelbi_state::UserConfig::default();
    cfg.desktop.terminal_colors.set(4, Some("#5893d6".into()));
    cfg.desktop.terminal_colors.set(12, Some("blue".into()));
    let view = terminal_page(&mut s, cfg);
    let text = |s: &mut Settings, slot| s.read(|_, cx| view.read(cx).color_text(slot, cx));
    assert_eq!(text(&mut s, 4), "#5893D6");
    let default = s.read(|_, cx| cx.global::<crate::theme::Theme>().terminal.ansi[12]);
    assert_eq!(text(&mut s, 12), crate::elements::terminal::colors::hex(default), "a bad value is ignored");
    assert!(s.read(|_, cx| view.read(cx).can_reset()));
}

#[gpui::test]
fn the_preview_draws_the_frame_s_session_with_no_session_behind_it(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    // One column: the preview pinned 240 tall over the sections.
    s.narrow();
    s.open_settings();
    let view = terminal_page(&mut s, shelbi_state::UserConfig::default());
    s.settle();
    let preview = s.read(|_, cx| view.read(cx).preview());
    let text = s.read(|_, cx| preview.read(cx).terminal_text());
    let rows: Vec<&str> = text.lines().collect();
    assert!(rows[0].ends_with("Claude Code"), "{text}");
    assert!(text.contains("● Update(crates/shelbi-state/src/keymap/actions.rs)"), "{text}");
    // 240pt tall: the session's top (its colored diff), not the prompt.
    assert!(text.contains("187 + GlobalAction::OpenPalette"), "{text}");
    assert!(!text.contains("? for shortcuts"), "no prompt block: {text}");
    // Keys go nowhere: the screen doesn't change.
    let focus = s.read(|_, cx| gpui::Focusable::focus_handle(preview.read(cx), cx));
    s.update(|_, window, cx| window.focus(&focus, cx));
    s.key("x");
    assert_eq!(s.read(|_, cx| preview.read(cx).terminal_text()), text);
}

/// Beside the sections the preview is the main area's height: the session
/// from its banner, on the grid's first row, to its prompt block at the
/// grid's foot. Opened wide, the grid's first size is the column's (the
/// page draws nothing until it knows its width, so the terminal is never
/// sized for the one-column box first); grown from one column to two, it's
/// drawn again at the new size once the resize settles.
#[gpui::test]
fn the_preview_beside_the_sections_draws_the_session_down_to_its_prompt(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.h.cx.simulate_resize(gpui::size(px(1440.0), px(900.0)));
    s.settle();
    s.open_settings();
    let view = terminal_page(&mut s, shelbi_state::UserConfig::default());
    s.settle();
    let preview = s.read(|_, cx| view.read(cx).preview());
    let full_session = |s: &mut Settings| {
        assert!(s.drawn("settings-terminal-aside"));
        let text = s.read(|_, cx| preview.read(cx).terminal_text());
        let rows: Vec<String> = text.lines().map(str::to_string).collect();
        assert!(rows.len() > 20, "the column's height: {}", rows.len());
        assert!(rows[0].ends_with("Claude Code"), "the banner on the first row: {text}");
        assert_eq!(rows.last().map(String::as_str), Some("? for shortcuts"), "the prompt at the foot: {text}");
    };
    full_session(&mut s);

    s.narrow();
    s.h.cx.executor().advance_clock(Duration::from_millis(200));
    s.settle();
    assert!(s.drawn("settings-terminal-pinned"));
    let text = s.read(|_, cx| preview.read(cx).terminal_text());
    assert!(!text.contains("? for shortcuts"), "240 tall: the session's top: {text}");

    s.h.cx.simulate_resize(gpui::size(px(1440.0), px(900.0)));
    s.settle();
    s.h.cx.executor().advance_clock(Duration::from_millis(200));
    s.settle();
    full_session(&mut s);
}

// --- the Keybindings page (`dt-settings-keybindings-editor`) ----------------

impl Settings {
    /// Settings open on its Keybindings page.
    fn open_keybindings(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.key(&crate::keys::test_keys::row_spec("ctrl-3"));
        s
    }

    /// Read the Keybindings page.
    fn page_read<R>(&self, f: impl FnOnce(&crate::views::keybindings::KeybindingsPage) -> R) -> R {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => f(view.read(cx).keybindings().read(cx)),
            _ => panic!("Settings is shown"),
        })
    }

    /// The window's binding for `chord` in global.
    fn global(&self, chord: &str) -> Option<GlobalAction> {
        let chord = shelbi_state::keymap::KeyChord::parse(chord).unwrap();
        self.read(|w, _| w.keymaps.global.dispatch(chord))
    }
}

#[gpui::test]
fn the_keybindings_page_lists_every_context(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    for selector in [
        "settings-keybindings-menu",
        "keybindings-search",
        "keybindings-context",
        "keybindings-reset-all",
        "keybindings-group-global",
        "keybindings-group-sidebar",
        "keybindings-group-kanban",
        "keybindings-group-popover",
        "keybindings-group-activity",
        "keybindings-group-palette",
        "keybinding-global-open_palette-key-0",
        "keybinding-sidebar-nav_up-key-1",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    // The ↑ keycap leads (the frame's order), K follows.
    let up = s.bounds("keybinding-sidebar-nav_up-key-1").unwrap();
    let k = s.bounds("keybinding-sidebar-nav_up-key-0").unwrap();
    assert!(up.origin.x < k.origin.x);
    // The keycaps, and the hover actions after them, sit inside the row.
    let row = s.bounds("keybinding-sidebar-row-nav_up").unwrap();
    assert!(k.right() <= row.right());
}

#[gpui::test]
fn a_rebind_takes_effect_in_the_window_at_once(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    assert_eq!(s.global("ctrl-p"), Some(GlobalAction::OpenPalette));
    s.click("keybinding-global-open_palette-key-0");
    assert!(s.page_read(|p| p.state().capture().is_some()));
    assert!(s.drawn("keybinding-global-open_palette-key-0"), "the keycap waits");

    // ⌘K is the window's palette chord now, ⌃P no longer.
    s.key("cmd-k");
    assert!(s.page_read(|p| p.state().capture().is_none()));
    assert_eq!(s.global("super-k"), Some(GlobalAction::OpenPalette));
    assert_eq!(s.global("ctrl-p"), None);
    assert!(s.page_read(|p| p.state().any_customized()), "Reset all is on");

    // Reset all puts ⌃P back.
    s.click("keybindings-reset-all");
    assert_eq!(s.global("ctrl-p"), Some(GlobalAction::OpenPalette));
    assert_eq!(s.global("super-k"), None);
}

#[gpui::test]
fn a_capture_takes_the_windows_own_chords_and_esc_only_cancels(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    // Esc ends the capture without leaving Settings.
    s.click("keybinding-sidebar-nav_up-key-0");
    s.key("escape");
    assert_eq!(s.page(), Some(SettingsPage::Keybindings));
    assert!(s.page_read(|p| p.state().capture().is_none()));

    // ⌃1, the General page's chord, is the capture's while it is open.
    s.click("keybinding-sidebar-nav_up-key-0");
    s.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    assert_eq!(s.page(), Some(SettingsPage::Keybindings));
    let nav_up = shelbi_state::keymap::Action::Sidebar(SidebarAction::NavUp);
    let chords: Vec<String> = s.page_read(|p| p.state().chords(nav_up).iter().map(|c| c.canonical()).collect());
    assert_eq!(chords, [crate::keys::test_keys::row_spec("ctrl-1").as_str(), "up"]);
    // Closed again, ⌃1 is the user's now (a bound row chord stays theirs);
    // an unbound one is a page chord once more.
    s.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    assert_eq!(s.page(), Some(SettingsPage::Keybindings), "⌃1 is Move up's now");
    s.key(&crate::keys::test_keys::row_spec("ctrl-4"));
    assert_eq!(s.page(), Some(SettingsPage::Terminal));

    // A capture left open by a click on another page's row ends with it.
    s.key(&crate::keys::test_keys::row_spec("ctrl-3"));
    s.click("keybinding-sidebar-nav_up-key-0");
    s.click("settings-nav-terminal");
    assert!(s.page_read(|p| p.state().capture().is_none()));
    s.key(&crate::keys::test_keys::row_spec("ctrl-3"));
    assert_eq!(s.page(), Some(SettingsPage::Keybindings), "⌃3 reaches the window");
}

#[gpui::test]
fn a_conflict_shows_on_its_row_until_confirmed(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    s.click("keybinding-sidebar-nav_up-key-0");
    s.key("r");
    assert!(s.drawn("keybindings-conflict"));
    s.key("r");
    assert!(!s.drawn("keybindings-conflict"));
    let refresh = shelbi_state::keymap::Action::Sidebar(SidebarAction::Refresh);
    assert!(s.page_read(|p| p.state().chords(refresh).is_empty()), "moved off Refresh");
    // The window's sidebar has it too.
    let r = shelbi_state::keymap::KeyChord::parse("r").unwrap();
    assert_eq!(s.read(|w, _| w.keymaps.sidebar.dispatch(r)), Some(SidebarAction::NavUp));
}

#[gpui::test]
fn the_search_and_the_context_picker_narrow_the_list(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    s.click("keybindings-search");
    for key in ["c", "o", "l", "u", "m", "n"] {
        s.key(key);
    }
    assert_eq!(s.page(), Some(SettingsPage::Keybindings), "typing stays in the field");
    assert!(s.drawn("keybinding-kanban-row-nav_left"));
    assert!(!s.drawn("keybinding-sidebar-row-nav_up") && !s.drawn("keybindings-group-global"));
    // Esc clears the search, then hands the keys back to the sidebar.
    s.key("escape");
    assert!(s.drawn("keybinding-sidebar-row-nav_up"));
    s.key("escape");
    assert!(s.page_focused());
    assert_eq!(s.page(), Some(SettingsPage::Keybindings));

    s.click("keybindings-context");
    assert!(s.page_read(|p| p.picker_open()));
    // Activity, after All contexts and five contexts before it.
    s.click("keybindings-context-option-5");
    assert!(!s.page_read(|p| p.picker_open()));
    assert!(s.drawn("keybindings-group-activity"));
    assert!(!s.drawn("keybindings-group-global") && !s.drawn("keybindings-group-sidebar"));
}

#[gpui::test]
fn the_search_clear_button_shows_with_a_query_and_clears_it(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    let search_focused = |s: &mut Settings| {
        let window = s.h.window.clone();
        s.h.cx.update(|win, cx| match &window.read(cx).route {
            Route::Settings(view) => view.read(cx).keybindings().read(cx).search_focused(win, cx),
            _ => panic!("Settings is shown"),
        })
    };
    assert!(!s.drawn("keybindings-search-clear"), "hidden while the box is empty");
    s.click("keybindings-search");
    assert!(search_focused(&mut s));
    assert!(!s.drawn("keybindings-search-clear"), "focus alone doesn't show it");
    for key in ["c", "o", "l"] {
        s.key(key);
    }
    assert!(s.drawn("keybindings-search-clear"), "shown with a query");
    assert!(!s.drawn("keybinding-sidebar-row-nav_up"));
    // The text area ends before the button, inside the box.
    let field = s.bounds("keybindings-search-field").unwrap();
    let clear = s.bounds("keybindings-search-clear").unwrap();
    let bx = s.bounds("keybindings-search").unwrap();
    assert!(field.right() <= clear.left(), "{field:?} runs under {clear:?}");
    assert!(clear.right() <= bx.right() && clear.top() >= bx.top() && clear.bottom() <= bx.bottom());

    s.click("keybindings-search-clear");
    assert!(s.page_read(|p| p.state().query.is_empty()));
    assert!(s.drawn("keybinding-sidebar-row-nav_up"), "every row is back");
    assert!(!s.drawn("keybindings-search-clear"), "hidden again");
    assert!(search_focused(&mut s), "the keyboard stays in the field");
    assert_eq!(s.page(), Some(SettingsPage::Keybindings));
    s.key("k");
    assert_eq!(s.page_read(|p| p.state().query.clone()), "k", "ready for the next search");
}

/// The General page's view, with `config.yaml` "read" as `cfg`.
fn general_page(s: &mut Settings, cfg: shelbi_state::UserConfig) -> Entity<SettingsView> {
    s.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    let view = s.read(|w, _| match &w.route {
        Route::Settings(view) => view.clone(),
        _ => panic!("settings is open"),
    });
    s.update(|_, window, cx| view.update(cx, |v, cx| v.load_config(cfg, window, cx)));
    s.settle();
    view
}

fn look(s: &mut Settings) -> crate::theme::window::Translucency {
    s.h.cx.update(|_, cx| crate::theme::window::WindowLook::current(cx).effective())
}

fn theme_opacity(s: &mut Settings) -> f32 {
    s.h.cx.update(|_, cx| cx.global::<Theme>().opacity())
}

fn window_applied(s: &mut Settings) -> crate::theme::window::Translucency {
    s.h.cx.update(|window, _| crate::theme::window::applied(window.window_handle().window_id()))
}

/// Display (Contrast, Window transparency, Background blur) heads
/// Appearance, above Theme; General no longer draws it.
#[gpui::test]
fn display_heads_appearance_and_general_has_none_of_it(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    general_page(&mut s, shelbi_state::UserConfig::default());
    for selector in ["settings-appearance-display", "settings-contrast", "settings-window-opacity", "settings-window-blur"]
    {
        assert!(!s.drawn(selector), "{selector} isn't on General");
    }
    appearance_page(&mut s, shelbi_state::UserConfig::default());
    let top = |s: &mut Settings, selector| s.bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).top();
    let display = s.bounds("settings-appearance-display").expect("Display is drawn");
    assert!(display.bottom() <= top(&mut s, "settings-appearance-theme"), "Display sits above Theme");
    let rows = ["settings-appearance-contrast", "settings-appearance-opacity", "settings-appearance-blur"]
        .map(|selector| top(&mut s, selector));
    assert!(rows[0] < rows[1] && rows[1] < rows[2], "Contrast, Window transparency, Background blur: {rows:?}");
}

#[gpui::test]
fn the_sliders_apply_to_the_window_as_they_move_and_save(cx: &mut TestAppContext) {
    use crate::theme::window::Translucency;
    let mut s = Settings::open(cx);
    s.open_settings();
    // Nothing set: opaque and clear, the app as it was.
    assert_eq!(look(&mut s), Translucency::default());
    assert_eq!(theme_opacity(&mut s), 1.0);
    let mut cfg = shelbi_state::UserConfig::default();
    (cfg.desktop.window_opacity, cfg.desktop.window_blur) = (Some(85), Some(20));
    let view = appearance_page(&mut s, cfg);
    for selector in ["settings-window-opacity", "settings-window-blur"] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert!(!s.drawn("settings-reduce-transparency"));
    let (opacity, blur) = s.read(|_, cx| (view.read(cx).opacity_slider(), view.read(cx).blur_slider()));
    let value = |s: &mut Settings, e: &Entity<Slider>| s.read(|_, cx| e.read(cx).value());
    assert_eq!((value(&mut s, &opacity), value(&mut s, &blur)), (85, 20), "the saved values");
    assert_eq!(look(&mut s), Translucency { opacity: 85, blur: 20 });
    assert_eq!(theme_opacity(&mut s), 0.85, "the surfaces carry it");
    assert_eq!(window_applied(&mut s), Translucency { opacity: 85, blur: 20 }, "the open window has it");

    // The keys: a click focuses it (and lands it under the pointer, the
    // track's middle), → steps it, ⇧→ steps further, Home / End go to the
    // ends; each applies at once and is saved.
    s.click("settings-window-opacity");
    assert_eq!(value(&mut s, &opacity), 65);
    let saved = |s: &mut Settings| s.read(|_, cx| view.read(cx).saved().desktop.clone());
    assert_eq!(saved(&mut s).window_opacity, Some(65), "letting go saves it");
    s.key("right");
    assert_eq!((value(&mut s, &opacity), theme_opacity(&mut s)), (66, 0.66));
    s.key("shift-right");
    assert_eq!(value(&mut s, &opacity), 76);
    s.key("left");
    assert_eq!(value(&mut s, &opacity), 75);
    assert_eq!(saved(&mut s).window_opacity, Some(75));
    assert_eq!(window_applied(&mut s).opacity, 75);
    s.key("home");
    assert_eq!(value(&mut s, &opacity), 30, "the floor");
    s.key("left");
    assert_eq!(value(&mut s, &opacity), 30, "stays at the floor");
    s.key("end");
    assert_eq!((value(&mut s, &opacity), theme_opacity(&mut s)), (100, 1.0));
    let desktop = saved(&mut s);
    assert_eq!((desktop.window_opacity, desktop.window_blur), (None, Some(20)), "100% isn't written");
    assert_eq!(window_applied(&mut s), Translucency { opacity: 100, blur: 20 });

    s.click("settings-window-blur");
    s.key("shift-left");
    assert_eq!(value(&mut s, &blur), 20, "the middle of 0 to 50, then 5 down");
    s.key("home");
    assert_eq!(saved(&mut s).window_blur, None, "0 isn't written");
    assert!(saved(&mut s).is_empty(), "back to the defaults");

    // A theme switch keeps the window's opacity.
    s.click("settings-window-opacity");
    s.key("home");
    s.click("settings-theme-Light");
    assert_eq!(theme_opacity(&mut s), 0.3);
    assert!(!s.read(|_, cx| cx.global::<Theme>().is_dark()));
}

fn theme_contrast(s: &mut Settings) -> u8 {
    s.h.cx.update(|_, cx| cx.global::<Theme>().contrast())
}

#[gpui::test]
fn the_contrast_slider_restyles_the_windows_as_it_moves_and_saves(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    assert_eq!(theme_contrast(&mut s), 0, "unset is the palette as designed");
    let standard = s.read(|_, cx| *cx.global::<Theme>());
    let mut cfg = shelbi_state::UserConfig::default();
    (cfg.desktop.contrast, cfg.desktop.window_opacity) = (Some(40), Some(90));
    let view = appearance_page(&mut s, cfg);
    assert!(s.drawn("settings-contrast"));
    let slider = s.read(|_, cx| view.read(cx).contrast_slider());
    let value = |s: &mut Settings| s.read(|_, cx| slider.read(cx).value());
    assert_eq!((value(&mut s), theme_contrast(&mut s)), (40, 40), "restored from config.yaml");
    let theme = s.read(|_, cx| *cx.global::<Theme>());
    assert!(theme.canvas.l < standard.canvas.l, "darker surfaces");
    assert_eq!((theme.canvas.a, theme.opacity()), (0.9, 0.9), "and still translucent");
    assert_eq!(theme.terminal, standard.terminal, "the terminals keep their colors");
    // Reduce Transparency makes the window opaque and keeps the contrast.
    s.update(|_, _, cx| crate::theme::window::set_reduce_transparency(true, cx));
    s.settle();
    assert_eq!((theme_opacity(&mut s), theme_contrast(&mut s)), (1.0, 40));
    s.update(|_, _, cx| crate::theme::window::set_reduce_transparency(false, cx));
    s.settle();
    assert_eq!((theme_opacity(&mut s), theme_contrast(&mut s)), (0.9, 40));

    // Each key applies at once; letting go saves.
    let saved = |s: &mut Settings| s.read(|_, cx| view.read(cx).saved().desktop.contrast);
    s.click("settings-contrast");
    assert_eq!(value(&mut s), 50, "the track's middle");
    assert_eq!((theme_contrast(&mut s), saved(&mut s)), (50, Some(50)));
    s.key("shift-right");
    assert_eq!((theme_contrast(&mut s), saved(&mut s)), (60, Some(60)));
    s.key("end");
    assert_eq!((theme_contrast(&mut s), saved(&mut s)), (100, Some(100)));
    // A theme switch keeps the contrast.
    s.click("settings-theme-Light");
    assert_eq!(theme_contrast(&mut s), 100);
    s.click("settings-contrast");
    s.key("home");
    assert_eq!((theme_contrast(&mut s), saved(&mut s)), (0, None), "0 isn't written");

    // Moved elsewhere (another window's settings): the slider follows.
    s.update(|_, _, cx| crate::theme::set_contrast(30, cx));
    s.settle();
    assert_eq!(value(&mut s), 30);
}

#[gpui::test]
fn a_sliders_track_sits_right_in_its_row_and_the_thumb_overhangs_at_the_ends(cx: &mut TestAppContext) {
    use crate::elements::controls::THUMB;
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = appearance_page(&mut s, shelbi_state::UserConfig::default());
    let slider = s.read(|_, cx| view.read(cx).contrast_slider());
    let value = |s: &mut Settings| s.read(|_, cx| slider.read(cx).value());
    let saved = |s: &mut Settings| s.read(|_, cx| view.read(cx).saved().desktop.contrast);
    // The control sits right in its row: a 200pt track, then 12 and the
    // 48pt readout, 16 in from the row's edge. The other sliders line up.
    s.reveal("settings-appearance-contrast");
    let row = s.bounds("settings-appearance-contrast").expect("the row is drawn");
    let track = s.bounds("settings-contrast").expect("the slider is drawn");
    assert_eq!(track.size.width, px(200.0));
    assert_eq!(track.right() + px(12.0 + 48.0 + 16.0), row.right());
    for selector in ["settings-window-opacity", "settings-window-blur"] {
        assert_eq!(s.bounds(selector).map(|b| (b.left(), b.size.width)), Some((track.left(), track.size.width)));
    }
    let y = track.center().y;
    let thumb = |s: &mut Settings| s.bounds("settings-contrast-thumb").expect("the thumb is drawn");

    // At the ends the thumb is centered on the track's, half of it past
    // (its fill, which the selector marks, sits inside a 1pt edge).
    let past = px(THUMB / 2.0 - 1.0);
    s.click("settings-contrast");
    s.key("home");
    assert_eq!(value(&mut s), 0);
    assert_eq!((thumb(&mut s).center().x, thumb(&mut s).left()), (track.left(), track.left() - past));
    s.key("end");
    assert_eq!(value(&mut s), 100);
    assert_eq!((thumb(&mut s).center().x, thumb(&mut s).right()), (track.right(), track.right() + past));

    // Its overhanging half still grabs it: pressed past the track's end it
    // stays at the end, and a drag carries it across the whole range.
    s.mouse_down(gpui::point(track.right() + px(6.0), y));
    assert_eq!(value(&mut s), 100, "pressing the overhang keeps the end");
    s.mouse_move(gpui::point(track.left() + track.size.width / 4.0, y), true);
    assert_eq!(value(&mut s), 25, "a quarter along");
    s.mouse_move(gpui::point(track.left(), y), true);
    assert_eq!(value(&mut s), 0, "the track's start is the floor");
    s.mouse_up(gpui::point(track.left(), y));
    assert_eq!(saved(&mut s), None, "letting go saves it (0 isn't written)");
    s.mouse_down(gpui::point(track.left() - px(6.0), y));
    s.mouse_move(gpui::point(track.right(), y), true);
    assert_eq!(value(&mut s), 100, "from the start's overhang to the end");
    s.mouse_up(gpui::point(track.right(), y));
    assert_eq!(saved(&mut s), Some(100));

    // A click on the track lands under the pointer.
    s.mouse_down(gpui::point(track.left() + track.size.width * 0.75, y));
    s.mouse_up(gpui::point(track.left() + track.size.width * 0.75, y));
    assert_eq!((value(&mut s), saved(&mut s)), (75, Some(75)));
}

fn app_icon_in_effect(s: &mut Settings) -> shelbi_state::AppIcon {
    s.h.cx.update(|_, cx| crate::app_icon::current(cx))
}

fn dock_applied() -> Vec<shelbi_state::AppIcon> {
    crate::platform::dock_icon::tests::APPLIED.with(|a| a.borrow().clone())
}

/// The App icon picker's tiles, in [`shelbi_state::AppIcon::ALL`]'s order.
const TILES: [&str; 4] = [
    "settings-app-icon-command-grille",
    "settings-app-icon-retro",
    "settings-app-icon-racing-s",
    "settings-app-icon-retro-racing-s",
];

#[gpui::test]
fn the_app_icon_tiles_pick_the_icon_live_and_save_it(cx: &mut TestAppContext) {
    use shelbi_state::AppIcon;
    let mut s = Settings::open(cx);
    s.open_settings();

    // Unset: Command Grille, shown picked, and nothing written.
    let view = appearance_page(&mut s, shelbi_state::UserConfig::default());
    for selector in TILES {
        assert!(s.drawn(selector), "{selector}");
    }
    assert_eq!(app_icon_in_effect(&mut s), AppIcon::CommandGrille);
    assert_eq!(s.read(|_, cx| view.read(cx).app_icon()), None);
    assert_eq!(dock_applied().last(), Some(&AppIcon::CommandGrille), "the Dock follows config.yaml");

    // Picking moves only the ring: each tile keeps its bounds whichever is
    // picked (its name under it changes color, not weight), so nothing
    // reflows.
    s.reveal("settings-app-icon-retro");
    let tiles = |s: &mut Settings| {
        TILES.map(|selector| s.bounds(selector))
    };
    let unpicked_retro = tiles(&mut s);
    // Each tile's well: the picture 12px in, its name under the well.
    let well = px(crate::elements::controls::CHOICE_IMAGE + 24.0);
    for tile in unpicked_retro {
        assert_eq!(tile.expect("the tile is drawn").size, gpui::size(well, well));
    }

    // A click shows it in the Dock at once and saves it.
    let saved = |s: &mut Settings| s.read(|_, cx| view.read(cx).saved().desktop.app_icon);
    s.click("settings-app-icon-retro");
    assert_eq!(tiles(&mut s), unpicked_retro, "picking Retro moves no tile");
    assert_eq!(app_icon_in_effect(&mut s), AppIcon::Retro);
    assert_eq!(dock_applied().last(), Some(&AppIcon::Retro));
    assert_eq!(saved(&mut s), Some(AppIcon::Retro));
    s.click("settings-app-icon-racing-s");
    assert_eq!(tiles(&mut s), unpicked_retro, "picking Racing S moves no tile");
    assert_eq!(app_icon_in_effect(&mut s), AppIcon::RacingS);
    assert_eq!(dock_applied().last(), Some(&AppIcon::RacingS));
    assert_eq!(saved(&mut s), Some(AppIcon::RacingS));
    s.click("settings-app-icon-retro-racing-s");
    assert_eq!(tiles(&mut s), unpicked_retro, "picking Retro Racing S moves no tile");
    assert_eq!(app_icon_in_effect(&mut s), AppIcon::RetroRacingS);
    assert_eq!(dock_applied().last(), Some(&AppIcon::RetroRacingS));
    assert_eq!(saved(&mut s), Some(AppIcon::RetroRacingS));
    // Picking the default writes it too: it was chosen.
    s.click("settings-app-icon-command-grille");
    assert_eq!(tiles(&mut s), unpicked_retro, "picking Command Grille moves no tile");
    assert_eq!(app_icon_in_effect(&mut s), AppIcon::CommandGrille);
    assert_eq!(dock_applied().last(), Some(&AppIcon::CommandGrille));
    assert_eq!(saved(&mut s), Some(AppIcon::CommandGrille));

    // Restored from config.yaml.
    let mut cfg = shelbi_state::UserConfig::default();
    cfg.desktop.app_icon = Some(AppIcon::Retro);
    let view = general_page(&mut s, cfg);
    assert_eq!(app_icon_in_effect(&mut s), AppIcon::Retro);
    assert_eq!(s.read(|_, cx| view.read(cx).app_icon()), Some(AppIcon::Retro));

    // Picked elsewhere (another window's settings): the tiles follow.
    s.update(|_, _, cx| crate::app_icon::set(AppIcon::CommandGrille, cx));
    s.settle();
    assert_eq!(s.read(|_, cx| view.read(cx).app_icon()), Some(AppIcon::CommandGrille));
}

#[gpui::test]
fn reduce_transparency_makes_the_window_opaque_and_disables_the_sliders(cx: &mut TestAppContext) {
    use crate::theme::window::{self as translucency, Translucency};
    let mut s = Settings::open(cx);
    s.open_settings();
    let mut cfg = shelbi_state::UserConfig::default();
    (cfg.desktop.window_opacity, cfg.desktop.window_blur) = (Some(70), Some(10));
    let view = appearance_page(&mut s, cfg);
    assert_eq!(theme_opacity(&mut s), 0.7);

    s.update(|_, _, cx| translucency::set_reduce_transparency(true, cx));
    s.settle();
    assert_eq!(look(&mut s), Translucency::default());
    assert_eq!(theme_opacity(&mut s), 1.0);
    assert_eq!(window_applied(&mut s), Translucency { opacity: 100, blur: 0 });
    assert!(s.drawn("settings-reduce-transparency"), "the note says why");
    let opacity = s.read(|_, cx| view.read(cx).opacity_slider());
    assert!(s.read(|_, cx| opacity.read(cx).is_disabled()));
    s.click("settings-window-opacity");
    s.key("right");
    assert_eq!(s.read(|_, cx| opacity.read(cx).value()), 70, "a disabled slider doesn't move");
    assert_eq!(s.read(|_, cx| view.read(cx).saved().desktop.window_opacity), Some(70), "the setting is kept");

    s.update(|_, _, cx| translucency::set_reduce_transparency(false, cx));
    s.settle();
    assert_eq!(look(&mut s), Translucency { opacity: 70, blur: 10 });
    assert_eq!(theme_opacity(&mut s), 0.7);
    assert!(!s.drawn("settings-reduce-transparency"));
    assert!(!s.read(|_, cx| opacity.read(cx).is_disabled()));
}

/// Under Hyprland the slider shows (it turns Hyprland's blur on and off for
/// the app's windows), with a helper saying the strength is Hyprland's, and
/// moving it applies to the window and saves, as on macOS.
#[gpui::test]
fn hyprland_shows_the_blur_slider(cx: &mut TestAppContext) {
    use crate::theme::window::{Translucency, WindowLook};
    crate::platform::blur::test_hyprland(true);
    let mut s = Settings::open(cx);
    s.open_settings();
    let mut cfg = shelbi_state::UserConfig::default();
    (cfg.desktop.window_opacity, cfg.desktop.window_blur) = (Some(80), Some(20));
    let view = appearance_page(&mut s, cfg);
    assert!(s.drawn("settings-window-opacity"));
    assert!(s.drawn("settings-window-blur"), "Hyprland's blur is the app's to turn off");
    assert!(!s.drawn("settings-blur-off"));
    let look = s.h.cx.update(|_, cx| WindowLook::current(cx));
    assert_eq!(crate::views::settings::blur_help(look), Some(crate::platform::blur::HYPRLAND_HELP));
    assert_eq!(window_applied(&mut s), Translucency { opacity: 80, blur: 20 });
    s.click("settings-window-blur");
    s.key("home");
    let saved = s.read(|_, cx| view.read(cx).saved().desktop.clone());
    assert_eq!(saved.window_blur, None, "0, the default, isn't written");
    assert_eq!(window_applied(&mut s), Translucency { opacity: 80, blur: 0 }, "a clear see-through");
    crate::platform::blur::test_hyprland(false);
}

/// With Hyprland's global blur off (Omarchy's default), Background blur shows
/// disabled, with a helper saying why and how to turn it on; a config reload
/// that turns it on enables the slider again. The app never changes it.
#[gpui::test]
fn hyprland_s_global_blur_off_disables_the_blur_slider(cx: &mut TestAppContext) {
    use crate::theme::window::{self as translucency, WindowLook};
    crate::platform::blur::test_hyprland(true);
    let mut s = Settings::open(cx);
    s.open_settings();
    let mut cfg = shelbi_state::UserConfig::default();
    (cfg.desktop.window_opacity, cfg.desktop.window_blur) = (Some(80), Some(20));
    let view = appearance_page(&mut s, cfg);
    let blur = s.read(|_, cx| view.read(cx).blur_slider());
    let opacity = s.read(|_, cx| view.read(cx).opacity_slider());

    s.update(|_, _, cx| translucency::set_compositor_blur_off(true, cx));
    s.settle();
    assert!(s.drawn("settings-window-blur"), "shown, not hidden");
    assert!(s.drawn("settings-blur-off"), "the callout says why");
    assert!(s.read(|_, cx| blur.read(cx).is_disabled()));
    assert!(!s.read(|_, cx| opacity.read(cx).is_disabled()), "transparency still works");
    let look = s.h.cx.update(|_, cx| WindowLook::current(cx));
    assert_eq!(crate::views::settings::blur_help(look), None, "the callout says it instead");
    let (_, fix) = crate::platform::blur::BLUR_OFF_NOTE;
    assert!(fix.contains("decoration:blur:enabled"), "{fix}");
    assert!(fix.contains("omarchy hyprland window transparency glassy"), "{fix}");
    s.click("settings-window-blur");
    s.key("home");
    assert_eq!(s.read(|_, cx| blur.read(cx).value()), 20, "a disabled slider doesn't move");
    assert_eq!(s.read(|_, cx| view.read(cx).saved().desktop.window_blur), Some(20), "the setting is kept");

    s.update(|_, _, cx| translucency::set_compositor_blur_off(false, cx));
    s.settle();
    assert!(!s.drawn("settings-blur-off"));
    assert!(!s.read(|_, cx| blur.read(cx).is_disabled()));
    crate::platform::blur::test_hyprland(false);
}

/// Another Linux compositor blurs by its own rules, at a radius the app
/// can't set or turn off: Settings shows the transparency slider and no blur
/// one.
#[gpui::test]
fn a_compositor_blur_leaves_only_the_transparency_slider(cx: &mut TestAppContext) {
    crate::platform::blur::test_radius_adjustable(false);
    let mut s = Settings::open(cx);
    s.open_settings();
    let mut cfg = shelbi_state::UserConfig::default();
    cfg.desktop.window_opacity = Some(80);
    appearance_page(&mut s, cfg);
    assert!(s.drawn("settings-window-opacity"));
    assert!(!s.drawn("settings-window-blur"), "the compositor's radius, not ours");
    assert_eq!(theme_opacity(&mut s), 0.8, "the window is still translucent");
    crate::platform::blur::test_radius_adjustable(true);
}

// ---- Settings ▸ Workflows (`dt-wf-settings-index`) -------------------------

use crate::views::workflows::WorkflowsPage;
use crate::views::workflows_state::tests::Home;
use shelbi_state::workflow_config::WorkflowConfig;

impl Settings {
    /// Settings on Workflows (its sidebar row), its page loaded from
    /// `home`'s files.
    fn open_workflows(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.click("settings-nav-workflows");
        let page = s.workflows();
        s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
        s.settle();
        s
    }

    fn workflows(&self) -> Entity<WorkflowsPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).workflows(),
            _ => panic!("Settings is open"),
        })
    }

    /// Run the page's saves out and draw.
    fn saved(&mut self) {
        self.h.cx.run_until_parked();
        self.settle();
    }

    /// Type `text` into `input` as the user would, then press Enter.
    fn enter_text(&mut self, input: Entity<gpui_kit::component::input::InputState>, text: &str) {
        self.update(|_, window, cx| {
            let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
            window.focus(&focus, cx);
            input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        });
        self.h.key("enter");
        self.saved();
    }

    fn edited(&self) -> Vec<String> {
        self.read(|w, _| w.edited_workflows.clone())
    }
}

fn config() -> WorkflowConfig {
    WorkflowConfig::load("alpha").unwrap()
}

#[gpui::test]
fn the_settings_sidebar_has_the_project_section(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    assert!(s.drawn("settings-project") && s.drawn("settings-project-label"));
    let global = s.bounds("settings-nav-terminal").unwrap();
    let label = s.bounds("settings-project-label").unwrap();
    let workflows = s.bounds("settings-nav-workflows").unwrap();
    assert!(global.bottom() < label.top() && label.bottom() < workflows.top(), "in the frame's order");
    s.click("settings-nav-workflows");
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Workflows), Some(SettingsPage::Workflows)));

    // The project's name is only a label now: the tab bar switches projects.
    s.h.take_calls();
    s.click("settings-project-label");
    assert!(s.h.take_calls().is_empty());
    assert!(s.drawn("tab-bar") && s.drawn("tab-plus"));
}

#[gpui::test]
fn switching_projects_reopens_the_project_pages_for_the_new_project(cx: &mut TestAppContext) {
    // The switch subscribes the window to beta's feed: a canned one, as a
    // live feed's reader thread would wake the test scheduler off its thread.
    // Both projects' files live in the test's own home.
    let home = Home::with_project("page-switch", "alpha");
    crate::views::workflows_state::tests::write_project(&home.root, "beta");
    let (hub, _feeds) = crate::feeds::tests::canned_hub();
    cx.update(|cx| cx.set_global(hub));
    let mut s = Settings::open_workflows(cx);
    let before = s.workflows();
    s.update(|w, window, cx| w.switch_to("beta", window, cx));
    s.saved();
    assert_eq!(s.page(), Some(SettingsPage::Workflows), "still on Workflows");
    let after = s.workflows();
    assert_ne!(before.entity_id(), after.entity_id(), "a fresh page");
    assert_eq!(s.read(|_, cx| after.read(cx).state().project().to_string()), "beta");
    assert!(s.drawn("settings-project"));
    assert!(!s.drawn("status-row-todo"), "alpha's rows went with its page");
    s.update(|_, window, cx| after.update(cx, |p, cx| p.load(window, cx)));
    s.saved();
    assert!(s.drawn("status-row-todo"), "beta's statuses");
}

#[gpui::test]
fn the_workflows_page_lists_the_projects_workflows_and_statuses(cx: &mut TestAppContext) {
    let _home = Home::with_project("page-rows", "alpha");
    let mut s = Settings::open_workflows(cx);
    assert!(s.drawn("workflow-row-task") && s.drawn("workflow-row-subtask"));
    assert!(s.above("workflow-row-task", "workflow-row-subtask"), "Task, the default, comes first");
    assert!(s.drawn("workflow-cell-task-workflow-name"));
    for id in ["backlog", "todo", "in-progress", "review", "done", "canceled"] {
        let selector: &'static str = Box::leak(format!("status-row-{id}").into_boxed_str());
        assert!(s.drawn(selector), "{id}");
    }
    let page = s.workflows();
    let name = s.read(|_, cx| page.read(cx).name_field("todo").unwrap().read(cx).value().to_string());
    assert_eq!(name, "To Do");

    // The edit button and a row click both open the editor.
    s.click("workflow-edit-task");
    assert!(s.drawn("workflow-editor"));
    s.click("workflow-editor-back");
    s.click("workflow-row-subtask");
    assert_eq!(s.edited(), ["task", "subtask"]);
    assert_eq!(s.title(), "subtask");
}

#[gpui::test]
fn a_multi_line_workflow_description_draws_as_one_line(cx: &mut TestAppContext) {
    // `description: |` and `>` blocks, as four of this project's own
    // workflows have: shaping one as a cell's line panicked on its newline.
    use crate::theme::Theme;
    use gpui::WindowAppearance;
    use shelbi_state::ThemePreference;
    let home = Home::with_project("page-multi-line", "alpha");
    let with = |name: &str, description: &str| {
        let subtask = shelbi_app::settings::workflows::fixture::SUBTASK;
        subtask
            .replacen("name: subtask", &format!("name: {name}"), 1)
            .replacen("description: Focused work that merges back into a parent task.", description, 1)
    };
    let literal = "description: |\n  Build an app feature end to end.\n  Plan it, build it, review it.\n\n  Then ship it.";
    let folded = "description: >\n  Update the marketing site:\n\n  copy, pages and docs.";
    std::fs::write(home.workflows().join("feature.yaml"), with("feature", literal)).unwrap();
    std::fs::write(home.workflows().join("site.yaml"), with("site", folded)).unwrap();
    let description = config().workflow("feature").and_then(|w| w.description.clone()).unwrap();
    assert!(description.contains('\n'), "the fixture's description is multi-line: {description:?}");

    let mut s = Settings::open_workflows(cx);
    for theme in [ThemePreference::Dark, ThemePreference::Light] {
        let appearance = match theme {
            ThemePreference::Light => WindowAppearance::Light,
            _ => WindowAppearance::Dark,
        };
        s.update(|_, window, cx| {
            cx.set_global(Theme::resolve(theme, appearance));
            window.refresh();
        });
        s.settle();
        for row in ["feature", "site"] {
            let secondary: &'static str = Box::leak(format!("workflow-cell-{row}-workflow-secondary").into_boxed_str());
            let line = s.bounds(secondary).unwrap_or_else(|| panic!("{row}'s description draws ({theme:?})"));
            let name: &'static str = Box::leak(format!("workflow-cell-{row}-workflow-name").into_boxed_str());
            let name = s.bounds(name).expect("its name draws");
            assert!(line.size.height <= name.size.height, "one line, not several ({theme:?}): {line:?}");
        }
    }
}

#[gpui::test]
fn status_edits_save_as_they_are_made(cx: &mut TestAppContext) {
    let home = Home::with_project("page-statuses", "alpha");
    let mut s = Settings::open_workflows(cx);
    let page = s.workflows();

    // Rename on Enter: the id stays.
    let field = s.read(|_, cx| page.read(cx).name_field("todo").unwrap());
    s.enter_text(field, "Up next");
    assert_eq!(config().status("todo").unwrap().name, "Up next");
    assert!(home.read("statuses.yaml").starts_with("## The project's statuses."), "comments kept");

    // Category from the picker (a quiet Select: Active is its third).
    s.click("status-category-review");
    assert!(s.drawn("status-category-review-menu"));
    s.click("status-category-review-option-2");
    s.saved();
    assert_eq!(config().status("review").unwrap().category, shelbi_core::StatusCategory::Active);
    assert!(!s.drawn("status-category-review-menu"));

    // Reorder by dropping a row on another's.
    s.update(|_, window, cx| page.update(cx, |p, cx| p.drop_on("canceled", "backlog", window, cx)));
    s.saved();
    assert_eq!(config().statuses()[0].id, "canceled");

    // A status in use can't be deleted.
    s.click("status-delete-review");
    s.saved();
    assert!(config().status("review").is_some());

    // New status: typed into the draft row (at the table's top), then
    // deleted.
    s.click("statuses-new");
    assert!(s.drawn("status-draft"));
    assert!(s.above("status-draft", "status-row-canceled"), "the draft row is the table's first");
    let draft = s.read(|_, cx| page.read(cx).draft_input());
    s.enter_text(draft, "QA");
    assert_eq!(config().status("qa").map(|st| st.name.clone()).as_deref(), Some("QA"));
    assert!(!s.drawn("status-draft"), "the new row closes");
    s.click("status-delete-qa");
    s.saved();
    assert!(config().status("qa").is_none());
}

#[gpui::test]
fn a_refused_rename_shows_under_its_row_and_puts_the_name_back(cx: &mut TestAppContext) {
    let _home = Home::with_project("page-refused", "alpha");
    let mut s = Settings::open_workflows(cx);
    let page = s.workflows();
    let field = s.read(|_, cx| page.read(cx).name_field("todo").unwrap());
    s.enter_text(field.clone(), "   ");
    assert!(s.drawn("status-error-todo"));
    assert_eq!(s.read(|_, cx| field.read(cx).value().to_string()), "To Do");
    assert_eq!(config().status("todo").unwrap().name, "To Do");
}

#[gpui::test]
fn workflow_actions_create_duplicate_default_and_guard_delete(cx: &mut TestAppContext) {
    let home = Home::with_project("page-workflows", "alpha");
    let mut s = Settings::open_workflows(cx);
    let page = s.workflows();

    // The default can't be deleted.
    s.click("workflow-more-task");
    assert!(s.drawn("workflow-menu"));
    s.click("workflow-delete-task");
    s.saved();
    assert!(home.workflows().join("task.yaml").exists());
    assert!(s.drawn("workflow-menu"), "a disabled item leaves the menu open");
    s.click("workflow-more-task");
    assert!(!s.drawn("workflow-menu"), "its button closes it");

    // Set as default.
    s.click("workflow-more-subtask");
    s.click("workflow-set-default-subtask");
    s.saved();
    assert_eq!(config().default_workflow(), "subtask");

    // Duplicate offers a name; Enter makes it.
    s.click("workflow-more-task");
    s.click("workflow-duplicate-task");
    let draft = s.read(|_, cx| page.read(cx).draft_input());
    assert_eq!(s.read(|_, cx| draft.read(cx).value().to_string()), "task-copy");
    s.enter_text(draft.clone(), "task-copy");
    assert!(config().workflow("task-copy").is_some());
    assert!(s.edited().is_empty(), "Return in the draft row opens no row's editor");

    // New workflow: created, then opened in the editor.
    s.click("workflows-new");
    s.enter_text(draft, "hotfix");
    assert!(home.workflows().join("hotfix.yaml").exists());
    assert_eq!(s.edited(), ["hotfix"]);
    assert!(s.drawn("workflow-editor"));
    s.click("workflow-editor-back");
    s.saved();

    // Delete one nothing uses: it asks first, and Cancel keeps it.
    s.click("workflow-more-hotfix");
    s.click("workflow-delete-hotfix");
    assert!(s.drawn("workflow-confirm") && !s.drawn("workflow-menu"));
    let title = s.read(|_, cx| {
        page.read(cx).state().confirmation_parts(&crate::views::workflows_state::Edit::DeleteWorkflow { name: "hotfix".into() }).unwrap().0
    });
    assert_eq!(title, "Delete hotfix?");
    s.click("workflow-confirm-cancel");
    s.saved();
    assert!(!s.drawn("workflow-confirm"));
    assert!(home.workflows().join("hotfix.yaml").exists(), "Cancel deletes nothing");
    s.click("workflow-more-hotfix");
    s.click("workflow-delete-hotfix");
    s.click("workflow-confirm-confirm");
    s.saved();
    assert!(!s.drawn("workflow-confirm"));
    assert!(!home.workflows().join("hotfix.yaml").exists());
}

// ---- Settings ▸ Orchestrator (`awareness-setting`) ---------------------------

use crate::views::orchestrator::{mode_selector, OrchestratorPage};
use shelbi_core::AwarenessMode;

impl Settings {
    /// Settings on Orchestrator (⌃7), its page loaded from `home`'s files.
    fn open_orchestrator(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.key(&crate::keys::test_keys::row_spec("ctrl-8"));
        let page = s.orchestrator();
        s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
        s.saved();
        s
    }

    fn orchestrator(&self) -> Entity<OrchestratorPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).orchestrator(),
            _ => panic!("Settings is open"),
        })
    }
}

#[gpui::test]
fn the_orchestrator_page_saves_the_event_delivery_to_the_project_yaml(cx: &mut TestAppContext) {
    let home = Home::with_project("orch-page", "alpha");
    let mut s = Settings::open_orchestrator(cx);
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Orchestrator), Some(SettingsPage::Orchestrator)));
    for selector in [
        "settings-nav-orchestrator",
        "settings-page-orchestrator",
        "settings-orchestrator-eyebrow",
        "settings-orchestrator-title",
        "settings-orchestrator-menu",
        "orchestrator-event-delivery",
        "orchestrator-event-delivery-description",
        "orchestrator-mode-heartbeat",
        "orchestrator-mode-awareness",
        "orchestrator-applies",
        "orchestrator-restart",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    // The two option cards, one above the other, then the footnote's note
    // with the button on its line.
    let v1 = s.bounds(mode_selector(AwarenessMode::Heartbeat)).unwrap();
    let v2 = s.bounds(mode_selector(AwarenessMode::Awareness)).unwrap();
    let note = s.bounds("orchestrator-applies").unwrap();
    let restart = s.bounds("orchestrator-restart").unwrap();
    assert!(v1.bottom() <= v2.top() && v2.bottom() <= note.top(), "in the wireframe's order");
    assert!(note.right() <= restart.left(), "the note beside the button");
    assert!(restart.top() < note.bottom() && note.top() < restart.bottom(), "on the footnote's line");
    assert!(s.drawn("orchestrator-mode-awareness-dot"), "unset is Awareness");
    let page = s.orchestrator();
    let mode = |s: &Settings| s.read(|_, cx| page.read(cx).form().mode());
    assert_eq!(mode(&s), AwarenessMode::Awareness, "unset is Awareness");
    let yaml_path = home.root.join("projects").join("alpha.yaml");
    let yaml = || std::fs::read_to_string(&yaml_path).unwrap();
    assert!(!yaml().contains("awareness"), "no key: {}", yaml());

    s.click("orchestrator-mode-heartbeat");
    s.saved();
    assert_eq!(mode(&s), AwarenessMode::Heartbeat);
    assert!(s.drawn("orchestrator-mode-heartbeat-dot"));
    // The header says Saved; the page's old bottom line is gone.
    assert!(s.drawn("settings-save-indicator-saved"), "the header's save indicator says Saved");
    assert!(!s.drawn("orchestrator-status"), "no Saved to … line");
    assert_eq!(
        shelbi_state::load_project("alpha").unwrap().orchestrator.awareness,
        AwarenessMode::Heartbeat,
        "written as orchestrator.awareness"
    );
    assert!(yaml().contains("  awareness: heartbeat\n"), "{}", yaml());

    s.click("orchestrator-mode-awareness");
    s.saved();
    assert_eq!(shelbi_state::load_project("alpha").unwrap().orchestrator.awareness, AwarenessMode::Awareness);
    assert!(!yaml().contains("awareness"), "the default leaves no key: {}", yaml());
}

#[gpui::test]
fn the_orchestrator_pages_menu_opens_the_project_yaml(cx: &mut TestAppContext) {
    let home = Home::with_project("orch-menu", "alpha");
    let yaml = home.root.join("projects").join("alpha.yaml");
    let mut s = Settings::open_orchestrator(cx);
    let page = s.orchestrator();
    s.click("settings-orchestrator-menu");
    assert!(s.read(|_, cx| page.read(cx).menu_open()));
    assert!(s.drawn("settings-orchestrator-open-file"), "Open alpha.yaml");
    let before = crate::views::external_edit::tests::opened(&yaml);
    s.click("settings-orchestrator-open-file");
    s.saved();
    assert_eq!(crate::views::external_edit::tests::opened(&yaml), before + 1);
    assert!(!s.read(|_, cx| page.read(cx).menu_open()), "the menu closes");
}

#[gpui::test]
fn restart_orchestrator_asks_the_projects_daemon_once(cx: &mut TestAppContext) {
    let _home = Home::with_project("orch-restart", "alpha");
    let mut s = Settings::open_orchestrator(cx);
    let page = s.orchestrator();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    s.update(|_, _, cx| {
        page.update(cx, |p, _| {
            p.set_restarter(std::sync::Arc::new(move |handle| {
                seen.lock().unwrap().push(handle.name().to_string());
                Ok(())
            }))
        })
    });
    s.click("orchestrator-restart");
    s.saved();
    assert_eq!(*calls.lock().unwrap(), ["alpha"]);
    // "Orchestrator restarted." takes the footnote's place for 3s.
    assert!(s.drawn("orchestrator-restart-status"), "Orchestrator restarted. shows");
    assert!(!s.drawn("orchestrator-applies"));
    assert_eq!(
        s.read(|_, cx| page.read(cx).form().restart_status().clone()),
        shelbi_app::settings::orchestrator::RestartStatus::Restarted
    );
    s.h.cx.executor().advance_clock(crate::views::orchestrator::RESTARTED_FOR);
    s.saved();
    assert!(!s.read(|_, cx| page.read(cx).restarted_shown()));
    assert!(s.drawn("orchestrator-applies"), "the note is back");

    // A failed restart is a callout; the button is back to Restart.
    s.update(|_, _, cx| page.update(cx, |p, _| p.set_restarter(std::sync::Arc::new(|_| Err("handoff refused".into())))));
    s.click("orchestrator-restart");
    s.saved();
    assert!(s.drawn("orchestrator-restart-error"), "Couldn't restart the orchestrator.");
    assert!(s.drawn("orchestrator-applies") && !s.drawn("orchestrator-restart-spinner"));
}

// ---- Settings ▸ Documentation (`docs-settings`) ---------------------------------------

use crate::views::docs_settings::DocsSettingsPage;

impl Settings {
    /// Settings on Documentation (⌃8), its page reading `home`'s files and asking
    /// a hub that answers from `status` (Init sets it up), recording what
    /// it's asked.
    fn open_docs(
        cx: &mut TestAppContext,
        status: std::sync::Arc<std::sync::Mutex<shelbi_app::docs::DocsStatus>>,
        asked: std::sync::Arc<std::sync::Mutex<Vec<shelbi_app::docs::DocsRequest>>>,
    ) -> Settings {
        use shelbi_app::docs::{SyncState, DocsReply, DocsRequest};
        let mut s = Settings::open(cx);
        s.open_settings();
        // Documentation has no chord (it's the tenth page): click its row.
        s.click("settings-nav-docs");
        let page = s.docs();
        let ask: shelbi_app::settings::docs::Ask = std::sync::Arc::new(move |req: DocsRequest| {
            asked.lock().unwrap().push(req.clone());
            let mut st = status.lock().unwrap();
            if matches!(req, DocsRequest::Init) {
                st.set_up = true;
                st.state = SyncState::Synced;
                st.root = "/home/u/.shelbi/projects/alpha/docs".into();
            }
            DocsReply::Status(st.clone())
        });
        s.update(|_, window, cx| {
            page.update(cx, |p, cx| {
                p.set_ports(shelbi_app::settings::store::Disk::store("alpha"), ask);
                p.visit(window, cx);
            })
        });
        s.saved();
        s
    }

    fn docs(&self) -> Entity<DocsSettingsPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).docs(),
            _ => panic!("Settings is open"),
        })
    }
}

#[gpui::test]
fn the_docs_page_sets_up_the_docs_and_saves_its_block(cx: &mut TestAppContext) {
    use shelbi_app::docs::{SyncOp, DocsRequest, DocsStatus};
    use shelbi_core::{DocsSource, DocsSyncMode};
    let _home = Home::with_project("docs-page", "alpha");
    let status = std::sync::Arc::new(std::sync::Mutex::new(DocsStatus::not_set_up()));
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut s = Settings::open_docs(cx, status.clone(), asked.clone());
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Docs), Some(SettingsPage::Docs)));
    // No docs yet: the Sync card is the empty state with Set up docs, and
    // Storage is the setup's draft.
    for selector in [
        "settings-nav-docs",
        "settings-page-docs",
        "settings-docs-title",
        "docs-setup-empty",
        "docs-sync-button",
        "docs-source",
        "docs-source-branch",
        "docs-source-folder",
        "docs-location-row",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert!(!s.drawn("docs-status") && !s.drawn("docs-auto-sync"), "no sync to show before setup");
    for pair in [
        ["docs-setup-empty", "docs-source-branch"],
        ["docs-source-branch", "docs-source-folder"],
        ["docs-source-folder", "docs-location-row"],
    ] {
        assert!(s.above(pair[0], pair[1]), "{} above {}", pair[0], pair[1]);
    }
    let page = s.docs();
    let form = |s: &Settings| s.read(|_, cx| page.read(cx).form().clone());
    assert!(!form(&s).live(), "no docs yet");
    assert_eq!(form(&s).button().0.label(), "Set up docs");

    // A pick before setup is a draft: nothing is written.
    s.click("docs-source-folder");
    s.saved();
    assert_eq!(form(&s).source(), DocsSource::Folder);
    assert!(shelbi_state::load_project("alpha").unwrap().docs.is_none());

    // Set up writes the block and asks the hub.
    s.click("docs-sync-button");
    s.saved();
    let block = shelbi_state::load_project("alpha").unwrap().docs.unwrap();
    assert_eq!((block.source, block.path.as_deref()), (DocsSource::Folder, Some("docs")));
    assert!(asked.lock().unwrap().contains(&DocsRequest::Init));
    assert!(form(&s).set_up());
    assert_eq!(form(&s).button().0.label(), "Sync now");
    assert!(s.drawn("docs-root"));
    // Set up: the spec's order, status first (it's what the page is
    // opened to check), then Auto-sync, then Storage.
    assert!(!s.drawn("docs-setup-empty"));
    for pair in [
        ["docs-status", "docs-auto-sync"],
        ["docs-auto-sync", "docs-source-branch"],
        ["docs-source-folder", "docs-location-row"],
    ] {
        assert!(s.above(pair[0], pair[1]), "{} above {}", pair[0], pair[1]);
    }

    // The folder saves on Return; a path out of the repo is refused.
    let input = s.read(|_, cx| page.read(cx).input());
    s.enter_text(input.clone(), "../out");
    assert!(s.drawn("docs-location-error"));
    assert_eq!(shelbi_state::load_project("alpha").unwrap().docs.unwrap().path.as_deref(), Some("docs"));
    s.enter_text(input, "handbook");
    assert!(!s.drawn("docs-location-error"));
    assert_eq!(shelbi_state::load_project("alpha").unwrap().docs.unwrap().path.as_deref(), Some("handbook"));
    // The header's indicator says Saved; no "Saved to {path}" line.
    let shown = s.read(|_, cx| page.read(cx).save_indicator().read(cx).shown());
    assert_eq!(shown, crate::views::settings_ui::SaveShown::Saved);
    assert!(!s.drawn("docs-save-status"));
    // The header's ⋯ has Open {file}.
    s.click("settings-docs-menu");
    assert!(s.drawn("settings-docs-open-file"));
    s.click("settings-docs-menu");

    // Auto-sync off saves at once.
    s.click("docs-auto-sync");
    s.saved();
    assert_eq!(shelbi_state::load_project("alpha").unwrap().docs.unwrap().sync, DocsSyncMode::Manual);

    // Sync now asks the hub.
    asked.lock().unwrap().clear();
    s.click("docs-sync-button");
    s.saved();
    assert_eq!(asked.lock().unwrap().first(), Some(&DocsRequest::Sync(SyncOp::Now)));

    // Shelbi's folder: once the hub has the docs there, the Sync section goes
    // and Storage says where the folder is, with nothing to edit.
    {
        let mut st = status.lock().unwrap();
        (st.source, st.root) = ("state".into(), "/srv/alpha/docs-state".into());
    }
    s.click("docs-source-state");
    s.saved();
    assert_eq!(shelbi_state::load_project("alpha").unwrap().docs.unwrap().source, DocsSource::State);
    assert_eq!(form(&s).state_folder().as_deref(), Some("/srv/alpha/docs-state"));
    for gone in ["settings-docs-sync", "docs-status", "docs-auto-sync", "docs-sync-button", "docs-location-field"] {
        assert!(!s.drawn(gone), "{gone}");
    }
    assert!(s.above("docs-source-state", "docs-location-row"));
}

/// A setup that fails says where and why in the Sync card, over Back and Try
/// Again; a setup the hub is still running shows its steps.
#[gpui::test]
fn the_docs_page_shows_a_running_and_a_failed_setup(cx: &mut TestAppContext) {
    use shelbi_app::docs::{DocsSetup, DocsSetupLine, DocsStatus};
    use shelbi_app::settings::machine_check::StageState;
    let _home = Home::with_project("docs-progress", "alpha");
    let running = DocsStatus::in_setup().with_setup(Some(DocsSetup {
        steps: vec![DocsSetupLine {
            text: "Checking GitHub for docs/planning…".into(),
            state: StageState::Running,
            detail: None,
            limit_secs: 120,
        }],
        running_ms: 11_000,
    }));
    let status = std::sync::Arc::new(std::sync::Mutex::new(running));
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut s = Settings::open_docs(cx, status.clone(), asked);
    assert!(s.drawn("docs-setup-progress") && s.drawn("docs-setup-step-0") && s.drawn("docs-setup-slow"));
    assert!(!s.drawn("docs-setup-retry") && !s.drawn("docs-setup-empty"));

    *status.lock().unwrap() = DocsStatus::setup_failed("no network");
    let page = s.docs();
    s.update(|_, window, cx| page.update(cx, |p, cx| p.visit(window, cx)));
    s.saved();
    assert!(s.drawn("docs-setup-reason") && s.drawn("docs-setup-back") && s.drawn("docs-setup-retry"));
    s.click("docs-setup-back");
    s.saved();
    assert!(s.drawn("docs-setup-empty") && !s.drawn("docs-setup-progress"));
}

// ---- Settings ▸ Changelog (`changelog-storage`) --------------------------

impl Settings {
    fn changelog_storage(&self) -> Entity<crate::views::changelog_storage::ChangelogStorageView> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).changelog().read(cx).storage(),
            _ => panic!("Settings is open"),
        })
    }
}

#[gpui::test]
fn the_changelog_page_offers_to_move_the_entries_to_a_new_place(cx: &mut TestAppContext) {
    use shelbi_app::changelog_storage::{StorageReply, StorageRequest, StorageStatus};
    use shelbi_core::{ChangelogConfig, ChangelogSource};
    let _home = Home::with_project("changelog-page", "alpha");
    // An existing project: 3 entries in its state folder, no block.
    let status = std::sync::Arc::new(std::sync::Mutex::new(StorageStatus {
        config: Some(ChangelogConfig::state()),
        entries: 3,
        ..StorageStatus::default()
    }));
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut s = Settings::open(cx);
    s.open_settings();
    // Changelog has no chord (it's past the ninth page): click its row.
    s.click("settings-nav-changelog");
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Changelog), Some(SettingsPage::Changelog)));
    let storage = s.changelog_storage();
    let (st, log) = (status.clone(), asked.clone());
    let ask: shelbi_app::changelog_storage::Ask = std::sync::Arc::new(move |req: StorageRequest| {
        log.lock().unwrap().push(req.clone());
        let mut st = st.lock().unwrap();
        if let StorageRequest::Configure { config, move_entries, .. } = req {
            st.moved = move_entries.then_some(st.entries);
            if !move_entries {
                st.entries = 0;
            }
            st.block = Some(config.clone());
            st.config = Some(config);
        }
        StorageReply::Status(st.clone())
    });
    s.update(|_, window, cx| storage.update(cx, |v, cx| v.set_ask_for_test(ask, window, cx)));
    s.saved();
    for selector in [
        "settings-nav-changelog",
        "settings-page-changelog",
        "settings-changelog-title",
        "changelog-storage-branch",
        "changelog-storage-folder",
        "changelog-storage-state",
        "changelog-storage-branch-field",
        "changelog-storage-switch",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    let form = |s: &Settings| s.read(|_, cx| storage.read(cx).form().clone());
    assert_eq!(form(&s).source(), ChangelogSource::State, "where its entries are");
    assert!(!form(&s).can_apply(), "nothing to switch to yet");
    assert!(!s.drawn("changelog-storage-move"));

    // Picking the branch says how many entries move, and offers both.
    s.click("changelog-storage-branch");
    s.saved();
    assert_eq!(form(&s).entries_to_move(), 3);
    assert!(s.drawn("changelog-storage-move") && s.drawn("changelog-storage-switch-only"));
    assert!(s.above("changelog-storage-state", "changelog-storage-line"));

    // Move asks the hub to store it on the branch, entries and all.
    s.click("changelog-storage-move");
    s.saved();
    let configure = asked.lock().unwrap().iter().find(|r| matches!(r, StorageRequest::Configure { .. })).cloned();
    assert_eq!(
        configure,
        Some(StorageRequest::Configure {
            config: ChangelogConfig {
                source: ChangelogSource::Branch,
                branch: Some("docs/changelog".into()),
                path: None
            },
            move_entries: true,
            shown: None, // no block yet
        })
    );
    assert!(s.drawn("changelog-storage-notice"), "it says what moved");
    assert!(!form(&s).can_apply(), "the branch is now where it is");
}

// ---- Settings ▸ Project (`settings-properties-page`) ---------------------

use crate::views::properties::{text_selector, PropertiesPage};
use shelbi_app::settings::properties::Text;

impl Settings {
    /// Settings on Properties (⌃4), its page loaded from `home`'s files.
    fn open_properties(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.key(&crate::keys::test_keys::row_spec("ctrl-6"));
        let page = s.properties();
        s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
        s.saved();
        s
    }

    fn properties(&self) -> Entity<PropertiesPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).properties(),
            _ => panic!("Settings is open"),
        })
    }
}

#[gpui::test]
fn the_properties_page_saves_the_project_yaml_and_refuses_bad_values(cx: &mut TestAppContext) {
    let home = Home::with_project("props-page", "alpha");
    let yaml = home.root.join("projects").join("alpha.yaml");
    // The project's `editor:` (which nothing reads) isn't on the page, and
    // saves keep it as it is.
    let commented = format!("# Alpha's own notes.\n{}editor: hx   # mine\n", std::fs::read_to_string(&yaml).unwrap());
    std::fs::write(&yaml, &commented).unwrap();
    let mut s = Settings::open_properties(cx);
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Properties), Some(SettingsPage::Properties)));
    for selector in [
        "settings-nav-properties",
        "settings-page-properties",
        "settings-properties-eyebrow",
        "settings-properties-title",
        "settings-properties-menu",
        "properties-project",
        "properties-polling",
        "properties-name",
        "properties-repository",
        "properties-default-branch",
        "properties-default-workflow-button",
        "properties-git-host-button",
        "properties-poll-interval",
        "properties-reconcile-interval",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert!(!s.drawn("tracker-section"), "the issue tracker has its own page");
    assert!(!s.drawn("properties-advanced"), "Polling is a section, not a disclosure");
    assert!(!s.drawn("properties-subtitle"), "the path moved to the ⋯ menu");
    assert!(!s.drawn("properties-editor-row") && !s.drawn("properties-editor-button"), "no Editor field");
    // Top to bottom: Project's rows, then Polling's.
    let order = [
        "properties-project-title",
        "properties-name",
        "properties-repository",
        "properties-default-branch",
        "properties-default-workflow-button",
        "properties-git-host-button",
        "properties-polling-title",
        "properties-poll-interval",
        "properties-reconcile-interval",
    ];
    for pair in order.windows(2) {
        assert!(s.above(pair[0], pair[1]), "{} above {}", pair[0], pair[1]);
    }
    // Only the rows whose description the copy kept have one.
    assert!(s.drawn("properties-name-description") && !s.drawn("properties-repository-description"));
    assert!(!s.drawn("properties-poll-interval-description") && s.drawn("properties-reconcile-interval-description"));

    // A new name saves on Return, keeping the file's comments.
    let page = s.properties();
    let name = s.read(|_, cx| page.read(cx).input(Text::Label));
    s.enter_text(name, "Alpha Project");
    s.saved();
    let text = std::fs::read_to_string(&yaml).unwrap();
    assert!(text.starts_with("# Alpha's own notes.\n") && text.contains("name: Alpha Project"), "{text}");
    assert!(text.contains("editor: hx   # mine\n"), "editor: is kept: {text}");
    assert_eq!(shelbi_state::load_project("alpha").unwrap().display_label(), "Alpha Project");
    assert!(s.drawn("settings-save-indicator-saved"), "the header's save indicator says Saved");
    assert!(!s.drawn("properties-status"), "no Saved to … line");
    assert_eq!(s.read(|_, cx| page.read(cx).form().text(Text::Label).to_string()), "Alpha Project");

    // A bad interval shows its error on its row and isn't written.
    let poll = s.read(|_, cx| page.read(cx).input(Text::PollInterval));
    s.enter_text(poll, "0");
    s.saved();
    assert!(s.drawn("properties-poll-interval-error"));
    assert_eq!(std::fs::read_to_string(&yaml).unwrap(), text, "nothing was written");
    let poll = s.read(|_, cx| page.read(cx).input(Text::PollInterval));
    s.enter_text(poll, "12");
    s.saved();
    assert!(!s.drawn("properties-poll-interval-error"));
    assert_eq!(shelbi_state::load_project("alpha").unwrap().workspace_poll_interval_secs, 12);
    assert_eq!(shelbi_state::load_project("alpha").unwrap().editor.as_deref(), Some("hx"));

    // ↑ steps an interval by 1; it saves on Return as typing does.
    s.h.key("up");
    s.settle();
    assert_eq!(s.read(|_, cx| page.read(cx).form().text(Text::PollInterval).to_string()), "13");
    s.h.key("enter");
    s.saved();
    assert_eq!(shelbi_state::load_project("alpha").unwrap().workspace_poll_interval_secs, 13);
    let _ = text_selector(Text::Label);
}

#[gpui::test]
fn the_properties_default_workflow_is_a_select(cx: &mut TestAppContext) {
    let _home = Home::with_project("props-select", "alpha");
    let mut s = Settings::open_properties(cx);
    let page = s.properties();
    let all = s.read(|_, cx| page.read(cx).form().workflows());
    let current = s.read(|_, cx| page.read(cx).form().default_workflow().to_string());
    let other = all.iter().position(|w| *w != current).expect("the fixture ships more than one workflow");
    s.click("properties-default-workflow-button");
    assert!(s.drawn("properties-default-workflow-menu"));
    let option: &'static str = format!("properties-default-workflow-option-{other}").leak();
    s.click(option);
    s.saved();
    assert_eq!(shelbi_state::load_project("alpha").unwrap().default_workflow.as_deref(), Some(all[other].as_str()));
    assert!(!s.drawn("properties-default-workflow-menu"), "the menu closes");
}

#[gpui::test]
fn the_properties_code_host_is_a_select(cx: &mut TestAppContext) {
    let _home = Home::with_project("props-git-host", "alpha");
    let mut s = Settings::open_properties(cx);
    let page = s.properties();
    assert_eq!(s.read(|_, cx| page.read(cx).form().git_host()), None, "automatic by default");
    s.click("properties-git-host-button");
    assert!(s.drawn("properties-git-host-menu"));
    // Automatic, GitHub, Local git: the third is local.
    s.click("properties-git-host-option-2");
    s.saved();
    assert_eq!(shelbi_state::load_project("alpha").unwrap().git_host(), Some(shelbi_core::GitHost::Local));
    assert!(!s.drawn("properties-git-host-menu"), "the menu closes");
}

#[gpui::test]
fn the_properties_code_host_warns_and_lists_no_git_only_where_the_file_says_it(cx: &mut TestAppContext) {
    use shelbi_app::settings::properties::CodeHost;
    use shelbi_state::git_host::{Capabilities, Cause, Problem};
    let home = Home::with_project("props-code-host", "alpha");
    let mut s = Settings::open_properties(cx);
    let page = s.properties();
    let look = |s: &mut Settings, found| {
        let page = page.clone();
        s.update(|_, _, cx| page.update(cx, |p, cx| p.code_host_checked(Some(CodeHost { setting: None, found }), cx)));
        s.saved();
    };
    look(
        &mut s,
        Capabilities::Problem(Problem { cause: Cause::NotSignedIn, folder: home.root.clone(), on_github: true }),
    );
    assert!(s.drawn("properties-git-host-warning") && s.drawn("properties-check-again"));
    assert!(!s.drawn("properties-git-host-description"), "the warning takes the help's place");
    look(&mut s, Capabilities::Github);
    assert!(!s.drawn("properties-git-host-warning") && !s.drawn("properties-check-again"));
    assert!(s.drawn("properties-git-host-description"));

    s.click("properties-git-host-button");
    assert!(s.drawn("properties-git-host-option-3") && !s.drawn("properties-git-host-option-4"), "No Git is offered");
    s.click("properties-git-host-option-0");

    let yaml = home.root.join("projects").join("alpha.yaml");
    let text = std::fs::read_to_string(&yaml).unwrap();
    std::fs::write(&yaml, format!("{text}git:\n  host: none\n")).unwrap();
    s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
    s.saved();
    assert_eq!(s.read(|_, cx| page.read(cx).form().git_host()), Some(shelbi_core::GitHost::NoGit));
    s.click("properties-git-host-button");
    assert!(s.drawn("properties-git-host-option-3"));
}

#[gpui::test]
fn the_properties_pages_menu_opens_the_project_yaml(cx: &mut TestAppContext) {
    let home = Home::with_project("props-menu", "alpha");
    let yaml = home.root.join("projects").join("alpha.yaml");
    let mut s = Settings::open_properties(cx);
    let page = s.properties();
    s.click("settings-properties-menu");
    assert!(s.read(|_, cx| page.read(cx).menu_open()));
    assert!(s.drawn("settings-properties-open-file"), "Open alpha.yaml");
    let before = crate::views::external_edit::tests::opened(&yaml);
    s.click("settings-properties-open-file");
    s.saved();
    assert_eq!(crate::views::external_edit::tests::opened(&yaml), before + 1);
}

// ---- Settings ▸ Issues (`linear-settings-ui`, `settings-issues-page`) -------

use crate::views::issues_settings::IssuesSettingsPage;
use shelbi_app::settings::tracker::TrackerService;

impl Settings {
    /// Settings on Issues (⌃9), its page loaded from `home`'s files.
    fn open_issues(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.click("settings-nav-issues");
        let page = s.issues();
        s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
        s.saved();
        s
    }

    fn issues(&self) -> Entity<IssuesSettingsPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).issues(),
            _ => panic!("Settings is open"),
        })
    }
}
use shelbi_app::tracker_connect::{ConnectError, ConnectTracker, Connected, StatusSync, TrackerChoice};

/// A tracker service over canned Linear answers that records each
/// connection asked for and refuses the first (the board has issues).
fn recording_service(asked: Arc<Mutex<Vec<ConnectTracker>>>) -> TrackerService {
    TrackerService {
        connect: Arc::new(move |req| {
            let mut asked = asked.lock().unwrap();
            asked.push(req.clone());
            if asked.len() == 1 {
                return Err(ConnectError::NotEmpty {
                    from: shelbi_core::IssueTrackerBackend::FileSystem,
                    to: shelbi_core::IssueTrackerBackend::Linear,
                    issues: 2,
                    message: "project `alpha` has 2 issues on the local file system; run `shelbi issue-store migrate --to linear`".into(),
                });
            }
            Ok(Connected {
                backend: shelbi_core::IssueTrackerBackend::Linear,
                previous: shelbi_core::IssueTrackerBackend::FileSystem,
                file: "alpha.yaml".into(),
                summary: "Linear: ENG (Engineering)".into(),
                statuses: StatusSync::Synced("6 statuses from the Linear team".into()),
            })
        }),
        linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
        github: Arc::new(shelbi_app::github_setup::fixture::answer),
        sync_statuses: Arc::new(|| StatusSync::NotNeeded),
        preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
        local_issues: Arc::new(|| Ok(Default::default())),
        move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
        rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
    }
}

#[gpui::test]
fn the_issues_page_connects_linear_and_can_force_a_refused_switch(cx: &mut TestAppContext) {
    let _home = Home::with_project("issues-tracker", "alpha");
    let mut s = Settings::open_issues(cx);
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Issues), Some(SettingsPage::Issues)));
    for selector in ["settings-nav-issues", "settings-page-issues", "settings-issues", "settings-issues-title", "tracker-section"] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert!(s.above("settings-issues-title", "tracker-choice-local"), "the title leads");
    assert!(!s.drawn("tracker-form-bar") && !s.drawn("tracker"), "no form bar until the draft differs");
    let page = s.issues();
    let section = s.read(|_, cx| page.read(cx).tracker());
    let asked = Arc::new(Mutex::new(Vec::new()));
    s.update(|_, _, cx| section.update(cx, |t, _| t.set_service(recording_service(asked.clone()))));
    assert!(s.drawn("tracker-choice-local") && s.drawn("tracker-choice-github") && s.drawn("tracker-choice-linear"));
    assert_eq!(s.read(|_, cx| section.read(cx).form().tracker()), shelbi_app::new_project::Tracker::FileSystem);
    assert!(!s.drawn("tracker-linear"), "the local board has no Linear fields");
    assert!(!s.drawn("tracker-rules"), "nor agent rules");

    s.click("tracker-choice-linear");
    s.saved();
    assert!(s.drawn("tracker-linear-account") && s.drawn("tracker-linear-team"));
    assert!(!s.drawn("tracker-linear-project"), "the filters wait for a team");
    assert!(!s.drawn("tracker-linear-key"), "a working key shows the account, not the field");

    // The team from its menu, then the filters show.
    s.click("tracker-linear-team");
    assert!(s.drawn("tracker-linear-team-menu"));
    s.click("tracker-linear-team-option-0");
    s.saved();
    assert_eq!(s.read(|_, cx| section.read(cx).form().linear().team().to_string()), "ENG");
    // No Project, Label or Assignee pickers: Board rules choose the issues.
    assert!(!s.drawn("tracker-linear-project") && !s.drawn("tracker-linear-assignee"));
    assert!(s.drawn("tracker-linear-scope"));
    assert!(!s.drawn("board-rules-section"), "rules show for the connected board, not a draft");

    // The agent rules: the frame's copy, the key's owner named, and a click
    // toggles one (it saves with the connection).
    assert!(s.drawn("tracker-rules") && s.drawn("tracker-rule-review") && s.drawn("tracker-rule-assigned"));
    assert!(s.drawn("tracker-rule-assigned-on") && s.drawn("tracker-rule-review-off"));
    assert_eq!(
        s.read(|_, cx| section.read(cx).form().assigned_help()),
        "Agents start only issues assigned to Ada Lovelace <ada@example.com>."
    );
    s.click("tracker-rule-review");
    assert!(s.drawn("tracker-rule-review-on"));
    // The draft differs from the project: the form bar, its action Connect.
    assert!(s.drawn("tracker") && s.drawn("tracker-action") && !s.drawn("tracker-switch"));

    // Connect is refused (the board has issues): the hint, and Switch anyway.
    // (Below the rules the buttons can sit past the test window's edge:
    // press them as their clicks do.)
    s.update(|_, window, cx| section.update(cx, |t, cx| t.connect(false, window, cx)));
    s.saved();
    assert!(s.read(|_, cx| section.read(cx).form().offers_force()));
    assert!(s.drawn("tracker-error") && s.drawn("tracker-switch"), "the refusal's callout, and Switch anyway");
    // Under the refusal the button can sit below the test window's edge:
    // press it as its click does.
    s.update(|_, window, cx| section.update(cx, |t, cx| t.connect(true, window, cx)));
    s.saved();
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert!(!asked[0].force && asked[1].force);
    let TrackerChoice::Linear(conn) = &asked[1].choice else { panic!("{asked:?}") };
    assert_eq!((conn.team.as_str(), conn.assignee.as_deref()), ("ENG", None));
    assert_eq!(asked[1].rules, Some(shelbi_core::AgentRules { require_review: true, assigned_only: true }));
    assert!(s.drawn("tracker-status") && !s.drawn("tracker-error"));
    assert!(s.drawn("tracker-status-success"), "connected: a success callout");
    assert!(!s.drawn("tracker"), "the form bar goes once the connection is written");
}

/// [`recording_service`] whose board rules save for real (the project's
/// YAML, through the hub's own save), counted over canned issues.
fn rules_service(project: &'static str) -> TrackerService {
    use shelbi_app::settings::board_rules::{fixture, RulesReply, RulesRequest};
    TrackerService {
        rules: Arc::new(move |req| match req {
            // No `touched` rule: its names would be checked against GitHub.
            RulesRequest::Save { rules, .. } => {
                RulesReply::Saved(shelbi_orchestrator::board_rules_settings::save(project, &rules, None))
            }
            other => fixture::answer(other),
        }),
        ..recording_service(Arc::new(Mutex::new(Vec::new())))
    }
}

#[gpui::test]
fn the_issues_page_adds_reorders_turns_off_and_deletes_board_rules(cx: &mut TestAppContext) {
    let home = Home::with_project("issues-rules", "alpha");
    let file = home.root.join("projects").join("alpha.yaml");
    let yaml = std::fs::read_to_string(&file).unwrap();
    std::fs::write(
        &file,
        format!(
            "{yaml}issue_tracker:\n  backend: github\n  github:\n    repo: jlong/shelbi\n    rules:\n      # Mine, always.\n      - name: Mine\n        match: {{ assignee: me }}\n      - name: Private\n        exclude: true\n        match: {{ label: private }}\n"
        ),
    )
    .unwrap();
    let names = || -> Vec<(String, bool)> {
        let p = shelbi_state::load_project("alpha").unwrap();
        p.issue_tracker.github.unwrap().rules.iter().map(|r| (r.name.clone(), r.enabled)).collect()
    };
    let mut s = Settings::open_issues(cx);
    let page = s.issues();
    let section = s.read(|_, cx| page.read(cx).tracker());
    s.update(|_, _, cx| section.update(cx, |t, _| t.set_service(rules_service("alpha"))));

    // The card: one row a rule, the exclude rule marked, the counts in.
    assert!(s.drawn("board-rules-section") && s.drawn("board-rule-0-row") && s.drawn("board-rule-1-row"));
    assert!(s.drawn("board-rule-1-exclude") && !s.drawn("board-rule-0-exclude"));
    assert!(s.drawn("board-rules-total"), "the counts are in");
    assert!(s.above("board-rules-section", "tracker-rules-section"), "between Connection and Agent rules");

    // Add: the builder, a name typed, a label picked, Save.
    s.click("board-rules-add");
    s.click("board-rules-add-include");
    s.saved();
    assert!(s.drawn("rule-sheet") && s.drawn("rule-sheet-preview"));
    let sheet = s.read(|_, cx| section.read(cx).rule_sheet()).expect("the builder is open");
    let name = s.read(|_, cx| sheet.read(cx).name_input());
    s.type_into(name, "Bugs");
    s.click("rule-sheet-add-condition");
    s.saved();
    assert!(s.drawn("rule-row-0"));
    let bug = s.read(|_, cx| {
        let b = sheet.read(cx).builder();
        b.value_options(shelbi_core::matching::Field::Label).iter().position(|v| v.label == "bug")
    });
    let bug = bug.expect("the repository's labels are offered");
    s.click("rule-row-0-add-button");
    s.click(format!("rule-row-0-add-option-{bug}").leak());
    s.saved();
    assert!(s.drawn("rule-row-0-value-0"), "the label's chip");
    s.click("rule-sheet-save");
    s.saved();
    assert!(!s.drawn("rule-sheet"), "the builder closes once the rule is written");
    assert_eq!(names(), [("Mine".into(), true), ("Private".into(), true), ("Bugs".into(), true)]);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("# Mine, always.") && text.contains("name: Bugs") && text.contains("bug"), "{text}");

    // Reorder: Bugs up, above Private.
    s.click("board-rule-2-menu");
    s.click("board-rule-2-up");
    s.saved();
    assert_eq!(names(), [("Mine".into(), true), ("Bugs".into(), true), ("Private".into(), true)]);

    // Disable: Mine's switch.
    s.click("board-rule-0-toggle");
    s.saved();
    assert!(s.drawn("board-rule-0-switch-off"));
    assert_eq!(names(), [("Mine".into(), false), ("Bugs".into(), true), ("Private".into(), true)]);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("enabled: false"), "{text}");

    // Delete: Private, after the confirm.
    s.click("board-rule-2-menu");
    s.click("board-rule-2-delete");
    assert!(s.drawn("board-rule-delete"));
    s.click("board-rule-delete-confirm");
    s.saved();
    assert!(!s.drawn("board-rule-delete") && !s.drawn("board-rule-2-row"));
    assert_eq!(names(), [("Mine".into(), false), ("Bugs".into(), true)]);
}

#[gpui::test]
fn the_older_linear_filters_show_as_a_rule_that_the_first_edit_saves(cx: &mut TestAppContext) {
    let home = Home::with_project("issues-older-filters", "alpha");
    let file = home.root.join("projects").join("alpha.yaml");
    let yaml = std::fs::read_to_string(&file).unwrap();
    let written =
        format!("{yaml}issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n    label: shelbi\n    assignee: me\n");
    std::fs::write(&file, &written).unwrap();
    let mut s = Settings::open_issues(cx);
    let page = s.issues();
    let section = s.read(|_, cx| page.read(cx).tracker());
    s.update(|_, _, cx| section.update(cx, |t, _| t.set_service(rules_service("alpha"))));

    assert!(s.drawn("board-rules-older-filters") && s.drawn("board-rule-0-row") && !s.drawn("board-rule-1-row"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), written, "opening the page writes nothing");

    s.click("board-rule-0-toggle");
    s.saved();
    let linear = shelbi_state::load_project("alpha").unwrap().issue_tracker.linear.unwrap();
    assert!(!linear.has_legacy_filters(), "{linear:?}");
    assert_eq!((linear.rules.len(), linear.rules[0].enabled), (1, false));
    assert!(!s.drawn("board-rules-older-filters"), "they're rules now");
    assert!(s.drawn("board-rules-footnote"), "and the save says so");
}

#[gpui::test]
fn the_issues_page_stacks_its_trackers_and_the_arrows_move_between_them(cx: &mut TestAppContext) {
    let _home = Home::with_project("issues-stacked", "alpha");
    let mut s = Settings::open_issues(cx);
    let page = s.issues();
    let section = s.read(|_, cx| page.read(cx).tracker());
    s.update(|_, _, cx| section.update(cx, |t, _| t.set_service(recording_service(Arc::new(Mutex::new(Vec::new()))))));

    // One full-width card under another, a gap between, each description on
    // one line (the cards are as tall as each other, and short).
    let list = s.bounds("tracker-choices").unwrap();
    let cards = ["tracker-choice-local", "tracker-choice-github", "tracker-choice-linear"].map(|c| s.bounds(c).unwrap());
    for (card, next) in cards.iter().zip(&cards[1..]) {
        assert!(card.bottom() < next.top(), "stacked, with a gap: {card:?} {next:?}");
        assert_eq!(card.size.height, next.size.height, "the same height");
    }
    for card in &cards {
        assert_eq!((card.left(), card.size.width), (list.left(), list.size.width), "full width: {card:?} in {list:?}");
        assert!(card.size.height < px(70.0), "one line of description: {card:?}");
    }

    // A click gives the list the keyboard; ↓ and ↑ move the pick.
    let tracker = |s: &mut Settings| s.read(|_, cx| section.read(cx).form().tracker());
    s.click("tracker-choice-local");
    assert!(s.drawn("tracker-choice-local-dot"));
    s.key("down");
    assert_eq!(tracker(&mut s), shelbi_app::new_project::Tracker::Github);
    assert!(s.drawn("tracker-choice-github-dot"));
    s.key("up");
    assert_eq!(tracker(&mut s), shelbi_app::new_project::Tracker::FileSystem);
    assert!(s.drawn("tracker-choice-local-dot"));
}

#[gpui::test]
fn a_linear_managed_catalog_is_read_only_but_its_categories_and_sync_now(cx: &mut TestAppContext) {
    let home = Home::with_project("page-managed", "alpha");
    crate::views::workflows_state::fixture::write_linear_project(&home.root.join("projects"), "alpha");
    let mut s = Settings::open_workflows(cx);
    assert!(s.drawn("statuses-managed") && s.drawn("statuses-sync"));
    assert!(!s.drawn("statuses-new") && !s.drawn("statuses-edit-yaml"));
    assert!(s.drawn("status-row-todo") && s.drawn("status-name-todo"));
    assert!(!s.drawn("status-handle-todo") && !s.drawn("status-delete-todo"), "no reorder, no delete");
    let page = s.workflows();
    assert!(s.read(|_, cx| page.read(cx).name_field("todo").is_none()), "no rename field");

    // The category still saves.
    s.click("status-category-review");
    s.click("status-category-review-option-2");
    s.saved();
    assert_eq!(config().status("review").unwrap().category, shelbi_core::StatusCategory::Active);
    assert!(home.read("statuses.yaml").contains("managed_by: linear"));

    // Sync now runs the tracker's sync and says what it did.
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = runs.clone();
    s.update(|_, _, cx| {
        page.update(cx, |p, _| {
            p.set_sync(Arc::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                StatusSync::Synced("6 statuses from the Linear team".into())
            }))
        })
    });
    s.click("statuses-sync");
    s.saved();
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(s.drawn("statuses-sync-note"));
}

// ---- Edit YAML in the ⋮ menus (`dt-workflow-edit-yaml`) ---------------------

use crate::views::external_edit::tests::opened;

impl Settings {
    /// Another app takes the front (the user's editor), then this window
    /// comes back.
    fn come_back(&mut self) {
        self.h.cx.deactivate_window();
        self.h.cx.update(|window, _| window.activate_window());
        self.saved();
    }

    /// Whether `first`'s item sits above `second`'s in the open menu.
    fn above(&mut self, first: &'static str, second: &'static str) -> bool {
        self.bounds(first).unwrap().bottom() <= self.bounds(second).unwrap().top()
    }

    fn page_description(&self, name: &str) -> Option<String> {
        let page = self.workflows();
        self.read(|_, cx| {
            let w = page.read(cx).state().workflows().into_iter().find(|w| w.name == name);
            w.and_then(|w| w.description)
        })
    }
}

#[gpui::test]
fn edit_yaml_on_a_workflow_row_opens_its_file_and_the_page_rereads_it(cx: &mut TestAppContext) {
    let home = Home::with_project("page-edit-yaml", "alpha");
    let file = home.workflows().join("task.yaml");
    let mut s = Settings::open_workflows(cx);
    s.click("workflow-more-task");
    assert!(s.above("workflow-edit-yaml-task", "workflow-duplicate-task"), "Edit YAML comes first");
    s.click("workflow-edit-yaml-task");
    s.saved();
    assert_eq!(opened(&file), 1, "the workflow's file, in the editor");
    assert!(!s.drawn("workflow-menu"), "the menu closes");
    assert!(s.edited().is_empty(), "the workflow editor stays shut");

    // The hand edit shows once the window is back in front.
    let edited = home.read("task.yaml").replace("Branch work with a review gate.", "Edited by hand.");
    std::fs::write(&file, edited).unwrap();
    assert_eq!(s.page_description("task").as_deref(), Some("Branch work with a review gate."));
    s.come_back();
    assert_eq!(s.page_description("task").as_deref(), Some("Edited by hand."));
}

#[gpui::test]
fn a_broken_workflow_file_still_offers_edit_yaml(cx: &mut TestAppContext) {
    let home = Home::with_project("page-broken-yaml", "alpha");
    let file = home.workflows().join("broken.yaml");
    std::fs::write(&file, "name: broken\nstatuses: [\n").unwrap();
    let mut s = Settings::open_workflows(cx);
    assert!(s.drawn("workflow-row-broken") && s.drawn("workflow-more-broken"));
    s.click("workflow-more-broken");
    assert!(s.drawn("workflow-edit-yaml-broken"));
    assert!(!s.drawn("workflow-duplicate-broken") && !s.drawn("workflow-delete-broken"), "Edit YAML only");
    s.click("workflow-edit-yaml-broken");
    s.saved();
    assert_eq!(opened(&file), 1);

    // Fixed by hand: back in front, it's a workflow like the others.
    std::fs::write(&file, crate::views::workflows_state::fixture::SUBTASK.replace("name: subtask", "name: broken")).unwrap();
    s.come_back();
    assert!(s.page_description("broken").is_some(), "the fixed file reads as a workflow");
    assert!(s.drawn("workflow-edit-broken"), "and can be edited here");
}

// ---- The workflow editor (`dt-wf-editor-form`) ------------------------------

use crate::views::workflow_editor::WorkflowEditor;
use crate::views::workflow_editor_state::{Change, Field, ReviewMode};

impl Settings {
    /// Settings ▸ Workflows with workflow `name` open in the editor (by
    /// its row's edit button), on its Form.
    fn open_editor(cx: &mut TestAppContext, name: &'static str) -> Settings {
        let mut s = Settings::open_builder(cx, name);
        s.click("workflow-editor-mode-form");
        assert!(s.drawn("workflow-form"), "the Form shows");
        s
    }

    /// [`Settings::open_editor`], left on the Builder it opens on.
    fn open_builder(cx: &mut TestAppContext, name: &'static str) -> Settings {
        let mut s = Settings::open_workflows(cx);
        let selector: &'static str = Box::leak(format!("workflow-edit-{name}").into_boxed_str());
        s.click(selector);
        assert!(s.drawn("workflow-editor"), "the editor opened");
        s
    }

    fn editor(&self) -> Option<Entity<WorkflowEditor>> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).editor(),
            _ => None,
        })
    }

    /// Scroll the editor's form until `selector` is near its top, so what
    /// opens under it (a menu, a row's details) is in the window too.
    fn raise(&mut self, selector: &'static str) {
        let target = self.bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).top();
        let top = self.bounds("workflow-form").expect("the Form shows").top();
        self.edit(|e, _, cx| {
            e.offscreen_scroll_to(f32::from(target - top) - 40.0);
            cx.notify();
        });
        self.settle();
    }

    fn edit(&mut self, f: impl FnOnce(&mut WorkflowEditor, &mut Window, &mut Context<WorkflowEditor>)) {
        let editor = self.editor().expect("the editor is open");
        self.update(|_, window, cx| editor.update(cx, |e, cx| f(e, window, cx)));
        self.settle();
    }

    fn dirty(&self) -> bool {
        let editor = self.editor().expect("the editor is open");
        self.read(|_, cx| editor.read(cx).state().is_some_and(|s| s.is_dirty()))
    }

    fn error_at(&self, field: Field) -> Option<String> {
        let editor = self.editor().expect("the editor is open");
        self.read(|_, cx| editor.read(cx).state().and_then(|s| s.error_at(&field)).map(str::to_string))
    }

    fn title(&mut self) -> String {
        let editor = self.editor().expect("the editor is open");
        self.read(|_, cx| editor.read(cx).state().map(|s| s.name().to_string()).unwrap_or_default())
    }

    /// The selector of agent `agent`'s option in status `status`'s Agent
    /// Select (its agents in order, then None).
    fn agent_option(&self, status: &str, agent: &str) -> &'static str {
        let editor = self.editor().expect("the editor is open");
        let ix = self.read(|_, cx| editor.read(cx).state().unwrap().agents().iter().position(|a| a == agent)).expect("an agent");
        Box::leak(format!("workflow-agent-{status}-option-{ix}").into_boxed_str())
    }

    /// The selector of status `id`'s option in Select `workflow-<select>`
    /// (the workflow's statuses, in order).
    fn status_option(&self, select: &str, id: &str) -> &'static str {
        let editor = self.editor().expect("the editor is open");
        let ix = self
            .read(|_, cx| editor.read(cx).state().unwrap().workflow().statuses.iter().position(|s| s.id == id))
            .expect("a status");
        Box::leak(format!("workflow-{select}-option-{ix}").into_boxed_str())
    }

    /// The draft's description.
    fn draft_description(&self) -> Option<String> {
        let editor = self.editor().expect("the editor is open");
        self.read(|_, cx| editor.read(cx).state().and_then(|s| s.workflow().description.clone()))
    }

    /// Type `text` into `input` as the user would: the field focused and
    /// emptied, then the text typed (a typed edit, not a set value).
    fn type_into(&mut self, input: Entity<gpui_kit::component::input::InputState>, text: &str) {
        self.update(|_, window, cx| {
            let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
            window.focus(&focus, cx);
            input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        });
        self.h.cx.simulate_input(text);
        self.settle();
    }
}

fn on_disk(name: &str) -> shelbi_core::Workflow {
    config().workflow(name).unwrap().clone()
}

#[gpui::test]
fn the_editor_takes_the_window_without_the_sidebar(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-shell", "alpha");
    let mut s = Settings::open_editor(cx, "task");
    assert!(!s.drawn("column-settings") && !s.drawn("leading-column"), "no sidebar");
    let titlebar = s.bounds("workflow-editor-titlebar").unwrap();
    assert_eq!((titlebar.top(), titlebar.size.height), (px(0.0), px(52.0)), "the window's top row");
    let back = s.bounds("workflow-editor-back").unwrap();
    assert_eq!(back.left(), px(sidebar::BESIDE_TRAFFIC_LIGHTS), "beside the traffic lights");
    assert!(
        f32::from(back.left()) - sidebar::TRAFFIC_LIGHTS_RIGHT >= 12.0,
        "a clear gap from the zoom button: {:?}",
        back.left()
    );
    let middle = back.top() + back.size.height / 2.0;
    assert_eq!(middle, px(sidebar::TITLEBAR_CENTER_Y), "centered on the traffic lights");
    assert!(s.drawn("workflow-editor-default-badge"), "Task is the default");
    assert!(s.drawn("workflow-editor-save") && !s.drawn("workflow-editor-discard"), "nothing to discard yet");
    assert!(s.drawn("workflow-form") && s.drawn("workflow-statuses-table"));
    for id in ["backlog", "todo", "in-progress", "review", "done", "canceled"] {
        let selector: &'static str = Box::leak(format!("workflow-status-row-{id}").into_boxed_str());
        assert!(s.drawn(selector), "{id}");
    }
    assert!(s.drawn("workflow-transition-row-0"));

    // Builder draws the same draft; Form comes back.
    s.click("workflow-editor-mode-builder");
    assert!(s.drawn("workflow-builder") && !s.drawn("workflow-form"));
    s.click("workflow-editor-mode-form");
    assert!(s.drawn("workflow-form"));

    // ⌘N doesn't switch pages under it; Back returns to the page, the
    // sidebar with it.
    s.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    assert!(s.drawn("workflow-editor"));
    s.click("workflow-editor-back");
    assert!(!s.drawn("workflow-editor") && s.drawn("settings-workflows") && s.drawn("column-settings"));
    assert_eq!(s.page(), Some(SettingsPage::Workflows));
}

#[gpui::test]
fn edits_wait_for_save_and_discard_reverts_them(cx: &mut TestAppContext) {
    let home = Home::with_project("ed-save", "alpha");
    let before = home.read("task.yaml");
    let mut s = Settings::open_editor(cx, "task");

    // An owner from its Select: dirty, nothing written.
    s.click("workflow-owner-backlog-button");
    assert!(s.drawn("workflow-owner-backlog-menu"));
    s.click("workflow-owner-backlog-option-1");
    assert!(s.dirty() && s.drawn("workflow-editor-discard"));
    assert_eq!(home.read("task.yaml"), before);

    // Discard reverts it.
    s.click("workflow-editor-discard");
    assert!(!s.dirty() && !s.drawn("workflow-editor-discard"));

    // A description typed, then saved: written with the file's comments.
    let field = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).description_field(),
        _ => unreachable!(),
    });
    s.type_into(field, "Branch work, reviewed.");
    assert!(s.dirty());
    s.click("workflow-editor-save");
    s.saved();
    assert!(!s.dirty());
    assert_eq!(on_disk("task").description.as_deref(), Some("Branch work, reviewed."));
    let text = home.read("task.yaml");
    assert!(text.contains("## Statuses run left to right."), "{text}");
}

#[gpui::test]
fn leaving_with_unsaved_edits_asks_to_save_or_discard(cx: &mut TestAppContext) {
    let home = Home::with_project("ed-leave", "alpha");
    let before = home.read("subtask.yaml");
    let mut s = Settings::open_editor(cx, "subtask");
    s.edit(|e, window, cx| e.make(Change::InitialStatus("todo".into()), window, cx));

    // Esc asks; Cancel stays with the edits.
    s.h.focus_window();
    s.key("escape");
    assert!(s.drawn("workflow-leave-prompt"));
    s.click("workflow-leave-cancel");
    assert!(!s.drawn("workflow-leave-prompt") && s.drawn("workflow-editor") && s.dirty());

    // Back asks; Discard leaves without writing.
    s.click("workflow-editor-back");
    assert!(s.drawn("workflow-leave-prompt"));
    s.click("workflow-leave-discard");
    assert!(!s.drawn("workflow-editor"));
    assert_eq!(home.read("subtask.yaml"), before);

    // Save writes, then leaves.
    s.click("workflow-edit-subtask");
    s.edit(|e, window, cx| e.make(Change::InitialStatus("todo".into()), window, cx));
    s.click("workflow-editor-back");
    s.click("workflow-leave-save");
    s.saved();
    assert!(!s.drawn("workflow-editor"));
    assert_eq!(on_disk("subtask").initial_status.as_deref(), Some("todo"));

    // Nothing unsaved: Esc just goes.
    s.click("workflow-edit-subtask");
    s.h.focus_window();
    s.key("escape");
    assert!(!s.drawn("workflow-editor") && !s.drawn("workflow-leave-prompt"));
}

#[gpui::test]
fn statuses_and_transitions_edit_from_their_controls(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-rows", "alpha");
    let mut s = Settings::open_editor(cx, "task");

    // A refused owner shows in its row; the draft is as it was.
    s.click("workflow-owner-done-button");
    s.click("workflow-owner-done-option-1");
    assert!(s.drawn("workflow-status-error-done"));
    assert!(!s.dirty());
    // Its agent first, then the owner.
    s.click("workflow-agent-done-button");
    s.click(s.agent_option("done", "review"));
    s.click("workflow-owner-done-button");
    s.click("workflow-owner-done-option-1");
    assert!(!s.drawn("workflow-status-error-done"));

    // Tags typed into a row's field.
    let tags = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).tags_field("done").unwrap(),
        _ => unreachable!(),
    });
    s.type_into(tags, "mac, gpu");

    // Reorder by a drop, remove a status.
    s.edit(|e, window, cx| e.drop_on("canceled", "backlog", window, cx));
    s.click("workflow-status-delete-todo");

    // An action added from a row's +, another moved earlier and removed.
    s.raise("workflow-add-action-0");
    s.click("workflow-add-action-0");
    assert!(s.drawn("workflow-add-action-menu"));
    s.click("workflow-add-action-0-merge");
    s.click("workflow-action-0-2");
    s.click("workflow-action-0-2-earlier");
    s.click("workflow-action-0-0");
    s.click("workflow-action-0-0-remove");
    // A transition's endpoint from its Select.
    s.click("workflow-transition-to-2-button");
    s.click(s.status_option("transition-to-2", "done"));

    s.click("workflow-editor-save");
    s.saved();
    let w = on_disk("task");
    let ids: Vec<_> = w.statuses.iter().map(|st| st.id.as_str()).collect();
    assert_eq!(ids, ["canceled", "backlog", "in-progress", "review", "done"]);
    let done = w.status("done").unwrap();
    assert_eq!((done.owner, done.agent.as_deref()), (shelbi_core::Owner::Agent, Some("review")));
    assert_eq!(done.tags, ["mac", "gpu"]);
    let ts = w.transitions.unwrap();
    use shelbi_core::TransitionAction::*;
    assert_eq!(ts[0].actions, [Merge, OpenPr]);
    assert_eq!((ts[2].from.as_str(), ts[2].to.as_str()), ("in-progress", "done"));
}

#[gpui::test]
fn details_and_lower_sections_show_their_errors_inline(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-details", "alpha");
    let mut s = Settings::open_editor(cx, "task");

    // Details open under the row: Target branch and URL, no Run fields.
    s.raise("workflow-add-action-0");
    s.click("workflow-transition-details-0");
    assert!(s.drawn("workflow-details") && s.drawn("workflow-details-target") && s.drawn("workflow-details-url"));
    assert!(!s.drawn("workflow-script-timeout"), "Run script holds those");
    s.click("workflow-transition-details-0");
    assert!(!s.drawn("workflow-details"), "the button closes them");

    // Run script's editor under the row; a bad timeout shows there.
    s.click("workflow-add-action-0");
    s.click("workflow-add-action-0-run-script");
    assert!(s.drawn("workflow-script"));
    let timeout = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).script_timeout_field().unwrap(),
        _ => unreachable!(),
    });
    s.type_into(timeout.clone(), "soon");
    assert!(s.error_at(Field::Transition(0)).is_some_and(|e| e.contains("whole number")));
    assert!(s.drawn("workflow-transition-error-0"));
    s.type_into(timeout, "120");
    assert_eq!(s.error_at(Field::Transition(0)), None);
    s.click("workflow-script-done");
    assert!(!s.drawn("workflow-script"), "Done closes it");
    assert!(s.drawn("workflow-script-0"), "a timeout alone is a Run script");
    s.click("workflow-script-0");
    s.click("workflow-script-0-remove");
    assert!(!s.drawn("workflow-script-0"));

    // Git: a templated base branch needs a required field.
    let base = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).base_branch_field(),
        _ => unreachable!(),
    });
    s.type_into(base, "feature/{{feature}}");
    assert!(s.error_at(Field::Git).is_some_and(|e| e.contains("required task field")));

    // Review: Run the branch without a serve command is held at Save.
    s.edit(|e, window, cx| e.make(Change::ReviewMode(ReviewMode::Serve), window, cx));
    s.edit(|e, window, cx| e.save(window, cx));
    s.saved();
    assert!(s.error_at(Field::Review).is_some_and(|e| e.contains("starts the server")));
    assert!(on_disk("task").review.is_none(), "nothing written");
    assert!(on_disk("task").transitions.unwrap()[0].ready_timeout.is_none());
}

#[gpui::test]
fn the_more_menu_sets_default_duplicates_and_deletes(cx: &mut TestAppContext) {
    let home = Home::with_project("ed-more", "alpha");
    let mut s = Settings::open_editor(cx, "subtask");
    assert!(!s.drawn("workflow-editor-default-badge"));
    s.click("workflow-editor-more");
    s.click("workflow-editor-set-default");
    assert!(s.drawn("workflow-editor-default-badge") && s.dirty());
    s.click("workflow-editor-save");
    s.saved();
    assert_eq!(config().default_workflow(), "subtask");

    // Duplicate: the copy opens in the editor.
    s.click("workflow-editor-more");
    s.click("workflow-editor-duplicate");
    s.saved();
    assert_eq!(s.title(), "subtask-copy");
    assert!(home.workflows().join("subtask-copy.yaml").exists());

    // Delete the copy, confirmed: back to the page, its file gone.
    s.click("workflow-editor-more");
    s.click("workflow-editor-delete");
    assert!(s.drawn("workflow-delete-confirm"), "asks first");
    assert!(home.workflows().join("subtask-copy.yaml").exists());
    s.click("workflow-delete-confirm-confirm");
    s.saved();
    assert!(!s.drawn("workflow-editor"));
    assert!(!home.workflows().join("subtask-copy.yaml").exists());
}

#[gpui::test]
fn manage_project_statuses_returns_to_the_page(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-manage", "alpha");
    let mut s = Settings::open_editor(cx, "task");
    s.click("workflow-manage-statuses");
    s.saved();
    assert!(!s.drawn("workflow-editor") && s.drawn("statuses-table") && s.drawn("column-settings"));
    assert_eq!(s.page(), Some(SettingsPage::Workflows));
}

#[gpui::test]
fn edit_yaml_in_the_editor_asks_about_unsaved_edits_first(cx: &mut TestAppContext) {
    let home = Home::with_project("ed-edit-yaml", "alpha");
    let file = home.workflows().join("subtask.yaml");
    let before = home.read("subtask.yaml");
    let mut s = Settings::open_editor(cx, "subtask");
    s.click("workflow-editor-more");
    assert!(s.above("workflow-editor-edit-yaml", "workflow-editor-duplicate"), "Edit YAML comes first");

    // Nothing unsaved: it opens at once.
    s.click("workflow-editor-edit-yaml");
    s.saved();
    assert_eq!(opened(&file), 1);
    assert!(!s.drawn("workflow-leave-prompt") && !s.drawn("workflow-editor-menu"));

    // Unsaved edits: it asks. Cancel opens nothing and keeps them.
    s.edit(|e, window, cx| e.make(Change::InitialStatus("todo".into()), window, cx));
    s.click("workflow-editor-more");
    s.click("workflow-editor-edit-yaml");
    assert!(s.drawn("workflow-leave-prompt"));
    s.click("workflow-leave-cancel");
    s.saved();
    assert_eq!(opened(&file), 1);
    assert!(s.dirty() && s.drawn("workflow-editor"));

    // Discard reverts, then opens.
    s.click("workflow-editor-more");
    s.click("workflow-editor-edit-yaml");
    s.click("workflow-leave-discard");
    s.saved();
    assert_eq!(opened(&file), 2);
    assert!(!s.dirty() && s.drawn("workflow-editor"), "still editing, the draft clean");
    assert_eq!(home.read("subtask.yaml"), before);

    // Save writes, then opens.
    s.edit(|e, window, cx| e.make(Change::InitialStatus("todo".into()), window, cx));
    s.click("workflow-editor-more");
    s.click("workflow-editor-edit-yaml");
    s.click("workflow-leave-save");
    s.saved();
    assert_eq!(opened(&file), 3);
    assert_eq!(on_disk("subtask").initial_status.as_deref(), Some("todo"));
    assert!(!s.dirty() && s.drawn("workflow-editor"));
}

#[gpui::test]
fn the_editor_rereads_a_clean_draft_on_return_and_keeps_a_dirty_one(cx: &mut TestAppContext) {
    let home = Home::with_project("ed-yaml-return", "alpha");
    let file = home.workflows().join("subtask.yaml");
    let original = "Focused work that merges back into a parent task.";
    let hand_edit = |text: &str| {
        let edited = home.read("subtask.yaml").replace(original, text);
        std::fs::write(&file, edited).unwrap();
    };
    let mut s = Settings::open_editor(cx, "subtask");
    let description = |s: &Settings| s.draft_description();

    // A clean draft takes the hand edit once the window is back in front.
    s.click("workflow-editor-more");
    s.click("workflow-editor-edit-yaml");
    s.saved();
    hand_edit("Edited by hand.");
    assert_eq!(description(&s).as_deref(), Some(original), "not before");
    s.come_back();
    assert_eq!(description(&s).as_deref(), Some("Edited by hand."));
    assert!(!s.dirty());
    assert_eq!(opened(&file), 1);

    // A draft edited meanwhile is kept, and its save won't overwrite a
    // second hand edit.
    s.click("workflow-editor-more");
    s.click("workflow-editor-edit-yaml");
    s.saved();
    s.edit(|e, window, cx| e.make(Change::InitialStatus("todo".into()), window, cx));
    let edited = home.read("subtask.yaml").replace("Edited by hand.", "Edited twice.");
    std::fs::write(&file, &edited).unwrap();
    s.come_back();
    assert!(s.dirty(), "the draft is kept");
    assert_eq!(description(&s).as_deref(), Some("Edited by hand."));
    s.click("workflow-editor-save");
    s.saved();
    assert!(s.error_at(Field::Save).unwrap().starts_with("Changed on disk"));
    assert_eq!(home.read("subtask.yaml"), edited, "the hand edit stands");
}

#[gpui::test]
fn a_rename_waits_for_save_and_a_taken_name_shows_at_the_field(cx: &mut TestAppContext) {
    let home = Home::with_project("ed-rename", "alpha");
    let mut s = Settings::open_editor(cx, "subtask");
    let name = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).name_field(),
        _ => unreachable!(),
    });
    s.type_into(name.clone(), "task");
    assert!(s.dirty());
    s.click("workflow-editor-save");
    s.saved();
    assert!(s.drawn("workflow-name-error"));
    assert!(home.workflows().join("subtask.yaml").exists());

    s.type_into(name, "child");
    assert!(!s.drawn("workflow-name-error"), "typing clears it");
    s.click("workflow-editor-save");
    s.saved();
    assert_eq!(s.title(), "child");
    assert!(home.workflows().join("child.yaml").exists() && !home.workflows().join("subtask.yaml").exists());
}


// ---- The workflow editor's Builder (`dt-wf-editor-builder`) -----------------

use crate::views::workflow_builder_state::Selection;
use crate::views::workflow_editor_state::Mode;
use gpui::{Modifiers, MouseButton, Point, ScrollDelta, ScrollWheelEvent, TouchPhase};

impl Settings {
    fn center(&mut self, selector: &'static str) -> Point<Pixels> {
        self.reveal(selector);
        self.bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).center()
    }

    fn mouse_move(&mut self, at: Point<Pixels>, held: bool) {
        self.h.cx.simulate_mouse_move(at, held.then_some(MouseButton::Left), Modifiers::none());
        self.settle();
    }

    fn mouse_down(&mut self, at: Point<Pixels>) {
        self.h.cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        self.settle();
    }

    fn mouse_up(&mut self, at: Point<Pixels>) {
        self.h.cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
        self.settle();
    }

    fn scroll(&mut self, at: Point<Pixels>, dx: f32, dy: f32, modifiers: Modifiers) {
        self.h.cx.simulate_event(ScrollWheelEvent {
            position: at,
            delta: ScrollDelta::Pixels(gpui::point(px(dx), px(dy))),
            modifiers,
            touch_phase: TouchPhase::Moved,
        });
        self.settle();
    }

    fn selection(&self) -> Option<Selection> {
        let editor = self.editor().expect("the editor is open");
        self.read(|_, cx| editor.read(cx).builder_selection())
    }

    fn draft(&self) -> shelbi_core::Workflow {
        let editor = self.editor().expect("the editor is open");
        self.read(|_, cx| editor.read(cx).state().unwrap().workflow().clone())
    }
}

#[gpui::test]
fn the_builder_draws_the_workflows_statuses_and_transitions(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-draw", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    assert!(s.drawn("workflow-builder") && s.drawn("builder-toolbar") && !s.drawn("workflow-form"), "opens on the Builder");
    for id in ["backlog", "todo", "in-progress", "review", "done", "canceled"] {
        let selector: &'static str = Box::leak(format!("builder-node-{id}").into_boxed_str());
        let b = s.bounds(selector).unwrap_or_else(|| panic!("{id}'s node"));
        assert_eq!((b.size.width, b.size.height), (px(216.0), px(88.0)), "{id} at 100%");
    }
    // The frame's arrangement: Review beside In Progress, Done under it,
    // Canceled at the top right.
    let (ip, review, done, canceled) = (
        s.bounds("builder-node-in-progress").unwrap(),
        s.bounds("builder-node-review").unwrap(),
        s.bounds("builder-node-done").unwrap(),
        s.bounds("builder-node-canceled").unwrap(),
    );
    assert_eq!(review.top(), ip.top());
    assert_eq!(review.left() - ip.right(), px(168.0));
    assert_eq!(done.left(), review.left());
    assert_eq!(done.top() - review.bottom(), px(120.0), "the labeled gap");
    assert_eq!(canceled.top(), s.bounds("builder-node-backlog").unwrap().top());
    // Every transition's label, the Initial badge on Backlog, the legend
    // and the hint; nothing selected, no inspector.
    for i in 0..4 {
        let selector: &'static str = Box::leak(format!("builder-edge-label-{i}").into_boxed_str());
        assert!(s.drawn(selector), "transition {i}'s label");
    }
    let badge = s.bounds("builder-initial-badge").unwrap();
    assert!(s.bounds("builder-node-backlog").unwrap().contains(&badge.center()));
    assert!(s.drawn("builder-legend") && s.drawn("builder-canvas-hint"));
    assert!(!s.drawn("builder-inspector"));
}

#[gpui::test]
fn the_builder_lays_statuses_out_in_the_catalogs_order(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-catalog", "alpha");
    let mut s = Settings::open_workflows(cx);
    let page = s.workflows();
    let nodes = |s: &mut Settings| {
        ["backlog", "todo", "in-progress", "review", "done", "canceled"].map(|id| {
            let selector: &'static str = Box::leak(format!("builder-node-{id}").into_boxed_str());
            s.bounds(selector).unwrap()
        })
    };
    // Review made a Done status: within the category, the catalog's order,
    // Review beside In Progress and Done under it.
    s.click("status-category-review");
    s.click("status-category-review-option-4");
    s.saved();
    s.click("workflow-edit-task");
    let [_, _, ip, review, done, _] = nodes(&mut s);
    assert_eq!((review.top(), done.left()), (ip.top(), review.left()));
    assert_eq!(done.top() - review.bottom(), px(120.0), "Done under Review");

    // Done moved above Review in the catalog: the Builder re-lays.
    s.click("workflow-editor-back");
    s.update(|_, window, cx| page.update(cx, |p, cx| p.drop_on("done", "review", window, cx)));
    s.saved();
    s.click("workflow-edit-task");
    let [_, _, ip, review, done, _] = nodes(&mut s);
    assert_eq!((done.top(), review.left()), (ip.top(), done.left()));
    assert_eq!(review.top() - done.bottom(), px(120.0), "Review under Done");

    // The workflow's own list order moves nothing.
    let before = nodes(&mut s);
    s.edit(|e, window, cx| e.make(Change::MoveStatus { id: "backlog".into(), index: 5 }, window, cx));
    assert_eq!(s.draft().statuses.last().map(|st| st.id.as_str()), Some("backlog"));
    assert_eq!(nodes(&mut s), before);
}

#[gpui::test]
fn selecting_a_status_edits_it_in_the_inspector_and_the_form_sees_it(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-status", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    s.click("builder-node-review");
    assert_eq!(s.selection(), Some(Selection::Status("review".into())));
    assert!(s.drawn("builder-inspector") && s.drawn("builder-status-category"));
    assert!(!s.drawn("builder-canvas-hint"), "the frame drops the hint once something is selected");
    // Its outgoing transitions: Done and Canceled.
    assert!(s.drawn("builder-outgoing-1") && s.drawn("builder-outgoing-3") && !s.drawn("builder-outgoing-0"));

    // Owner and agent from their pickers, Set as initial.
    s.click("builder-owner-review");
    s.click("builder-owner-review-agent");
    s.click("builder-set-initial");
    let w = s.draft();
    assert_eq!(w.status("review").unwrap().owner, shelbi_core::Owner::Agent);
    assert_eq!(w.initial_status.as_deref(), Some("review"));
    assert!(s.dirty());

    // Its tags field is the Form's: typed here, it's there.
    let tags = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).tags_field("review").unwrap(),
        _ => unreachable!(),
    });
    s.type_into(tags.clone(), "review, gpu");
    assert_eq!(s.draft().status("review").unwrap().tags, ["review", "gpu"]);
    s.click("workflow-editor-mode-form");
    assert!(s.drawn("workflow-tags-review"));
    assert_eq!(s.read(|_, cx| tags.read(cx).value().to_string()), "review, gpu");

    // An edit in the Form shows in the Builder.
    s.click("workflow-agent-done-button");
    s.click(s.agent_option("done", "review"));
    s.click("workflow-editor-mode-builder");
    s.click("builder-node-done");
    assert_eq!(s.draft().status("done").unwrap().agent.as_deref(), Some("review"));

    // The Status picker moves the selection; Remove from workflow removes.
    s.click("builder-status");
    s.click("builder-status-canceled");
    assert_eq!(s.selection(), Some(Selection::Status("canceled".into())));
    s.click("builder-remove-status");
    assert!(s.draft().status("canceled").is_none());
    assert_eq!(s.selection(), None);
    assert!(!s.drawn("builder-node-canceled"));

    // Add status puts it back (from the catalog) and selects it.
    s.click("builder-add-status");
    s.click("builder-add-status-canceled");
    assert!(s.draft().status("canceled").is_some());
    assert_eq!(s.selection(), Some(Selection::Status("canceled".into())));

    // Close deselects.
    s.click("builder-inspector-close");
    assert!(!s.drawn("builder-inspector"));

    s.click("workflow-editor-save");
    s.saved();
    let w = on_disk("task");
    assert_eq!(w.initial_status.as_deref(), Some("review"));
    assert_eq!(w.status("review").unwrap().tags, ["review", "gpu"]);
    assert_eq!(w.statuses.last().unwrap().id, "canceled");
}

#[gpui::test]
fn dragging_a_handle_onto_a_status_draws_a_transition(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-drag", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    // Hover In Progress: its handles show.
    let ip = s.center("builder-node-in-progress");
    s.mouse_move(ip, false);
    assert!(s.drawn("builder-handle-in-progress-bottom"));
    assert!(!s.drawn("builder-handle-review-top"), "only the hovered node's");

    // Press its bottom handle and drag over Done.
    let handle = s.center("builder-handle-in-progress-bottom");
    s.mouse_down(handle);
    assert!(matches!(s.selection(), Some(Selection::Draw(_))));
    assert!(s.drawn("builder-inspector") && s.drawn("builder-destination-none"));
    let done = s.center("builder-node-done");
    s.mouse_move(done, true);
    assert!(s.drawn("builder-destination") && s.drawn("builder-drawing-label"));
    assert!(s.drawn("builder-handle-done-left"), "the destination's handles show");
    s.mouse_up(done);

    // New transition: both ends, no actions yet.
    let Some(Selection::New(n)) = s.selection() else { panic!("a new transition") };
    assert_eq!((n.from.as_str(), n.to.as_str()), ("in-progress", "done"));
    s.click("builder-new-add-action");
    s.click("builder-new-add-action-push_branch");
    s.click("builder-new-add-action");
    s.click("builder-new-add-action-merge");
    assert_eq!(s.draft().transitions.as_ref().unwrap().len(), 4, "not in the draft until Add transition");
    s.click("builder-new-add");

    // In the draft, selected, with the note.
    let ts = s.draft().transitions.unwrap();
    assert_eq!(ts.len(), 5);
    use shelbi_core::TransitionAction::*;
    assert_eq!((ts[4].from.as_str(), ts[4].to.as_str(), ts[4].actions.as_slice()), ("in-progress", "done", &[PushBranch, Merge][..]));
    assert_eq!(s.selection(), Some(Selection::Transition { index: 4, added: true }));
    assert!(s.drawn("builder-transition-added") && s.drawn("builder-edge-label-4"));

    s.click("workflow-editor-save");
    s.saved();
    assert_eq!(on_disk("task").transitions.unwrap().len(), 5);
}

impl Settings {
    /// `out` points (on screen) beyond the middle of In Progress's `side`:
    /// its handle's outer half, past the node's edge.
    fn past_handle(&mut self, side: &'static str, out: f32) -> Point<Pixels> {
        let selector: &'static str = Box::leak(format!("builder-handle-in-progress-{side}").into_boxed_str());
        let c = self.center(selector);
        let out = px(out);
        match side {
            "top" => gpui::point(c.x, c.y - out),
            "right" => gpui::point(c.x + out, c.y),
            "bottom" => gpui::point(c.x, c.y + out),
            _ => gpui::point(c.x - out, c.y),
        }
    }

    /// Hover In Progress, then move out onto `side`'s handle `out` points
    /// past the node's edge.
    fn onto_handle(&mut self, side: &'static str, out: f32) -> Point<Pixels> {
        let ip = self.center("builder-node-in-progress");
        self.mouse_move(ip, false);
        let at = self.past_handle(side, out);
        self.mouse_move(at, false);
        at
    }

    fn drawing_from(&self) -> Option<(String, Option<crate::views::workflow_graph::Side>)> {
        match self.selection() {
            Some(Selection::Draw(d)) => Some((d.from, d.handle)),
            _ => None,
        }
    }
}

#[gpui::test]
fn a_handle_stays_hovered_past_the_nodes_edge_and_beats_the_edge_there(cx: &mut TestAppContext) {
    use crate::views::workflow_graph::Side;
    let _home = Home::with_project("bu-handle", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    // In Progress → Review leaves from In Progress's right side, where its
    // right handle sits. On the handle's outer half, past the node's edge:
    // the handles still show (they used to vanish, the hover being the
    // node's rect alone)...
    let at = s.onto_handle("right", 4.0);
    assert!(s.drawn("builder-handle-in-progress-right"), "still hovered past the node's edge");
    assert!(s.drawn("builder-handle-hot-in-progress-right"), "the hovered handle shows it");
    // ...and a press there draws, rather than selecting the transition
    // whose line starts under it.
    s.mouse_down(at);
    assert_eq!(s.drawing_from(), Some(("in-progress".into(), Some(Side::Right))));
    s.mouse_up(at);
    s.key("escape");
    s.key("escape");
    assert_eq!(s.selection(), None);

    // Every side, from inside the node out to the hit area's edge, without
    // the handles flickering off.
    for side in ["top", "right", "bottom", "left"] {
        let ip = s.center("builder-node-in-progress");
        s.mouse_move(ip, false);
        for out in [-4.0, 0.0, 4.0, 8.0, 11.0] {
            let at = s.past_handle(side, out);
            s.mouse_move(at, false);
            assert!(s.drawn("builder-handle-in-progress-bottom"), "{side} {out}: still hovered");
        }
    }
    // Well away, the hover goes.
    let at = s.past_handle("bottom", 40.0);
    s.mouse_move(at, false);
    assert!(!s.drawn("builder-handle-in-progress-bottom"));
}

#[gpui::test]
fn a_handles_hit_area_is_large_at_every_zoom(cx: &mut TestAppContext) {
    use crate::views::workflow_graph::Side;
    let _home = Home::with_project("bu-handle-zoom", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    for zoom in ["50", "100", "200"] {
        s.click("builder-zoom");
        let level: &'static str = Box::leak(format!("builder-zoom-{zoom}").into_boxed_str());
        s.click(level);
        // In Progress to the canvas's middle (a scroll pans by its delta).
        let (canvas, ip) = (s.center("builder-canvas"), s.center("builder-node-in-progress"));
        s.scroll(canvas, f32::from(canvas.x - ip.x), f32::from(canvas.y - ip.y), Modifiers::none());
        // 11pt out from the dot's middle, on screen, at any zoom: well past
        // the 5pt dot, inside the 24pt target.
        for (side, want) in [("bottom", Side::Bottom), ("right", Side::Right), ("top", Side::Top)] {
            let at = s.onto_handle(side, 11.0);
            s.mouse_down(at);
            assert_eq!(s.drawing_from(), Some(("in-progress".into(), Some(want))), "{side} at {zoom}%");
            s.mouse_up(at);
            s.key("escape");
            s.key("escape");
            assert_eq!(s.selection(), None);
        }
    }
}

#[gpui::test]
fn add_transition_then_a_click_picks_the_destination(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-add", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    s.click("builder-node-todo");
    s.click("builder-status-add-transition");
    assert!(matches!(s.selection(), Some(Selection::Draw(ref d)) if d.from == "todo"));
    assert!(s.drawn("builder-canvas-hint"), "the drawing's hint");
    // A click on the source itself isn't a destination.
    s.click("builder-node-todo");
    assert!(matches!(s.selection(), Some(Selection::Draw(_))));
    s.click("builder-node-in-progress");
    assert!(matches!(s.selection(), Some(Selection::New(_))));
    // Its To picker; then Cancel goes back to the status.
    s.click("builder-new-to");
    s.click("builder-new-to-review");
    assert!(matches!(s.selection(), Some(Selection::New(ref n)) if n.to == "review"));
    s.click("builder-new-cancel");
    assert_eq!(s.selection(), Some(Selection::Status("todo".into())));

    // A transition that already exists is refused in the panel.
    s.click("builder-node-in-progress");
    s.click("builder-add-transition");
    s.click("builder-node-review");
    s.click("builder-new-add");
    assert!(s.drawn("builder-new-error"));
    assert!(matches!(s.selection(), Some(Selection::New(_))), "still open to fix");
    assert_eq!(s.draft().transitions.unwrap().len(), 4);
    // Esc steps back: the new transition, then the status, then nothing.
    s.key("escape");
    assert_eq!(s.selection(), Some(Selection::Status("in-progress".into())));
    assert!(!s.drawn("builder-new-error"));
    s.key("escape");
    assert_eq!(s.selection(), None);
    assert!(s.drawn("workflow-editor"), "still in the editor");
}

#[gpui::test]
fn a_transition_panel_goes_back_to_the_status_it_came_from(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-back", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    let editor = s.editor().unwrap();
    let offset = |s: &Settings| s.read(|_, cx| editor.read(cx).inspector_offset());
    s.click("builder-node-review");
    assert!(!s.drawn("builder-inspector-back"), "a Status panel has nothing to go back to");
    // Scrolled down a little, then into an outgoing transition.
    let inspector = s.center("builder-inspector");
    s.scroll(inspector, 0.0, -40.0, Modifiers::none());
    let kept = offset(&s);
    assert!(kept.y < px(0.0), "the Status panel scrolled");
    s.click("builder-outgoing-1");
    assert_eq!(s.selection(), Some(Selection::Transition { index: 1, added: false }));
    assert_eq!(offset(&s).y, px(0.0), "the transition panel starts at the top");
    // ← leads the heading, left of the title.
    let back = s.bounds("builder-inspector-back").expect("the back button");
    let title = s.bounds("builder-inspector-title").unwrap();
    assert!(back.right() <= title.left() && back.left() < title.left());
    assert_eq!(back.size.width, px(28.0), "the app's back button");
    s.click("builder-inspector-back");
    assert_eq!(s.selection(), Some(Selection::Status("review".into())));
    assert_eq!(offset(&s), kept, "where the Status panel was");
    assert!(!s.drawn("builder-inspector-back"));

    // Esc takes the same path: the status, then nothing.
    s.click("builder-outgoing-3");
    s.key("escape");
    assert_eq!(s.selection(), Some(Selection::Status("review".into())));
    s.key("escape");
    assert_eq!(s.selection(), None);

    // Add transition: ← drops the drawing, then the new transition.
    s.click("builder-node-todo");
    s.click("builder-status-add-transition");
    assert!(matches!(s.selection(), Some(Selection::Draw(_))) && s.drawn("builder-inspector-back"));
    s.click("builder-inspector-back");
    assert_eq!(s.selection(), Some(Selection::Status("todo".into())));
    s.click("builder-status-add-transition");
    s.click("builder-node-in-progress");
    assert!(matches!(s.selection(), Some(Selection::New(_))) && s.drawn("builder-inspector-back"));
    s.click("builder-inspector-back");
    assert_eq!(s.selection(), Some(Selection::Status("todo".into())));
    assert_eq!(s.draft().transitions.unwrap().len(), 4, "nothing added");
    assert!(!s.dirty());

    // A transition picked on the canvas: no ←, and Esc deselects.
    s.click("builder-edge-label-1");
    assert_eq!(s.selection(), Some(Selection::Transition { index: 1, added: false }));
    assert!(!s.drawn("builder-inspector-back"));
    s.key("escape");
    assert_eq!(s.selection(), None);
}

#[gpui::test]
fn a_selected_transitions_actions_reorder_change_and_delete(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-transition", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    s.click("builder-edge-label-1");
    assert_eq!(s.selection(), Some(Selection::Transition { index: 1, added: false }));
    assert!(!s.drawn("builder-transition-added"));
    use shelbi_core::TransitionAction::*;
    // Push branch dragged after Merge; Merge becomes Close PR; Delete
    // branch added.
    s.drag_action("builder-action-1", 0, 1);
    assert_eq!(s.draft().transitions.unwrap()[1].actions, [Merge, PushBranch]);
    s.click("builder-action-1-0");
    s.click("builder-action-1-0-close_pr");
    s.click("builder-add-action");
    s.click("builder-add-action-delete_branch");
    s.click("builder-action-1-1-remove");
    assert_eq!(s.draft().transitions.unwrap()[1].actions, [ClosePr, DeleteBranch]);
    // To from its picker.
    s.click("builder-transition-to");
    s.click("builder-transition-to-canceled");
    assert!(s.drawn("builder-transition-error"), "review → canceled exists already");
    assert_eq!(s.draft().transitions.unwrap()[1].to, "done");

    s.click("builder-delete-transition");
    assert_eq!(s.draft().transitions.unwrap().len(), 3);
    assert_eq!(s.selection(), None);
}

impl Settings {
    /// Drag action row `from` of the list whose ids start `prefix` by its
    /// handle, and let go over row `onto`.
    fn drag_action(&mut self, prefix: &str, from: usize, onto: usize) {
        let selector = |part: String| -> &'static str { Box::leak(format!("{prefix}-{part}").into_boxed_str()) };
        let handle = self.center(selector(format!("{from}-handle")));
        self.mouse_down(handle);
        // Past gpui's drag threshold, so the drag starts.
        self.mouse_move(gpui::point(handle.x, handle.y + px(6.0)), true);
        let target = self.center(selector(format!("{onto}-row")));
        self.mouse_move(target, true);
        self.mouse_up(target);
    }

    /// Transition `index`'s label on the canvas, a line per action.
    fn canvas_label(&self, index: usize) -> Vec<String> {
        let editor = self.editor().expect("the editor is open");
        let t = self.draft().transitions.unwrap()[index].clone();
        self.read(|_, cx| {
            let g = editor.read(cx).builder_graph().expect("a graph");
            let edge = g.edges.iter().find(|e| e.from == t.from && e.to == t.to).expect("its edge");
            edge.label.as_ref().map(|l| l.lines.clone()).unwrap_or_default()
        })
    }
}

#[gpui::test]
fn run_script_is_an_action_whose_commands_save_to_run(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-run-script", "alpha");
    let mut s = Settings::open_editor(cx, "task");
    let fields = |s: &Settings| {
        s.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).script_command_fields(),
            _ => unreachable!(),
        })
    };
    // In Progress → Review has none: + offers it after the git actions.
    s.raise("workflow-add-action-0");
    assert!(!s.drawn("workflow-script-0"));
    s.click("workflow-add-action-0");
    s.click("workflow-add-action-0-run-script");
    assert!(s.drawn("workflow-script") && s.drawn("workflow-script-0"), "the editor, and its chip while open");
    assert_eq!(fields(&s).len(), 1, "on an empty command");
    let first = fields(&s)[0].clone();
    s.type_into(first, "npm install");
    s.click("workflow-script-add");
    let second = fields(&s)[1].clone();
    s.type_into(second, "npm run dev -- --port $((3000 + $SLOT)) &");
    s.click("workflow-script-add");
    let third = fields(&s)[2].clone();
    s.type_into(third, "echo third");
    assert_eq!(s.draft().transitions.unwrap()[0].run, ["npm install", "npm run dev -- --port $((3000 + $SLOT)) &", "echo third"]);
    // Reordered by a handle, one removed.
    s.drag_action("workflow-script-command", 2, 0);
    s.click("workflow-script-command-2-remove");
    assert_eq!(s.draft().transitions.unwrap()[0].run, ["echo third", "npm install"]);
    let ready = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).script_timeout_field().unwrap(),
        _ => unreachable!(),
    });
    s.type_into(ready, "45");

    // The chip sits after the git actions, and + no longer offers another.
    let x = |s: &mut Settings, selector: &'static str| s.bounds(selector).unwrap().origin.x;
    assert!(x(&mut s, "workflow-script-0") > x(&mut s, "workflow-action-0-1"));
    s.click("workflow-add-action-0");
    assert!(!s.drawn("workflow-add-action-0-run-script"), "one per transition");
    s.click("workflow-add-action-0");

    s.click("workflow-editor-save");
    s.saved();
    let t = on_disk("task").transitions.unwrap()[0].clone();
    assert_eq!(t.run, ["echo third", "npm install"]);
    assert_eq!(t.ready_timeout, Some(std::time::Duration::from_secs(45)));
    use shelbi_core::TransitionAction::*;
    assert_eq!(t.actions, [PushBranch, OpenPr], "no YAML action for it");

    // Opened again: the chip with its commands; Remove clears all three.
    s.click("workflow-script-done");
    s.click("workflow-script-0");
    s.click("workflow-script-0-edit");
    let open = fields(&s);
    let values: Vec<String> = s.read(|_, cx| open.iter().map(|f| f.read(cx).value().to_string()).collect());
    assert_eq!(values, ["echo third", "npm install"]);
    s.click("workflow-script-0");
    s.click("workflow-script-0-remove");
    assert!(!s.drawn("workflow-script") && !s.drawn("workflow-script-0"));
    s.click("workflow-editor-save");
    s.saved();
    let t = on_disk("task").transitions.unwrap()[0].clone();
    assert!(t.run.is_empty() && t.ready.is_none() && t.ready_timeout.is_none());
}

#[gpui::test]
fn the_builders_transition_panel_has_run_script_last(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-run-script", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    s.click("builder-edge-label-1");
    assert!(!s.drawn("builder-script-row"));
    s.click("builder-add-action");
    s.click("builder-add-action-run-script");
    assert!(s.drawn("builder-script-row") && s.drawn("workflow-script"));
    let first = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).editor().unwrap().read(cx).script_command_fields()[0].clone(),
        _ => unreachable!(),
    });
    s.type_into(first, "make serve &");
    assert_eq!(s.draft().transitions.unwrap()[1].run, ["make serve &"]);
    let y = |s: &mut Settings, selector: &'static str| s.bounds(selector).unwrap().origin.y;
    assert!(y(&mut s, "builder-script-row") > y(&mut s, "builder-action-1-1-row"), "after the actions");
    s.click("builder-script-remove");
    assert!(!s.drawn("builder-script-row"));
    assert!(s.draft().transitions.unwrap()[1].run.is_empty());
}

#[gpui::test]
fn dragging_an_action_handle_reorders_the_transitions_actions(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-action-drag", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    use shelbi_core::TransitionAction::*;
    // Review → Done: Push branch, Merge; Delete branch added third.
    s.click("builder-edge-label-1");
    s.click("builder-add-action");
    s.click("builder-add-action-delete_branch");
    let actions = |s: &Settings| s.draft().transitions.unwrap()[1].actions.clone();
    assert_eq!(actions(&s), [PushBranch, Merge, DeleteBranch]);
    assert!(s.drawn("builder-action-1-0-handle") && s.drawn("builder-action-1-0-remove"));
    assert!(!s.drawn("builder-action-1-0-stepper"), "the stepper is gone");

    // First to last, last to first, and a drop on its own row.
    s.drag_action("builder-action-1", 0, 2);
    assert_eq!(actions(&s), [Merge, DeleteBranch, PushBranch]);
    s.drag_action("builder-action-1", 2, 0);
    assert_eq!(actions(&s), [PushBranch, Merge, DeleteBranch]);
    s.drag_action("builder-action-1", 1, 1);
    assert_eq!(actions(&s), [PushBranch, Merge, DeleteBranch], "dropped in place");

    // The canvas label and the Form follow the draft.
    s.drag_action("builder-action-1", 2, 0);
    assert_eq!(actions(&s), [DeleteBranch, PushBranch, Merge]);
    assert_eq!(s.canvas_label(1), ["Delete branch", "Push branch", "Merge"]);
    assert!(s.dirty());
    s.click("workflow-editor-mode-form");
    let width = |s: &mut Settings, slot: usize| {
        let selector: &'static str = Box::leak(format!("workflow-action-1-{slot}").into_boxed_str());
        s.bounds(selector).unwrap_or_else(|| panic!("the Form's chip {slot}")).size.width
    };
    // "Merge" is the shortest chip, now last.
    assert!(width(&mut s, 2) < width(&mut s, 0) && width(&mut s, 2) < width(&mut s, 1));

    s.click("workflow-editor-save");
    s.saved();
    assert_eq!(on_disk("task").transitions.unwrap()[1].actions, [DeleteBranch, PushBranch, Merge]);
}

#[gpui::test]
fn option_arrows_on_a_focused_handle_step_its_action(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-action-keys", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    use shelbi_core::TransitionAction::*;
    s.click("builder-edge-label-1");
    s.click("builder-add-action");
    s.click("builder-add-action-delete_branch");
    let actions = |s: &Settings| s.draft().transitions.unwrap()[1].actions.clone();
    // A click focuses the handle; ⌥↓ steps it later and the focus follows.
    s.click("builder-action-1-0-handle");
    s.key("alt-down");
    assert_eq!(actions(&s), [Merge, PushBranch, DeleteBranch]);
    s.key("alt-down");
    assert_eq!(actions(&s), [Merge, DeleteBranch, PushBranch]);
    s.key("alt-down");
    assert_eq!(actions(&s), [Merge, DeleteBranch, PushBranch], "already last");
    s.key("alt-up");
    assert_eq!(actions(&s), [Merge, PushBranch, DeleteBranch]);
    // A plain arrow is not a reorder.
    s.key("up");
    assert_eq!(actions(&s), [Merge, PushBranch, DeleteBranch]);
    assert_eq!(s.selection(), Some(Selection::Transition { index: 1, added: false }));
}

#[gpui::test]
fn the_new_transition_panel_reorders_its_actions_the_same_way(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-new-action-drag", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    use shelbi_core::TransitionAction::*;
    s.click("builder-node-in-progress");
    s.click("builder-status-add-transition");
    s.click("builder-node-done");
    for a in ["push_branch", "merge", "delete_branch"] {
        s.click("builder-new-add-action");
        let selector: &'static str = Box::leak(format!("builder-new-add-action-{a}").into_boxed_str());
        s.click(selector);
    }
    let actions = |s: &Settings| match s.selection() {
        Some(Selection::New(n)) => n.actions,
        other => panic!("a new transition, not {other:?}"),
    };
    // The same row as the Transition panel's: handle, picker, remove.
    let (row, picker) = (s.bounds("builder-new-action-0-row").unwrap(), s.bounds("builder-new-action-0").unwrap());
    assert_eq!(row.size.height, px(28.0));
    assert_eq!(picker.size.height, px(28.0));
    assert_eq!(s.bounds("builder-new-action-0-handle").unwrap().size.width, px(20.0));
    assert_eq!(s.bounds("builder-new-action-0-remove").unwrap().size.width, px(28.0));

    s.drag_action("builder-new-action", 0, 2);
    assert_eq!(actions(&s), [Merge, DeleteBranch, PushBranch]);
    s.drag_action("builder-new-action", 2, 0);
    assert_eq!(actions(&s), [PushBranch, Merge, DeleteBranch]);
    s.drag_action("builder-new-action", 0, 0);
    assert_eq!(actions(&s), [PushBranch, Merge, DeleteBranch], "dropped in place");
    s.click("builder-new-action-1-handle");
    s.key("alt-up");
    assert_eq!(actions(&s), [Merge, PushBranch, DeleteBranch]);
    s.click("builder-new-add");
    assert_eq!(s.draft().transitions.unwrap()[4].actions, [Merge, PushBranch, DeleteBranch]);
}

#[gpui::test]
fn the_keyboard_moves_the_focus_ring_selects_and_deletes(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-keys", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    // A click on the background focuses the canvas (and selects nothing).
    let canvas = s.bounds("builder-canvas").unwrap();
    let empty = gpui::point(canvas.left() + px(12.0), canvas.bottom() - px(12.0));
    s.mouse_down(empty);
    s.mouse_up(empty);
    assert_eq!(s.selection(), None);
    s.key("tab");
    s.key("tab");
    let editor = s.editor().unwrap();
    let focus = |s: &Settings| s.read(|_, cx| editor.read(cx).builder_focus());
    assert_eq!(focus(&s).as_deref(), Some("todo"));
    s.key("down");
    assert_eq!(focus(&s).as_deref(), Some("in-progress"));
    s.key("right");
    assert_eq!(focus(&s).as_deref(), Some("review"));
    s.key("enter");
    assert_eq!(s.selection(), Some(Selection::Status("review".into())));
    s.key("backspace");
    assert!(s.draft().status("review").is_none(), "Delete removes the selected status");
    assert!(s.draft().transitions.unwrap().iter().all(|t| t.from != "review" && t.to != "review"));
    // A selected transition (the one left: In Progress → Canceled),
    // deleted by key.
    s.click("builder-edge-label-0");
    assert_eq!(s.selection(), Some(Selection::Transition { index: 0, added: false }));
    s.key("delete");
    assert_eq!(s.draft().transitions, None);
    // Esc with nothing selected leaves (asking first: there are edits).
    s.key("escape");
    assert!(s.drawn("workflow-leave-prompt"));
}

#[gpui::test]
fn the_canvas_pans_zooms_and_fits(cx: &mut TestAppContext) {
    let _home = Home::with_project("bu-view", "alpha");
    let mut s = Settings::open_builder(cx, "task");
    let before = s.bounds("builder-node-backlog").unwrap();
    let mid = s.center("builder-canvas");
    // A scroll pans.
    s.scroll(mid, -30.0, -40.0, Modifiers::none());
    let after = s.bounds("builder-node-backlog").unwrap();
    assert_eq!((after.left() - before.left(), after.top() - before.top()), (px(-30.0), px(-40.0)));
    // A drag on the background pans too.
    let canvas = s.bounds("builder-canvas").unwrap();
    let empty = gpui::point(canvas.left() + px(12.0), canvas.bottom() - px(12.0));
    s.mouse_down(empty);
    s.mouse_move(gpui::point(empty.x + px(20.0), empty.y), true);
    s.mouse_up(gpui::point(empty.x + px(20.0), empty.y));
    assert_eq!(s.bounds("builder-node-backlog").unwrap().left() - after.left(), px(20.0));

    // ⌘-scroll zooms about the pointer: the node under it stays put.
    let review = s.center("builder-node-review");
    // (Ctrl-scroll on Linux.)
    let zoom = if crate::keys::MAC { Modifiers::command() } else { Modifiers::control() };
    s.scroll(review, 0.0, 50.0, zoom);
    let zoomed = s.bounds("builder-node-review").unwrap();
    assert!(zoomed.size.width > px(216.0));
    assert!(zoomed.contains(&review));

    // The zoom picker's 50%, then Fit.
    s.click("builder-zoom");
    s.click("builder-zoom-50");
    assert_eq!(s.bounds("builder-node-review").unwrap().size.width, px(108.0));
    s.click("builder-fit");
    let graph = s.bounds("builder-graph").unwrap();
    let canvas = s.bounds("builder-canvas").unwrap();
    assert!(graph.left() >= canvas.left() && graph.right() <= canvas.right() + px(1.0));
    assert!(graph.top() >= canvas.top() && graph.bottom() <= canvas.bottom() + px(1.0), "{graph:?} in {canvas:?}");
}

/// This thread's CPU time. Unlike the wall clock it stops while the thread
/// waits for a core, so a busy machine doesn't bill a frame for the wait.
///
/// On Windows `GetThreadTimes` advances only by the scheduler's 15.6ms
/// quantum, far coarser than a frame, so this counts the thread's CPU cycles
/// (`QueryThreadCycleTime`) and reports one cycle as a nanosecond: the cost
/// test compares two of them, so only the ratio has to be right.
#[cfg(windows)]
fn thread_cpu_time() -> Duration {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    let mut cycles: u64 = 0;
    // SAFETY: the pseudo-handle names this thread; the pointer is to a u64
    // on the stack.
    let ok = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
    assert_ne!(ok, 0, "QueryThreadCycleTime");
    Duration::from_nanos(cycles)
}

/// This thread's CPU time (see the Windows twin above).
#[cfg(unix)]
fn thread_cpu_time() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    assert_eq!(status, 0, "clock_gettime");
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Fail unless `big` costs under `bound` times what `small` does.
///
/// Both run in turn on this thread and each keeps its cheapest run, the one
/// least disturbed, so what's left of a busy machine (a slower core, cold
/// caches) falls on both alike. It measures again before failing: load can
/// spoil a pass for a round, but work the graph really added fails them all.
fn assert_cost_ratio_under(bound: f64, what: &str, mut small: impl FnMut(), mut big: impl FnMut()) {
    let cost = |f: &mut dyn FnMut()| {
        let start = thread_cpu_time();
        f();
        thread_cpu_time() - start
    };
    let (mut small_cost, mut big_cost) = (Duration::MAX, Duration::MAX);
    let mut ratio = f64::INFINITY;
    for _ in 0..5 {
        for _ in 0..16 {
            small_cost = small_cost.min(cost(&mut small));
            big_cost = big_cost.min(cost(&mut big));
        }
        ratio = big_cost.as_secs_f64() / small_cost.as_secs_f64();
        if ratio < bound {
            return;
        }
    }
    panic!("{what}: {big_cost:?} against {small_cost:?} for a quarter of the graph, {ratio:.1}x (limit {bound}x)");
}

/// `big_fixture`'s shape at a quarter of its size: every fourth of its
/// statuses, so the same mix of categories, with two transitions each.
fn quarter_of_big_fixture() -> String {
    use crate::views::workflow_graph::big_fixture;
    let ids: Vec<String> = (0..20).step_by(4).map(big_fixture::id).collect();
    let mut out = String::from("name: small\ndescription: Five statuses, ten transitions.\nstatuses:\n");
    for id in &ids {
        out.push_str(&format!("- id: {id}\n  owner: user\n"));
    }
    out.push_str("transitions:\n");
    for (i, id) in ids.iter().enumerate() {
        for (to, actions) in [(i + 1, "push_branch"), (i + 7, "merge, delete_branch")] {
            out.push_str(&format!("- from: {id}\n  to: {}\n  actions: [{actions}]\n", ids[to % ids.len()]));
        }
    }
    out
}

/// Catches a builder gone quadratic by how its cost grows, not by a time
/// limit a loaded machine can break: four times the graph against the same
/// graph at a quarter of the size, in CPU time.
///
/// The bounds sit between what the code measures and what a quadratic pass
/// does to it, in debug builds at load averages of 30 to 350:
///
/// - Frames, 2.0x (the window around the graph costs the same in both).
///   An element per pair of edges makes it 4.2x. Graph layout is too small a
///   part of a frame to show here, so it gets its own check.
/// - `Graph::of`, 6.3x. Comparing every pair of edges' segments makes it 10x;
///   routing every pair of edges, 43x.
#[gpui::test]
fn twenty_statuses_and_forty_transitions_draw_in_a_frame(cx: &mut TestAppContext) {
    use crate::views::workflow_graph::{big_fixture, Graph};
    let home = Home::with_project("bu-big", "alpha");
    std::fs::write(home.workflows().join("statuses.yaml"), big_fixture::statuses()).unwrap();
    std::fs::write(home.workflows().join("big.yaml"), big_fixture::workflow()).unwrap();
    std::fs::write(home.workflows().join("small.yaml"), quarter_of_big_fixture()).unwrap();
    let mut s = Settings::open_builder(cx, "big");
    assert_eq!(s.draft().statuses.len(), 20);
    assert!(s.drawn("builder-node-stage-19") && s.drawn("builder-edge-label-39"));
    let mut small = Settings::open_builder(cx, "small");
    assert_eq!(small.draft().statuses.len(), 5);
    assert!(small.drawn("builder-node-stage-16") && small.drawn("builder-edge-label-9"));

    assert_cost_ratio_under(3.0, "a frame", || small.h.draw(), || s.h.draw());

    let inputs = |s: &Settings| {
        let editor = s.editor().expect("the editor is open");
        s.read(|_, cx| {
            let state = editor.read(cx).state().unwrap();
            (state.workflow().clone(), state.catalog().to_vec())
        })
    };
    let lay_out = |(workflow, catalog): &(shelbi_core::Workflow, Vec<_>)| {
        for _ in 0..5 {
            std::hint::black_box(Graph::of(workflow, catalog));
        }
    };
    let (small_graph, big_graph) = (inputs(&small), inputs(&s));
    assert_cost_ratio_under(8.0, "a layout", || lay_out(&small_graph), || lay_out(&big_graph));

    // Switching views keeps the draft as it is.
    s.edit(|e, window, cx| e.show_mode(Mode::Form, window, cx));
    assert!(s.drawn("workflow-form"));
}

// ---- Settings ▸ Agents (`dt-agents-settings-page`) ---------------------------

use crate::views::agents::AgentsPage;
use shelbi_state::agents_config::AgentsConfig;

impl Settings {
    /// Settings on Agents (⌃8), its page loaded from the test's home.
    fn open_agents(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.key(&crate::keys::test_keys::row_spec("ctrl-9"));
        let page = s.agents();
        s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
        s.settle();
        s
    }

    fn agents(&self) -> Entity<AgentsPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).agents(),
            _ => panic!("Settings is open"),
        })
    }

    fn edited_agents(&self) -> Vec<String> {
        self.read(|w, _| w.edited_agents.clone())
    }

    /// The agents the table badges Customized, by name.
    fn customized_agents(&self) -> Vec<String> {
        let page = self.agents();
        self.read(|_, cx| {
            page.read(cx)
                .state()
                .agents()
                .into_iter()
                .filter(|a| a.provenance == shelbi_state::agents_config::Provenance::Customized)
                .map(|a| a.name)
                .collect()
        })
    }

    /// The page's agents, by name.
    fn agent_names(&self) -> Vec<String> {
        let page = self.agents();
        self.read(|_, cx| page.read(cx).state().agents().into_iter().map(|a| a.name).collect())
    }
}

fn agents_dir(home: &Home) -> std::path::PathBuf {
    home.root.join("projects").join("alpha").join("agents")
}

#[gpui::test]
fn the_agents_page_lists_the_projects_agents(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("page-rows", "alpha");
    let mut s = Settings::open_agents(cx);
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Agents), Some(SettingsPage::Agents)));
    let orchestrator = s.bounds("settings-nav-orchestrator").unwrap();
    let agents = s.bounds("settings-nav-agents").unwrap();
    assert!(orchestrator.bottom() <= agents.top(), "after Orchestrator");
    assert!(agents.bottom() <= s.bounds("settings-nav-workspaces").unwrap().top(), "before Workspaces");

    assert_eq!(s.agent_names(), ["orchestrator", "developer", "review", "qa", "security", "adversarial"]);
    for selector in [
        "agent-row-orchestrator",
        "agent-row-developer",
        "agent-row-adversarial",
        "agent-cell-orchestrator-agent-name",
        "agent-cell-developer-runner",
        "agent-status-orchestrator-backlog",
        "agent-status-orchestrator-todo",
        "agent-status-developer-in-progress",
        "agent-status-review-review",
        "agents-shared-preview",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    // The runner reads alone: no "Recommended" line repeated on every row.
    assert!(!s.drawn("agent-cell-developer-runner-secondary"));
    // Customized marks the edited shipped agents only.
    assert_eq!(s.customized_agents(), ["orchestrator", "review"]);
    // The page is on the Settings scaffold: its title, and the table at
    // the column's width.
    assert!(s.drawn("settings-agents-title") && s.drawn("agent-table"));

    // The footnote's link goes to Workflows, sidebar and all.
    s.click("agents-workflows-link");
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Workflows), Some(SettingsPage::Workflows)));
}

#[gpui::test]
fn the_edit_button_and_a_row_click_open_the_agent(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("page-edit", "alpha");
    let mut s = Settings::open_agents(cx);
    s.click("agent-edit-developer");
    assert!(s.drawn("agent-editor"), "the details editor opens");
    s.click("agent-editor-back");
    s.click("agent-row-qa");
    assert!(s.drawn("agent-editor"));
    assert_eq!(s.edited_agents(), ["developer", "qa"]);
    assert_eq!(s.agent_title(), "qa");
    assert_eq!(opened(&agents_dir(&home).join("qa").join("agent.yaml")), 0, "no file opens");
}

#[gpui::test]
fn a_new_agent_is_created_and_opened(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("page-new", "alpha");
    let mut s = Settings::open_agents(cx);
    s.click("agents-new");
    assert!(s.drawn("agent-draft"));
    let draft = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).agents().read(cx).draft_input(),
        _ => unreachable!(),
    });
    s.enter_text(draft.clone(), "developer");
    assert!(s.drawn("agent-draft-error"), "a taken name stays on the new row");
    s.enter_text(draft, "docs");
    assert!(agents_dir(&home).join("docs").join("agent.yaml").exists());
    assert_eq!(s.edited_agents(), ["docs"], "it opens once created");
    assert_eq!(s.agent_title(), "docs");
    s.click("agent-editor-back");
    assert!(!s.drawn("agent-draft"), "the new row closes");
    assert!(s.drawn("agent-row-docs"));
}

#[gpui::test]
fn the_menu_duplicates_resets_and_deletes_with_their_guards(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("page-menu", "alpha");
    let dir = agents_dir(&home);
    let mut s = Settings::open_agents(cx);

    // A shipped agent can't be deleted, and one still the default can't be
    // reset: both items are inert.
    s.click("agent-more-developer");
    assert!(s.above("agent-edit-yaml-developer", "agent-duplicate-developer"), "Edit YAML comes first");
    s.click("agent-reset-developer");
    s.click("agent-delete-developer");
    assert!(!s.drawn("agent-confirm"), "nothing to confirm");
    // Duplicate types the copy's name into the new row.
    s.click("agent-duplicate-developer");
    let draft = s.read(|w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).agents().read(cx).draft_input(),
        _ => unreachable!(),
    });
    assert_eq!(s.read(|_, cx| draft.read(cx).value().to_string()), "developer-copy");
    s.h.key("enter");
    s.saved();
    assert!(dir.join("developer-copy").join("instructions.md").exists());
    // The copy opens in the details editor; Back shows its row.
    assert_eq!(s.agent_title(), "developer-copy");
    s.click("agent-editor-back");
    assert!(s.drawn("agent-row-developer-copy"));

    // A customized shipped agent resets, once confirmed.
    s.click("agent-more-orchestrator");
    s.click("agent-reset-orchestrator");
    assert!(s.drawn("agent-confirm"));
    s.click("agent-confirm-cancel");
    assert!(!s.drawn("agent-confirm"));
    assert!(s.customized_agents().contains(&"orchestrator".to_string()));
    s.click("agent-more-orchestrator");
    s.click("agent-reset-orchestrator");
    s.click("agent-confirm-confirm");
    s.saved();
    assert!(!std::fs::read_to_string(dir.join("orchestrator/instructions.md")).unwrap().contains("release notes"));
    assert!(!s.customized_agents().contains(&"orchestrator".to_string()), "the badge goes");

    // The user's own agent deletes, once confirmed.
    s.click("agent-more-developer-copy");
    s.click("agent-delete-developer-copy");
    s.click("agent-confirm-confirm");
    s.saved();
    assert!(!dir.join("developer-copy").exists());
    assert!(!s.drawn("agent-row-developer-copy"));
}

#[gpui::test]
fn the_agents_table_sorts_as_a_view_and_a_third_click_restores_the_shipped_order(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("page-sort", "alpha");
    let mut s = Settings::open_agents(cx);
    assert!(s.above("agent-row-orchestrator", "agent-row-review"), "shipped order");
    // Skills: ascending, then descending (the review agent's one skill on
    // top), then the default order again.
    s.click("agent-heading-skills");
    s.click("agent-heading-skills");
    assert!(s.above("agent-row-review", "agent-row-orchestrator"), "most skills first");
    s.click("agent-heading-skills");
    assert!(s.above("agent-row-orchestrator", "agent-row-review"), "back to the shipped order");
    // Sorting writes nothing.
    assert_eq!(s.agent_names(), ["orchestrator", "developer", "review", "qa", "security", "adversarial"]);
    assert!(agents_dir(&home).join("orchestrator").join("agent.yaml").exists());
}

#[gpui::test]
fn the_confirm_dialog_takes_esc_and_return(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("page-confirm-keys", "alpha");
    let dir = agents_dir(&home);
    let mut s = Settings::open_agents(cx);
    s.click("agent-more-orchestrator");
    s.click("agent-reset-orchestrator");
    assert!(s.drawn("agent-confirm") && s.drawn("agent-confirm-scrim"));
    assert!(!s.drawn("agent-menu"), "the menu closes behind it");
    s.h.key("escape");
    assert!(!s.drawn("agent-confirm"), "Esc cancels");
    assert!(std::fs::read_to_string(dir.join("orchestrator/instructions.md")).unwrap().contains("release notes"));

    s.click("agent-more-orchestrator");
    s.click("agent-reset-orchestrator");
    s.h.key("enter");
    s.saved();
    assert!(!s.drawn("agent-confirm"));
    assert!(!std::fs::read_to_string(dir.join("orchestrator/instructions.md")).unwrap().contains("release notes"));
}

#[gpui::test]
fn edit_yaml_on_an_agent_opens_its_manifest_and_the_page_rereads_it(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("page-edit-yaml", "alpha");
    let file = agents_dir(&home).join("security").join("agent.yaml");
    let mut s = Settings::open_agents(cx);
    s.click("agent-more-security");
    s.click("agent-edit-yaml-security");
    s.saved();
    assert_eq!(opened(&file), 1);
    assert!(!s.drawn("agent-menu"), "the menu closes");
    assert!(s.edited_agents().is_empty());

    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("Reviews a diff for defensive security issues", "Edited by hand")).unwrap();
    s.come_back();
    let page = s.agents();
    let description = s.read(|_, cx| {
        page.read(cx).state().agents().into_iter().find(|a| a.name == "security").and_then(|a| a.description)
    });
    assert_eq!(description.as_deref(), Some("Edited by hand"));
    assert!(s.customized_agents().contains(&"security".to_string()), "a hand edit customizes it");
}

#[gpui::test]
fn edit_instructions_edits_and_saves_the_shared_instructions(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("page-shared", "alpha");
    let path = agents_dir(&home).join("_shared").join("preamble.md");
    let mut s = Settings::open_agents(cx);
    s.click("agents-edit-instructions");
    assert!(s.drawn("agents-shared-editor") && !s.drawn("agents-shared-preview"));
    assert!(!s.drawn("agents-edit-instructions"), "Cancel and Save stand in its place");
    let header = s.bounds("agents-shared-save").unwrap();
    assert!(header.bottom() <= s.bounds("agents-shared-editor").unwrap().top(), "above the text area");
    let page = s.agents();
    let input = s.read(|_, cx| page.read(cx).shared_input().unwrap());
    assert_eq!(s.read(|_, cx| input.read(cx).value().to_string()), crate::views::agents_state::fixture::PREAMBLE);

    // Cancel keeps the file.
    s.update(|_, window, cx| input.update(cx, |t, cx| t.set_value("Thrown away.", window, cx)));
    s.click("agents-shared-cancel");
    assert!(s.drawn("agents-shared-preview"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), crate::views::agents_state::fixture::PREAMBLE);

    s.click("agents-edit-instructions");
    let input = s.read(|_, cx| page.read(cx).shared_input().unwrap());
    s.update(|_, window, cx| input.update(cx, |t, cx| t.set_value("## Ground rules\n\nBe kind.\n", window, cx)));
    s.click("agents-shared-save");
    s.saved();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "## Ground rules\n\nBe kind.\n");
    assert!(s.drawn("agents-shared-preview"), "back to the preview");
    assert_eq!(AgentsConfig::load("alpha").unwrap().shared_instructions(), "## Ground rules\n\nBe kind.\n");
}

#[gpui::test]
fn the_shared_instructions_text_area_soft_wraps(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("page-shared-wrap", "alpha");
    let mut s = Settings::open_agents(cx);
    s.click("agents-edit-instructions");
    let page = s.agents();
    let input = s.read(|_, cx| page.read(cx).shared_input().unwrap());
    s.h.assert_area_wraps(&input, "Settings ▸ Agents' shared instructions");
}

use crate::views::agent_editor::{AgentEditor, Menu as AgentMenu};
use crate::views::agent_editor_state::{Change as AgentChange, Field as AgentField};

impl Settings {
    /// Settings ▸ Agents with agent `name` open in the details editor (by
    /// its row's edit button).
    fn open_agent(cx: &mut TestAppContext, name: &'static str) -> Settings {
        let mut s = Settings::open_agents(cx);
        let selector: &'static str = Box::leak(format!("agent-edit-{name}").into_boxed_str());
        s.click(selector);
        assert!(s.drawn("agent-editor"), "the editor opened");
        s
    }

    fn agent_editor(&self) -> Option<Entity<AgentEditor>> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).agent_editor(),
            _ => None,
        })
    }

    fn with_agent_editor<R>(&self, f: impl FnOnce(&AgentEditor, &App) -> R) -> R {
        let editor = self.agent_editor().expect("the agent editor is open");
        self.read(|_, cx| f(editor.read(cx), cx))
    }

    fn edit_agent(&mut self, f: impl FnOnce(&mut AgentEditor, &mut Window, &mut Context<AgentEditor>)) {
        let editor = self.agent_editor().expect("the agent editor is open");
        self.update(|_, window, cx| editor.update(cx, |e, cx| f(e, window, cx)));
        self.settle();
    }

    fn agent_dirty(&self) -> bool {
        self.with_agent_editor(|e, _| e.state().is_some_and(|s| s.is_dirty()))
    }

    fn agent_title(&self) -> String {
        self.with_agent_editor(|e, _| e.state().map(|s| s.name().to_string()).unwrap_or_default())
    }

    /// Open `menu`'s Select and pick the option whose choice key is `key`.
    fn pick_agent(&mut self, menu: AgentMenu, key: &str) {
        let select: &'static str = match menu {
            AgentMenu::Runner => "agent-runner",
            AgentMenu::Model => "agent-model",
            AgentMenu::Effort => "agent-effort",
            AgentMenu::Permissions | AgentMenu::More => "agent-permissions",
        };
        if !self.drawn(Box::leak(format!("{select}-menu").into_boxed_str())) {
            self.click(select);
        }
        let option = self.with_agent_editor(|e, _| e.option_selector(menu, key));
        self.click(Box::leak(option.into_boxed_str()));
    }

    /// Whether `menu`'s option with choice key `key` is drawn.
    fn agent_option_drawn(&mut self, menu: AgentMenu, key: &str) -> bool {
        let option = self.with_agent_editor(|e, _| e.option_selector(menu, key));
        self.drawn(Box::leak(option.into_boxed_str()))
    }

    fn agent_error(&self, field: AgentField) -> Option<String> {
        self.with_agent_editor(|e, _| e.state().and_then(|s| s.error_at(&field)).map(str::to_string))
    }

    /// Type `text` into a text area as the user would: focused, emptied,
    /// then typed.
    fn type_into_area(&mut self, input: Entity<gpui_kit::component::input::TextareaState>, text: &str) {
        self.update(|_, window, cx| {
            let focus = gpui::Focusable::focus_handle(input.read(cx), cx);
            window.focus(&focus, cx);
            input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        });
        self.h.cx.simulate_input(text);
        self.settle();
    }
}

fn agent_on_disk(name: &str) -> shelbi_state::agents_config::Agent {
    AgentsConfig::load("alpha").unwrap().agent(name).unwrap().clone()
}

#[gpui::test]
fn the_agent_editor_takes_the_window_without_the_sidebar(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-shell", "alpha");
    let mut s = Settings::open_agent(cx, "developer");
    assert!(!s.drawn("column-settings") && !s.drawn("leading-column"), "no sidebar");
    let titlebar = s.bounds("agent-editor-titlebar").unwrap();
    assert_eq!((titlebar.top(), titlebar.size.height), (px(0.0), px(52.0)), "the window's top row");
    let back = s.bounds("agent-editor-back").unwrap();
    assert_eq!(back.left(), px(sidebar::BESIDE_TRAFFIC_LIGHTS), "beside the traffic lights");
    assert_eq!(s.agent_title(), "developer");
    assert!(s.drawn("agent-editor-badge-default"), "a shipped agent as shipped");
    assert!(s.drawn("agent-editor-save") && !s.drawn("agent-editor-discard"), "nothing to discard yet");
    for selector in [
        "agent-name",
        "agent-description",
        "agent-instructions",
        "agent-runner",
        "agent-model",
        "agent-effort",
        "agent-permissions",
        "agent-assignment-row-task-in-progress",
        "agent-workflows-link",
        "agent-editor-footer",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    // The two columns: Instructions left of Runner preferences.
    assert!(s.bounds("agent-instructions").unwrap().right() < s.bounds("agent-runner").unwrap().left());
    let text = s.with_agent_editor(|e, cx| e.instructions_field().read(cx).value().to_string());
    assert_eq!(text, agent_on_disk("developer").instructions());

    // ⌘N doesn't switch pages under it; Back returns to the page, the
    // sidebar with it.
    s.key(&crate::keys::test_keys::row_spec("ctrl-1"));
    assert!(s.drawn("agent-editor"));
    s.click("agent-editor-back");
    assert!(!s.drawn("agent-editor") && s.drawn("settings-agents") && s.drawn("column-settings"));
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Agents), Some(SettingsPage::Agents)));

    // A customized agent says so.
    s.click("agent-edit-orchestrator");
    assert!(s.drawn("agent-editor-badge-customized"));
}

#[gpui::test]
fn agent_edits_wait_for_save_and_discard_reverts_them(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("ad-save", "alpha");
    let yaml = agents_dir(&home).join("developer").join("agent.yaml");
    let before = std::fs::read_to_string(&yaml).unwrap();
    let mut s = Settings::open_agent(cx, "developer");

    // A permission mode from its picker: dirty, nothing written.
    s.click("agent-permissions");
    assert!(s.drawn("agent-permissions-menu"));
    s.pick_agent(AgentMenu::Permissions, "acceptEdits");
    assert!(!s.drawn("agent-permissions-menu"));
    assert!(s.agent_dirty() && s.drawn("agent-editor-discard"));
    assert_eq!(std::fs::read_to_string(&yaml).unwrap(), before);

    // Discard reverts it.
    s.click("agent-editor-discard");
    assert!(!s.agent_dirty() && !s.drawn("agent-editor-discard"));

    // A description and instructions typed, then saved.
    let description = s.with_agent_editor(|e, _| e.description_field());
    s.type_into(description, "Ships one task at a time.");
    let instructions = s.with_agent_editor(|e, _| e.instructions_field());
    s.type_into_area(instructions, "# Developer\n\nShip it.\n");
    assert!(s.agent_dirty());
    s.click("agent-editor-save");
    s.saved();
    assert!(!s.agent_dirty());
    let a = agent_on_disk("developer");
    assert_eq!(a.description(), Some("Ships one task at a time."));
    assert_eq!(a.instructions(), "# Developer\n\nShip it.\n");
    assert!(std::fs::read_to_string(&yaml).unwrap().contains("##"), "the file's comments stay");
    assert!(s.drawn("agent-editor-badge-customized"), "edited now");
}

#[gpui::test]
fn runner_pickers_write_their_keys_and_the_defaults_remove_them(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-runner", "alpha");
    let mut s = Settings::open_agent(cx, "developer");
    s.pick_agent(AgentMenu::Model, "opus");
    s.pick_agent(AgentMenu::Effort, "high");
    s.click("agent-editor-save");
    s.saved();
    let a = agent_on_disk("developer");
    assert_eq!(a.model(shelbi_core::RunnerKind::Claude), Some("opus"));
    assert_eq!(a.reasoning_effort(shelbi_core::RunnerKind::Claude), Some(shelbi_core::ReasoningEffort::High));

    s.pick_agent(AgentMenu::Model, "default");
    s.pick_agent(AgentMenu::Effort, "default");
    s.pick_agent(AgentMenu::Runner, "default");
    s.click("agent-editor-save");
    s.saved();
    let a = agent_on_disk("developer");
    assert_eq!((a.model(shelbi_core::RunnerKind::Claude), a.reasoning_effort(shelbi_core::RunnerKind::Claude)), (None, None));
    assert_eq!(a.preferred_runner(), None);

    // A generic runner takes neither: both pickers are off.
    s.pick_agent(AgentMenu::Runner, "generic");
    s.click("agent-model");
    assert!(!s.drawn("agent-model-menu"), "no model for a generic runner");
}

/// The review agent denies edits: Runner marks the runners that can't block
/// them, and on one the Runner notes say the agent can still edit there.
#[gpui::test]
fn no_edit_agent_is_told_where_its_posture_isnt_enforced(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-no-edit", "alpha");
    let mut s = Settings::open_agent(cx, "review");
    assert!(!s.drawn("agent-runner-disclosure"), "Claude Code enforces it");
    let label = |s: &mut Settings, key: &str| {
        let key = key.to_string();
        s.with_agent_editor(move |e, _| {
            e.state().unwrap().runner_choices().into_iter().find(|c| c.key == key).unwrap().label
        })
    };
    assert_eq!(label(&mut s, "codex"), "Codex (edits not blocked)");
    assert_eq!(label(&mut s, "grok"), "Grok");
    s.pick_agent(AgentMenu::Runner, "grok");
    assert!(!s.drawn("agent-runner-disclosure"), "Grok enforces it");
    s.pick_agent(AgentMenu::Runner, "codex");
    assert!(s.drawn("agent-runner-disclosure-0"));
    let note = s.with_agent_editor(|e, _| e.state().unwrap().edits_not_blocked_note());
    assert!(note.is_some_and(|n| n.contains("Codex can’t block them")));
}

/// OpenCode (`opencode-ui-detection`): Model lists what OpenCode reports
/// and ends with Custom model…, Reasoning effort offers the chosen model's
/// variants and is gone without any, and the page discloses what Shelbi
/// adds and OpenCode's allow-all default.
#[gpui::test]
fn opencode_models_efforts_and_disclosure(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-opencode", "alpha");
    shelbi_app::opencode_models::set_for_this_thread(Some(shelbi_app::opencode_models::listed(&[
        ("opencode/deepseek-v4.1-flash-free", &["low", "high", "max"]),
        ("opencode/big-pickle", &[]),
    ])));
    let mut s = Settings::open_agent(cx, "developer");
    assert!(!s.drawn("agent-runner-disclosure"), "Claude Code has none");
    s.pick_agent(AgentMenu::Runner, "opencode");
    assert!(!s.drawn("agent-effort"), "no model chosen: no variants, no effort");
    for i in 0..shelbi_core::OPENCODE_DISCLOSURE.len() + 1 {
        let selector: &'static str = Box::leak(format!("agent-runner-disclosure-{i}").into_boxed_str());
        assert!(s.drawn(selector), "{selector}");
    }

    s.click("agent-model");
    assert!(
        s.agent_option_drawn(AgentMenu::Model, "opencode/big-pickle") && s.agent_option_drawn(AgentMenu::Model, "custom")
    );
    s.pick_agent(AgentMenu::Model, "opencode/deepseek-v4.1-flash-free");
    assert!(s.drawn("agent-effort"));
    s.click("agent-effort");
    let efforts = s.with_agent_editor(|e, _| e.state().unwrap().effort_choices().into_iter().map(|c| c.key).collect::<Vec<_>>());
    assert!(efforts.contains(&"low".to_string()) && efforts.contains(&"max".to_string()));
    assert!(!efforts.contains(&"medium".to_string()));
    assert!(s.agent_option_drawn(AgentMenu::Effort, "low") && s.agent_option_drawn(AgentMenu::Effort, "max"));
    s.pick_agent(AgentMenu::Effort, "max");
    s.pick_agent(AgentMenu::Model, "opencode/big-pickle");
    assert!(!s.drawn("agent-effort"), "a model without variants hides it");

    // Custom model…: stays selected in the Model picker while open, and
    // typing into it sets it on Return or Save changes.
    s.pick_agent(AgentMenu::Model, "custom");
    assert_eq!(
        s.with_agent_editor(|e, _| e.picker_selected_label(AgentMenu::Model)).as_deref(),
        Some(shelbi_app::harness_picker::CUSTOM_MODEL),
        "Custom model… stays selected while the custom input is open"
    );
    let field = s.with_agent_editor(|e, _| e.custom_model_field()).expect("the field opened");
    assert!(s.drawn("agent-custom-model"));
    s.type_into(field, "anthropic/claude-sonnet-5-5");
    s.key("enter");
    assert!(!s.drawn("agent-custom-model"));
    assert_eq!(
        s.with_agent_editor(|e, _| e.picker_selected_label(AgentMenu::Model)).as_deref(),
        Some("anthropic/claude-sonnet-5-5")
    );
    s.click("agent-editor-save");
    s.saved();
    let a = agent_on_disk("developer");
    assert_eq!(a.model(shelbi_core::RunnerKind::OpenCode), Some("anthropic/claude-sonnet-5-5"));
    assert_eq!(a.reasoning_effort(shelbi_core::RunnerKind::OpenCode), None, "big-pickle dropped max");

    // Clicking Save changes directly with a typed custom model (without
    // pressing Return first) enables Save and writes the typed model.
    s.pick_agent(AgentMenu::Model, "custom");
    assert_eq!(
        s.with_agent_editor(|e, _| e.picker_selected_label(AgentMenu::Model)).as_deref(),
        Some(shelbi_app::harness_picker::CUSTOM_MODEL)
    );
    let field = s.with_agent_editor(|e, _| e.custom_model_field()).expect("the field opened");
    s.type_into(field, "lmstudio/qwen/qwen4-35b-a3b");
    s.click("agent-editor-save");
    s.saved();
    assert!(!s.drawn("agent-custom-model"));
    assert_eq!(agent_on_disk("developer").model(shelbi_core::RunnerKind::OpenCode), Some("lmstudio/qwen/qwen4-35b-a3b"));
    shelbi_app::opencode_models::set_for_this_thread(None);
}

#[gpui::test]
fn opencode_searchable_model_picker_keeps_custom_model_selected(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-opencode-many", "alpha");
    let models: Vec<(&str, &[&str])> = vec![
        ("claude-agent/opus", &["low", "high", "max"]),
        ("claude-agent/sonnet", &["low", "high"]),
        ("lmstudio/gemma-4", &[]),
        ("openai/gpt-6-1", &["low", "high"]),
        ("openai/gpt-6-2", &["low", "high"]),
        ("openai/gpt-6-3", &["low", "high"]),
        ("openai/gpt-6-4", &["low", "high"]),
        ("openai/gpt-6-5", &["low", "high"]),
        ("openai/gpt-6-6", &["low", "high"]),
        ("openai/gpt-6-7", &["low", "high"]),
        ("openai/gpt-6-8", &["low", "high"]),
        ("openai/gpt-6-9", &["low", "high"]),
        ("opencode/big-pickle", &[]),
        ("xai/grok-4.3", &["low", "high"]),
    ];
    shelbi_app::opencode_models::set_for_this_thread(Some(shelbi_app::opencode_models::listed(&models)));
    let mut s = Settings::open_agent(cx, "developer");
    s.pick_agent(AgentMenu::Runner, "opencode");

    // Past 12 options the Model Select shows its search row; searching for an
    // unlisted model leaves Custom model… pinned and selecting it keeps it
    // selected with the input open.
    s.click("agent-model");
    assert!(s.drawn("agent-model-search"), "more than 12 models enables search");
    s.h.cx.simulate_input("unlisted/my-model");
    s.h.cx.run_until_parked();
    s.key("enter");
    assert!(s.drawn("agent-custom-model"), "Enter on pinned Custom model… opens the field");
    assert_eq!(
        s.with_agent_editor(|e, _| e.picker_selected_label(AgentMenu::Model)).as_deref(),
        Some(shelbi_app::harness_picker::CUSTOM_MODEL)
    );
    let field = s.with_agent_editor(|e, _| e.custom_model_field()).expect("the field opened");
    s.type_into(field, "unlisted/my-model");
    s.click("agent-editor-save");
    s.saved();
    assert_eq!(agent_on_disk("developer").model(shelbi_core::RunnerKind::OpenCode), Some("unlisted/my-model"));
    shelbi_app::opencode_models::set_for_this_thread(None);
}

#[gpui::test]
fn leaving_the_agent_editor_with_edits_asks_first(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-leave", "alpha");
    let mut s = Settings::open_agent(cx, "developer");
    s.edit_agent(|e, window, cx| e.make(AgentChange::Permissions(Some("plan".into())), window, cx));

    // Esc asks; Cancel stays with the edits.
    s.h.focus_window();
    s.key("escape");
    assert!(s.drawn("agent-leave-prompt"));
    s.click("agent-leave-cancel");
    assert!(!s.drawn("agent-leave-prompt") && s.drawn("agent-editor") && s.agent_dirty());

    // Back asks; Discard leaves without writing.
    s.click("agent-editor-back");
    s.click("agent-leave-discard");
    assert!(!s.drawn("agent-editor"));
    assert_eq!(agent_on_disk("developer").permissions_mode(), None);

    // Save writes, then leaves.
    s.click("agent-edit-developer");
    s.edit_agent(|e, window, cx| e.make(AgentChange::Permissions(Some("plan".into())), window, cx));
    s.click("agent-editor-back");
    s.click("agent-leave-save");
    s.saved();
    assert!(!s.drawn("agent-editor"));
    assert_eq!(agent_on_disk("developer").permissions_mode(), Some("plan"));

    // The shared instructions' link goes back to the page too.
    s.click("agent-edit-developer");
    s.click("agent-shared-instructions-link");
    assert!(!s.drawn("agent-editor") && s.drawn("agents-shared-preview"));
}

#[gpui::test]
fn the_agent_editors_text_areas_soft_wrap(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-wrap", "alpha");
    let mut s = Settings::open_agent(cx, "security");
    let instructions = s.with_agent_editor(|e, _| e.instructions_field());
    s.h.assert_area_wraps(&instructions, "the agent editor's instructions");
    s.click("agent-add-skill");
    let (_, _, body) = s.with_agent_editor(|e, _| e.skill_fields().unwrap());
    s.h.assert_area_wraps(&body, "a new skill's body");
}

#[gpui::test]
fn skills_add_and_remove_from_the_editor(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("ad-skills", "alpha");
    let mut s = Settings::open_agent(cx, "security");
    let count = |s: &Settings| s.with_agent_editor(|e, _| e.state().map_or(0, |st| st.skills().len()));
    let before = count(&s);

    s.click("agent-add-skill");
    assert!(s.drawn("agent-skill-form"));
    let (name, description, _) = s.with_agent_editor(|e, _| e.skill_fields().unwrap());
    s.type_into(name, "triage");
    // No description: refused in the form, which stays open.
    let add = s.bounds("agent-skill-form-confirm").unwrap();
    s.h.cx.simulate_click(add.center(), gpui::Modifiers::none());
    s.settle();
    assert!(s.agent_error(AgentField::NewSkill).is_some() && s.drawn("agent-skill-form"));
    assert!(s.drawn("agent-skill-form-error"), "the refusal shows in the dialog");
    s.type_into(description, "Sort new issues.");
    let add = s.bounds("agent-skill-form-confirm").unwrap();
    s.h.cx.simulate_click(add.center(), gpui::Modifiers::none());
    s.settle();
    assert!(!s.drawn("agent-skill-form"), "the form closes once added");
    assert_eq!(count(&s), before + 1);
    assert!(s.drawn("agent-skill-row-triage"));
    let file = agents_dir(&home).join("security").join("skills").join("triage").join("SKILL.md");
    assert!(!file.exists(), "not before Save");
    s.click("agent-editor-save");
    s.saved();
    assert!(std::fs::read_to_string(&file).unwrap().contains("description: Sort new issues."));

    // Remove, then Save.
    s.click("agent-skill-remove-triage");
    assert!(!s.drawn("agent-skill-row-triage") && s.agent_dirty());
    s.click("agent-editor-save");
    s.saved();
    assert!(!file.exists());

    // Cancel drops the form.
    s.click("agent-add-skill");
    s.click("agent-skill-form-cancel");
    assert!(!s.drawn("agent-skill-form"));
}

#[gpui::test]
fn assignment_rows_open_their_workflow_and_the_link_shows_workflows(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-assign", "alpha");
    let mut s = Settings::open_agent(cx, "developer");
    // The workflow editor opens over the Workflows page's model.
    let page = s.workflows();
    s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
    s.settle();

    s.click("agent-assignment-row-task-in-progress");
    assert!(!s.drawn("agent-editor") && s.drawn("workflow-editor"));
    assert_eq!(s.title(), "task");
    // Closing it lands on Workflows, its sidebar row selected.
    s.click("workflow-editor-back");
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Workflows), Some(SettingsPage::Workflows)));

    // Manage assignments in Workflows.
    s.key(&crate::keys::test_keys::row_spec("ctrl-9"));
    s.click("agent-edit-developer");
    s.click("agent-workflows-link");
    assert!(!s.drawn("agent-editor") && s.drawn("settings-workflows"));
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Workflows), Some(SettingsPage::Workflows)));

    // With unsaved edits, a row asks first.
    s.key(&crate::keys::test_keys::row_spec("ctrl-9"));
    s.click("agent-edit-developer");
    s.edit_agent(|e, window, cx| e.make(AgentChange::Permissions(Some("plan".into())), window, cx));
    s.click("agent-assignment-row-task-in-progress");
    assert!(s.drawn("agent-leave-prompt") && !s.drawn("workflow-editor"));
    s.click("agent-leave-discard");
    assert!(s.drawn("workflow-editor"));
}

#[gpui::test]
fn the_agent_menu_guards_reset_and_delete_and_duplicates(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("ad-menu", "alpha");
    let dir = agents_dir(&home);
    let mut s = Settings::open_agent(cx, "developer");

    // A shipped agent as shipped: Reset and Delete are inert.
    s.click("agent-editor-more");
    assert!(s.drawn("agent-editor-menu"));
    s.click("agent-editor-reset");
    s.click("agent-editor-delete");
    assert!(!s.drawn("agent-delete-prompt") && !s.agent_dirty());
    s.h.focus_window();
    s.key("escape");
    assert!(!s.drawn("agent-editor-menu") && s.drawn("agent-editor"), "Esc closes the menu first");

    // Edit YAML opens the manifest.
    s.click("agent-editor-more");
    s.click("agent-editor-edit-yaml");
    s.saved();
    assert_eq!(opened(&dir.join("developer").join("agent.yaml")), 1);

    // Duplicate saves a copy and edits it; a copy can be deleted, once
    // confirmed.
    s.click("agent-editor-more");
    s.click("agent-editor-duplicate");
    s.saved();
    assert_eq!(s.agent_title(), "developer-copy");
    assert!(dir.join("developer-copy").join("instructions.md").exists());
    assert!(!s.drawn("agent-editor-badge-default") && !s.drawn("agent-editor-badge-customized"), "the user's own");
    s.click("agent-editor-more");
    s.click("agent-editor-delete");
    assert!(s.drawn("agent-delete-prompt"));
    s.click("agent-delete-cancel");
    assert!(dir.join("developer-copy").exists());
    s.click("agent-editor-more");
    s.click("agent-editor-delete");
    s.click("agent-delete-confirm");
    s.saved();
    assert!(!s.drawn("agent-editor") && !dir.join("developer-copy").exists());

    // A customized agent resets into the draft.
    s.click("agent-edit-orchestrator");
    s.click("agent-editor-more");
    s.click("agent-editor-reset");
    assert!(s.agent_dirty());
    s.click("agent-editor-save");
    s.saved();
    assert!(s.drawn("agent-editor-badge-default"));
}

#[gpui::test]
fn a_rename_is_read_only_for_shipped_agents_and_waits_for_save(cx: &mut TestAppContext) {
    let home = crate::views::agents_state::tests::home_for("ad-rename", "alpha");
    AgentsConfig::load("alpha").unwrap().create_agent("docs", None).unwrap().save().unwrap();
    let mut s = Settings::open_agent(cx, "docs");
    let name = s.with_agent_editor(|e, _| e.name_field());
    s.type_into(name, "writer");
    assert!(s.agent_dirty());
    assert!(agents_dir(&home).join("docs").exists(), "not before Save");
    s.click("agent-editor-save");
    s.saved();
    assert_eq!(s.agent_title(), "writer");
    assert!(agents_dir(&home).join("writer").join("agent.yaml").exists());

    // A shipped agent's name can't change: typing does nothing.
    s.click("agent-editor-back");
    s.click("agent-edit-qa");
    let name = s.with_agent_editor(|e, _| e.name_field());
    s.update(|_, window, cx| {
        let focus = gpui::Focusable::focus_handle(name.read(cx), cx);
        window.focus(&focus, cx);
    });
    s.h.cx.simulate_input("tester");
    s.settle();
    assert!(!s.agent_dirty());
    assert_eq!(s.with_agent_editor(|e, cx| e.name_field().read(cx).value().to_string()), "qa");
}

// ---- Settings ▸ Workspaces (`dt-workspace-settings-index`) -------------------

use crate::views::workspaces::WorkspacesPage;
use shelbi_app::settings::workspaces::fixtures::{write_pool, POOL};
use shelbi_app::settings::workspaces::{probe_key, Intent, Load};

impl Settings {
    /// Settings on Workspaces (its nav row: the tenth page has no chord),
    /// its page loaded from the test's home.
    fn open_workspaces(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.click("settings-nav-workspaces");
        s.load_workspaces();
        s
    }

    fn load_workspaces(&mut self) {
        let page = self.workspaces();
        self.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
        self.saved();
    }

    fn workspaces(&self) -> Entity<WorkspacesPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).workspaces(),
            _ => panic!("Settings is open"),
        })
    }

    fn pool_forms(&self) -> Vec<Intent> {
        self.read(|w, _| w.pool_forms.clone())
    }

    fn workspace_tags(&self, name: &str) -> Vec<String> {
        let page = self.workspaces();
        self.read(|_, cx| match page.read(cx).state().load() {
            Load::Loaded(index) => index
                .workspaces
                .iter()
                .find(|w| w.name == name)
                .map(|w| w.tags.iter().map(|t| t.name.clone()).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        })
    }
}

/// A pool small enough that both sections fit the test window.
const SMALL_POOL: &str = "\
machines:
  - name: This Mac
    kind: local
    work_dir: /tmp/my-project
  - name: Build server
    kind: ssh
    host: build-server
    work_dir: /home/me/my-project
    tags: [linux]
workspaces:
  - name: alpha
    machine: This Mac
    tags: [frontend]
  - name: charlie
    machine: Build server
";

#[gpui::test]
fn workspaces_sits_last_after_workflows_on_its_own_chord(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    let label = s.bounds("settings-project-label").unwrap();
    let issues = s.bounds("settings-nav-issues").unwrap();
    let workflows = s.bounds("settings-nav-workflows").unwrap();
    let workspaces = s.bounds("settings-nav-workspaces").unwrap();
    assert!(label.bottom() < issues.top() && issues.bottom() < workflows.top() && workflows.bottom() < workspaces.top());
    s.click("settings-nav-workspaces");
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Workspaces), Some(SettingsPage::Workspaces)));
    assert!(s.drawn("settings-page-workspaces") && s.drawn("workspaces-heading"));
    s.key(&crate::keys::test_keys::row_spec("ctrl-9"));
    assert_eq!(s.page(), Some(SettingsPage::Agents), "⌃9 is Agents'; Issues and the pages under it have no chord");
    s.key(&crate::keys::test_keys::row_spec("ctrl-4"));
    assert_eq!(s.page(), Some(SettingsPage::Terminal), "⌃4 stays Terminal's");
    s.click("settings-nav-workspaces");
    assert_eq!(s.page(), Some(SettingsPage::Workspaces));

    // Back from it returns to the view, as from any page.
    s.key("escape");
    assert_eq!(s.page(), None);
}

#[gpui::test]
fn the_workspaces_page_lists_the_pool_then_its_machines(cx: &mut TestAppContext) {
    let _home = Home::with_project("ws-rows", "alpha");
    write_pool("alpha", POOL);
    let mut s = Settings::open(cx);
    s.open_settings();
    s.click("settings-nav-workspaces");
    assert!(s.drawn("workspaces-loading"), "loading until the read lands");
    s.load_workspaces();
    assert!(!s.drawn("workspaces-loading"));
    for name in ["alpha", "bravo", "review", "charlie", "delta"] {
        let selector: &'static str = Box::leak(format!("workspace-row-{name}").into_boxed_str());
        assert!(s.drawn(selector), "{name}");
    }
    let alpha = s.bounds("workspace-row-alpha").unwrap();
    let delta = s.bounds("workspace-row-delta").unwrap();
    assert!(alpha.top() < delta.top(), "in declaration order");
    assert_eq!(s.workspace_tags("charlie"), ["linux"], "the machine's tag is charlie's");
    assert!(s.drawn("workspace-tag-charlie-linux"));
    assert!(s.drawn("workspace-tags-bravo"));
    assert!(s.drawn("workspace-slot-review"));
    let table = s.bounds("workspace-table").unwrap();
    let heading = s.bounds("machines-heading").unwrap();
    assert!(table.bottom() < heading.top(), "Machines under the table");
    assert!(!s.drawn("workspace-empty") && !s.drawn("workspace-failed"));
}

#[gpui::test]
fn a_remote_that_cant_be_reached_keeps_its_configuration(cx: &mut TestAppContext) {
    let _home = Home::with_project("ws-down", "alpha");
    write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_workspaces(cx);
    let page = s.workspaces();
    let status = |s: &Settings| {
        s.read(|_, cx| {
            let state = page.read(cx).state();
            let m = state.index().unwrap().machines[1].clone();
            state.status(&m).label()
        })
    };
    assert_eq!(status(&s), "Checking…");
    assert!(s.drawn("machine-status-Build server") && s.drawn("machine-dir-Build server"));
    s.update(|_, _, cx| {
        page.update(cx, |p, cx| {
            p.state_mut().set_reachability(std::collections::HashMap::from([(
                probe_key("Build server", "build-server"),
                shelbi_core::Reachability::unreachable("ssh: connect to host build-server port 22: Operation timed out"),
            )]));
            cx.notify();
        })
    });
    s.settle();
    assert_eq!(status(&s), "Unreachable");
    assert!(s.drawn("machine-error-Build server"), "SSH's reason under the machine");
    assert!(s.drawn("machine-dir-Build server") && s.drawn("machine-configure-Build server"));
    assert!(s.drawn("workspace-row-charlie"), "its workspaces stay listed");
    assert_eq!(status(&s), "Unreachable");

    // Tailscale says it's offline: that, and when it was last seen.
    s.update(|_, _, cx| {
        page.update(cx, |p, cx| {
            p.state_mut().set_reachability(std::collections::HashMap::from([(
                probe_key("Build server", "build-server"),
                shelbi_core::Reachability::Unreachable {
                    error: "offline · last seen 2h ago".into(),
                    offline: Some(shelbi_core::MachineOffline {
                        last_seen: Some(chrono::Utc::now() - chrono::TimeDelta::hours(2)),
                        expired: false,
                    }),
                },
            )]));
            cx.notify();
        })
    });
    s.settle();
    assert_eq!(status(&s), "Offline");
    assert!(s.drawn("machine-last-seen-Build server") && !s.drawn("machine-error-Build server"));
    s.click("settings-nav-workflows");
    assert_eq!(s.page(), Some(SettingsPage::Workflows), "the rest of Settings carries on");
}

#[gpui::test]
fn the_buttons_ask_the_window_for_their_forms(cx: &mut TestAppContext) {
    let _home = Home::with_project("ws-intents", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_workspaces(cx);
    // The workspace intents open their dialogs (Esc closes each).
    s.click("workspaces-new");
    assert!(s.drawn("workspace-dialog"));
    s.key("escape");
    s.click("workspace-edit-alpha");
    assert!(s.drawn("workspace-dialog"));
    s.key("escape");
    s.click("workspace-row-charlie");
    s.key("escape");
    s.click("workspace-more-alpha");
    assert!(s.drawn("workspace-menu"));
    s.click("workspace-menu-remove-alpha");
    assert!(!s.drawn("workspace-menu"), "the menu closes");
    assert!(s.drawn("workspace-remove-prompt"));
    s.key("escape");
    assert!(!s.drawn("workspace-dialog-scrim"));
    s.click("machines-add");
    s.key("escape");
    s.click("machine-configure-Build server");
    s.saved();
    assert_eq!(
        s.pool_forms(),
        [
            Intent::NewWorkspace,
            Intent::EditWorkspace("alpha".into()),
            Intent::EditWorkspace("charlie".into()),
            Intent::RemoveWorkspace("alpha".into()),
            Intent::AddMachine,
            Intent::ConfigureMachine("Build server".into()),
        ]
    );
    // Every intent opens its dialog; none opens the file the pool lives in.
    assert_eq!(opened(&file), 0);
    assert!(!s.drawn("workspaces-notice"));
    assert!(s.drawn("machine-form"));
}

#[gpui::test]
fn a_reread_that_finds_a_change_refreshes_the_window(cx: &mut TestAppContext) {
    let _home = Home::with_project("ws-reread", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_workspaces(cx);
    s.load_workspaces();
    assert_eq!(s.read(|w, _| w.pool_refreshes), 0, "nothing changed yet");
    let edited = std::fs::read_to_string(&file).unwrap().replace("tags: [frontend]", "tags: [frontend, web]");
    std::fs::write(&file, edited).unwrap();
    s.load_workspaces();
    assert_eq!(s.workspace_tags("alpha"), ["frontend", "web"]);
    assert_eq!(s.read(|w, _| w.pool_refreshes), 1, "the window rereads its feed");

    // A reread with nothing new doesn't.
    s.load_workspaces();
    assert_eq!(s.read(|w, _| w.pool_refreshes), 1);
}

#[gpui::test]
fn an_empty_pool_and_a_broken_config_have_their_own_states(cx: &mut TestAppContext) {
    let _home = Home::with_project("ws-states", "alpha");
    let file = write_pool("alpha", "machines:\n  - name: hub\n    kind: local\n    work_dir: /tmp\nworkspaces: []\n");
    let mut s = Settings::open_workspaces(cx);
    assert!(s.drawn("workspace-empty"), "no workspaces yet");
    assert!(s.drawn("machine-row-hub") && s.drawn("machine-status-hub"));
    assert!(!s.drawn("machine-error-hub"));

    std::fs::write(&file, "machines: [not yaml").unwrap();
    s.load_workspaces();
    assert!(s.drawn("workspaces-error"), "a failed reread keeps the rows, with its error");
    assert!(s.drawn("workspace-empty"));

    // A fresh page over the broken file: the error and Retry in place of
    // the table, no machines, and the rest of Settings still works.
    s.key("escape");
    s.open_settings();
    let page = s.workspaces();
    s.load_workspaces();
    assert!(s.read(|_, cx| matches!(page.read(cx).state().load(), Load::Failed(_))));
    assert!(s.drawn("workspace-failed") && s.drawn("workspace-retry"));
    // The table's frame holds the failure (its callout and Retry), no rows;
    // the machines go with the config.
    assert!(!s.drawn("workspace-rows") && !s.drawn("machines-heading"));
    write_pool("alpha", SMALL_POOL);
    s.click("workspace-retry");
    s.saved();
    assert!(s.drawn("workspace-row-alpha") && s.drawn("machines-heading"));
}

#[gpui::test]
fn switching_projects_reloads_workspaces_for_the_new_project(cx: &mut TestAppContext) {
    let home = Home::with_project("ws-switch", "alpha");
    write_pool("alpha", SMALL_POOL);
    crate::views::workflows_state::tests::write_project(&home.root, "beta");
    let (hub, _feeds) = crate::feeds::tests::canned_hub();
    cx.update(|cx| cx.set_global(hub));
    let mut s = Settings::open_workspaces(cx);
    let before = s.workspaces();
    assert!(s.drawn("workspace-row-charlie"));
    s.update(|w, window, cx| w.switch_to("beta", window, cx));
    s.saved();
    assert_eq!(s.page(), Some(SettingsPage::Workspaces), "still on Workspaces");
    let after = s.workspaces();
    assert_ne!(before.entity_id(), after.entity_id(), "a fresh page");
    assert_eq!(s.read(|_, cx| after.read(cx).state().project().to_string()), "beta");
    assert!(!s.drawn("workspace-row-charlie"), "alpha's rows went with its page");
    s.load_workspaces();
    assert!(s.drawn("workspace-row-alpha") && !s.drawn("workspace-row-charlie"), "beta's one workspace");
}

#[gpui::test]
fn a_long_name_and_path_clip_inside_their_column(cx: &mut TestAppContext) {
    let _home = Home::with_project("ws-long", "alpha");
    let long = "a-very-long-workspace-name-that-keeps-going-well-past-its-column-and-then-some-more";
    write_pool(
        "alpha",
        &format!(
            "machines:\n  - name: hub\n    kind: local\n    work_dir: /tmp/{0}/{0}/{0}\nworkspaces:\n  - name: {long}\n    machine: hub\n",
            "deeply-nested-directory-name-for-the-project"
        ),
    );
    let mut s = Settings::open_workspaces(cx);
    let name: &'static str = Box::leak(format!("workspace-cell-{long}-workspace-name").into_boxed_str());
    let path: &'static str = Box::leak(format!("workspace-cell-{long}-workspace-secondary").into_boxed_str());
    let tags: &'static str = Box::leak(format!("workspace-tags-{long}").into_boxed_str());
    let tags = s.bounds(tags).expect("the tags column");
    for selector in [name, path] {
        let b = s.bounds(selector).expect(selector);
        assert!(b.right() < tags.left(), "{selector} stops short of the columns after it");
    }
    let row: &'static str = Box::leak(format!("workspace-row-{long}").into_boxed_str());
    let table = s.bounds("workspace-table").unwrap();
    assert!(s.bounds(row).unwrap().right() <= table.right());
}

// ---- Add machine / Configure machine (`dt-machine-settings-forms`) ---------

use crate::views::machine_form::tests::{recording_readiness, recording_records, save_with, QuietOps, Records};
use crate::views::machine_form::{Engine as MachineEngine, MachineFormView};
use crate::views::machine_form_state::{
    samples, Check, CheckOutcome, Field as MachineField, Focus as MachineFocus, ReadinessIntent,
};

impl Settings {
    /// Settings ▸ Workspaces over `pool`, the machine form saving through
    /// the shared service over `ops`.
    fn open_machines(cx: &mut TestAppContext, ops: QuietOps) -> Settings {
        cx.update(|cx| {
            cx.set_global(MachineEngine {
                save: save_with(ops),
                readiness: recording_readiness(CheckOutcome::Checked(samples::needs_cli())).0,
                record: recording_records().0,
            })
        });
        Settings::open_workspaces(cx)
    }

    fn machine_form(&self) -> Option<Entity<MachineFormView>> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).machine_form(),
            _ => None,
        })
    }

    fn form(&self) -> Entity<MachineFormView> {
        self.machine_form().expect("the machine form is open")
    }

    fn form_text(&self, field: MachineField) -> String {
        let form = self.form();
        self.read(|_, cx| form.read(cx).input(field).read(cx).value().to_string())
    }

    fn type_in_form(&mut self, field: MachineField, text: &str) {
        let input = {
            let form = self.form();
            self.read(|_, cx| form.read(cx).input(field).clone())
        };
        self.type_into(input, text);
    }

    fn form_focused(&mut self, field: MachineField) -> bool {
        let form = self.form();
        let handle = self.read(|_, cx| gpui::Focusable::focus_handle(form.read(cx).input(field).read(cx), cx));
        self.h.cx.update(|window, _| handle.is_focused(window))
    }

    fn machine_names(&self) -> Vec<String> {
        let page = self.workspaces();
        self.read(|_, cx| match page.read(cx).state().load() {
            Load::Loaded(index) => index.machines.iter().map(|m| m.name.clone()).collect(),
            _ => Vec::new(),
        })
    }
}

#[gpui::test]
fn add_machine_saves_a_validated_ssh_draft(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-add", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    assert!(s.drawn("machine-form-layer") && s.drawn("machine-form"));
    assert!(s.drawn("machine-host") && s.drawn("machine-check"), "an SSH draft");
    for field in [MachineField::Name, MachineField::Host, MachineField::WorkDir, MachineField::Tags] {
        assert_eq!(s.form_text(field), "", "no sample values");
    }
    assert!(s.form_focused(MachineField::Name), "the keyboard starts on Name");
    assert_eq!(s.pool_forms(), [Intent::AddMachine]);
    assert_eq!(opened(&file), 0, "no YAML file opened");

    s.type_in_form(MachineField::Name, "GPU box");
    s.type_in_form(MachineField::Host, "gpu-alias");
    s.type_in_form(MachineField::WorkDir, "/srv/my project");
    s.type_in_form(MachineField::Tags, "gpu, linux");
    let refreshes = s.read(|w, _| w.pool_refreshes);
    s.click("machine-form-confirm");
    s.saved();

    assert!(s.machine_form().is_none(), "the form closed");
    let p = shelbi_state::load_project("alpha").unwrap();
    let m = p.machine("GPU box").expect("declared");
    assert_eq!(m.kind, shelbi_core::MachineKind::Ssh);
    assert_eq!(m.host.as_deref(), Some("gpu-alias"), "an SSH config alias, as typed");
    assert_eq!(m.work_dir, std::path::PathBuf::from("/srv/my project"));
    assert_eq!(m.tags, ["gpu", "linux"]);
    assert_eq!(s.machine_names(), ["This Mac", "Build server", "GPU box"], "the page reread");
    assert!(s.drawn("machine-row-GPU box"));
    assert_eq!(s.read(|w, _| w.pool_refreshes), refreshes + 1, "the sidebar follows");
    assert!(s.page_focused(), "the keys go back where they were");
}

#[gpui::test]
fn configure_opens_the_machines_values_and_saves_its_tags_for_its_workspaces(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-configure", "alpha");
    let file = write_pool(
        "alpha",
        &SMALL_POOL.replace("    tags: [linux]\n", "    tags: [linux]\n    forward: tcp # pinned by hand\n"),
    );
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machine-configure-Build server");
    assert_eq!(s.form_text(MachineField::Name), "Build server");
    assert_eq!(s.form_text(MachineField::Host), "build-server");
    assert_eq!(s.form_text(MachineField::WorkDir), "/home/me/my-project");
    assert_eq!(s.form_text(MachineField::Tags), "linux");
    let description = s.read(|_, cx| s.form().read(cx).state().description());
    assert_eq!(description, "Runs 1 workspace for this project.");

    s.type_in_form(MachineField::Tags, "linux, gpu");
    s.click("machine-form-confirm");
    s.saved();
    assert!(s.machine_form().is_none());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("forward: tcp # pinned by hand"), "the field the form doesn't own survives:\n{text}");
    let p = shelbi_state::load_project("alpha").unwrap();
    assert_eq!(p.machine("Build server").unwrap().forward, Some(shelbi_core::ForwardMode::Tcp));
    assert_eq!(s.workspace_tags("charlie"), ["gpu", "linux"], "charlie inherits the new tag");
}

#[gpui::test]
fn this_macs_form_has_no_ssh_and_chooses_its_folder(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-local", "alpha");
    write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machine-configure-This Mac");
    assert!(s.drawn("machine-name") && s.drawn("machine-work-dir") && s.drawn("machine-browse"));
    assert!(!s.drawn("machine-host") && !s.drawn("machine-check"), "nothing SSH");
    assert_eq!(s.form_text(MachineField::WorkDir), "/tmp/my-project");
    let form = s.form();
    let picked = std::env::temp_dir().join("My Projects").join("app");
    s.update(|_, window, cx| form.update(cx, |f, cx| f.folder_picked(Some(&picked), window, cx)));
    s.settle();
    s.click("machine-form-confirm");
    s.saved();
    let p = shelbi_state::load_project("alpha").unwrap();
    let m = p.machine("This Mac").unwrap();
    assert_eq!((m.kind, m.work_dir.clone()), (shelbi_core::MachineKind::Local, picked), "still local");
}

#[gpui::test]
fn a_local_tilde_expands_here_and_a_remote_one_is_refused(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-tilde", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "box");
    s.type_in_form(MachineField::WorkDir, "~/my project");
    s.click("machine-form-confirm");
    s.saved();
    assert!(s.machine_form().is_some(), "the draft stays");
    assert!(s.drawn("machine-work-dir-error"), "never expanded against this Mac's home");
    assert_eq!(s.form_text(MachineField::WorkDir), "~/my project");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "nothing written");
    s.key("escape");

    s.click("machine-configure-This Mac");
    s.type_in_form(MachineField::WorkDir, "~/my project");
    s.click("machine-form-confirm");
    s.saved();
    // Windows sets no `$HOME`: the expansion uses the profile folder there.
    let home_dir = shelbi_core::home_dir().unwrap();
    let p = shelbi_state::load_project("alpha").unwrap();
    assert_eq!(p.machine("This Mac").unwrap().work_dir, home_dir.join("my project"));
}

#[gpui::test]
fn a_duplicate_name_keeps_the_draft_with_its_error(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-dup", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "build server");
    s.type_in_form(MachineField::Host, "other-host");
    s.type_in_form(MachineField::WorkDir, "/srv/p");
    s.key("enter");
    s.saved();
    assert!(s.drawn("machine-name-error"), "on the field");
    assert!(s.form_focused(MachineField::Name), "the keyboard goes to it");
    assert_eq!(s.form_text(MachineField::Host), "other-host", "the draft stays");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    s.type_in_form(MachineField::Name, "build server 2");
    assert!(!s.drawn("machine-name-error"), "editing clears it");
}

#[gpui::test]
fn moving_a_machine_with_an_active_workspace_is_refused(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-unsafe", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let ops = QuietOps {
        active: Some(("charlie".into(), "t-1".into())),
        ..QuietOps::default()
    };
    let mut s = Settings::open_machines(cx, ops);
    s.click("machine-configure-Build server");
    s.type_in_form(MachineField::WorkDir, "/srv/elsewhere");
    s.click("machine-form-confirm");
    s.saved();
    assert!(s.drawn("machine-form-error"), "why, over the actions");
    assert_eq!(s.form_text(MachineField::WorkDir), "/srv/elsewhere");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "no workspace orphaned");

    // Its rename alone is safe: its workspaces follow it.
    s.type_in_form(MachineField::WorkDir, "/home/me/my-project");
    s.type_in_form(MachineField::Name, "Builder");
    s.click("machine-form-confirm");
    s.saved();
    assert!(s.machine_form().is_none());
    let p = shelbi_state::load_project("alpha").unwrap();
    assert_eq!(p.workspace("charlie").unwrap().machine, "Builder");
}

#[gpui::test]
fn a_change_made_elsewhere_meanwhile_is_a_conflict(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-conflict", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machine-configure-Build server");
    let elsewhere = std::fs::read_to_string(&file).unwrap().replace("tags: [linux]", "tags: [linux, arm]");
    std::fs::write(&file, &elsewhere).unwrap();
    s.type_in_form(MachineField::Tags, "x86");
    s.click("machine-form-confirm");
    s.saved();
    assert!(s.drawn("machine-form-error"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), elsewhere, "the other edit isn't overwritten");
    assert_eq!(s.form_text(MachineField::Tags), "x86");
}

#[gpui::test]
fn cancel_and_escape_discard_the_draft(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-cancel", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "box");
    s.key("escape");
    assert!(s.machine_form().is_none());
    assert_eq!(s.page(), Some(SettingsPage::Workspaces), "Esc closed only the form");
    assert!(s.page_focused());
    s.click("machine-configure-Build server");
    s.type_in_form(MachineField::Tags, "zzz");
    s.click("machine-form-cancel");
    assert!(s.machine_form().is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);

    // A fresh form doesn't remember the discarded draft.
    s.click("machines-add");
    assert_eq!(s.form_text(MachineField::Name), "");
}

#[gpui::test]
fn the_keyboard_moves_through_the_form(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-keys", "alpha");
    write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    s.key("tab");
    assert!(s.form_focused(MachineField::Host));
    s.key("tab");
    assert!(s.form_focused(MachineField::WorkDir));
    s.key("shift-tab");
    s.key("shift-tab");
    assert!(s.form_focused(MachineField::Name));
    s.key(&crate::keys::test_keys::row_spec("ctrl-9"));
    assert_eq!(s.page(), Some(SettingsPage::Workspaces), "the sidebar's chords wait for the form");
    assert!(s.machine_form().is_some());
}

#[gpui::test]
fn a_connection_check_writes_nothing_and_goes_stale_with_the_host(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-check", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let (readiness, seen) = recording_readiness(CheckOutcome::Checked(samples::needs_cli()));
    cx.update(|cx| {
        cx.set_global(MachineEngine {
            save: save_with(QuietOps::default()),
            readiness,
            record: recording_records().0,
        })
    });
    let mut s = Settings::open_workspaces(cx);
    s.click("machine-configure-Build server");
    let check = |s: &Settings| s.read(|_, cx| s.form().read(cx).state().check().clone());
    assert_eq!(check(&s), Check::NotChecked, "never the successful fixture");
    assert!(!s.drawn("machine-setup"));
    s.click("machine-test");
    s.saved();
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].intent, ReadinessIntent::Test);
    assert_eq!(requests[0].target.host, "build-server");
    assert_eq!(requests[0].target.machine.as_deref(), Some("Build server"));
    assert!(s.drawn("machine-setup"), "the check asks for the CLI");
    s.click("machine-setup");
    s.saved();
    assert_eq!(seen.lock().unwrap()[1].intent, ReadinessIntent::InstallCli);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "checks never touch the config");

    s.type_in_form(MachineField::Host, "build-2");
    assert_eq!(check(&s), Check::NotChecked, "a new host isn't checked");
    assert!(!s.drawn("machine-setup"));
}

/// Set Up on a typed host: its check, the install it found was needed and
/// the check after, from the one press (`tn-setup-ui`).
#[gpui::test]
fn set_up_checks_then_installs_from_one_press(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-set-up", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    cx.update(|cx| {
        cx.set_global(MachineEngine {
            save: save_with(QuietOps::default()),
            readiness: std::sync::Arc::new(move |request: &_, _| {
                let request: &shelbi_app::settings::machine_check::ReadinessRequest = request;
                log.lock().unwrap().push((request.intent, request.target.host.clone()));
                CheckOutcome::Checked(match request.intent {
                    ReadinessIntent::InstallCli => samples::ready(),
                    _ => samples::needs_cli(),
                })
            }),
            record: recording_records().0,
        })
    });
    let mut s = Settings::open_workspaces(cx);
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "GPU box");
    s.type_in_form(MachineField::Host, "gpu-alias");
    s.type_in_form(MachineField::WorkDir, "/srv/p");
    s.saved();
    assert!(seen.lock().unwrap().is_empty(), "typing a host runs nothing");
    assert!(!s.drawn("machine-stages"), "nor shows a checklist");

    s.click("machine-setup");
    s.saved();
    let host = "gpu-alias".to_string();
    assert_eq!(*seen.lock().unwrap(), [(ReadinessIntent::Test, host.clone()), (ReadinessIntent::InstallCli, host)]);
    assert_eq!(s.check_title(), "Connection successful");
    assert!(s.drawn("machine-stages"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "setting up adds no machine");
}

/// `tn-ping`: a failed check is on screen before anything else is asked, and
/// what was found out is added to it.
#[gpui::test]
fn a_failed_check_shows_before_what_was_found_out(cx: &mut TestAppContext) {
    use shelbi_state::tailnet::{FailedPart, Failure};
    const FOUND: &str = "Tailscale reaches devbox directly (6 ms), but nothing accepted SSH there.";
    let _home = Home::with_project("mf-explain", "alpha");
    write_pool("alpha", SMALL_POOL);
    let failure = Failure { part: FailedPart::Ssh, line: Some("Connection refused".into()), approval: None };
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (log, failed) = (seen.clone(), failure.clone());
    cx.update(|cx| {
        cx.set_global(MachineEngine {
            save: save_with(QuietOps::default()),
            readiness: std::sync::Arc::new(move |request: &_, _| {
                let request: &shelbi_app::settings::machine_check::ReadinessRequest = request;
                log.lock().unwrap().push((request.intent, request.failure.clone()));
                match request.intent {
                    ReadinessIntent::Explain => CheckOutcome::Explained(Some(FOUND.into())),
                    _ => {
                        let mut report = samples::unreachable();
                        report.failure = Some(failed.clone());
                        CheckOutcome::Checked(report)
                    }
                }
            }),
            record: recording_records().0,
        })
    });
    let mut s = Settings::open_workspaces(cx);
    s.click("machine-configure-Build server");
    let detail = |s: &Settings| s.read(|_, cx| s.form().read(cx).state().panel().detail);
    let form = s.form();
    // What each redraw of the form showed, as (title, detail).
    let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let _watch = s.h.cx.update(|_, cx| {
        let shown = shown.clone();
        cx.observe(&form, move |form, cx| {
            let panel = form.read(cx).state().panel();
            shown.borrow_mut().push((panel.title, panel.detail));
        })
    });
    s.click("machine-test");
    s.saved();
    assert_eq!(*seen.lock().unwrap(), [(ReadinessIntent::Test, None), (ReadinessIntent::Explain, Some(failure))]);
    let after = detail(&s);
    assert!(after.contains(FOUND), "{after}");
    let first = shown.borrow().iter().find(|(title, _)| title == "Couldn’t connect").cloned();
    let (_, first) = first.expect("the failure showed");
    assert!(!first.contains(FOUND) && after.starts_with(&first), "{first} / {after}");
}

/// Cancel stops the install's own flag, and its answer is dropped.
#[gpui::test]
fn cancel_stops_a_set_up(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let _home = Home::with_project("mf-set-up-cancel", "alpha");
    write_pool("alpha", SMALL_POOL);
    let (mut s, records) = Settings::open_checked(cx, CheckOutcome::Checked(samples::needs_cli()));
    s.click("machine-configure-Build server");
    s.click("machine-test");
    s.saved();
    let flag = s.press_unparked(MachineFocus::Setup);
    let form = s.form();
    s.h.cx.update(|window, cx| form.update(cx, |f, cx| f.press_button(MachineFocus::Setup, window, cx)));
    s.saved();
    assert!(flag.load(Ordering::Acquire), "Cancel reaches the install");
    assert_eq!(s.check_title(), "Setup stopped");
    assert!(records.lock().unwrap().is_empty());
}

impl Settings {
    /// Settings ▸ Workspaces whose machine checks answer `outcome`, recording
    /// what they'd write to the machine records.
    fn open_checked(cx: &mut TestAppContext, outcome: CheckOutcome) -> (Settings, Records) {
        let (record, records) = recording_records();
        cx.update(|cx| {
            cx.set_global(MachineEngine {
                save: save_with(QuietOps::default()),
                readiness: recording_readiness(outcome).0,
                record,
            })
        });
        (Settings::open_workspaces(cx), records)
    }

    fn check_title(&self) -> String {
        self.read(|_, cx| self.form().read(cx).state().panel().title)
    }

    /// Press `focus` without letting its work run, and the check's stop flag.
    fn press_unparked(&mut self, focus: MachineFocus) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        let form = self.form();
        self.h
            .cx
            .update(|window, cx| form.update(cx, |f, cx| f.press_button(focus, window, cx)));
        self.read(|_, cx| form.read(cx).running_flag()).expect("a check is running")
    }
}

/// devbox, a machine the project has, and one that is offline.
fn stage_tailnet(cx: &mut TestAppContext) {
    use crate::views::launch::tests::{peer, stage_peers};
    use shelbi_app::launch::TailnetPeer;
    let gone = TailnetPeer {
        state: shelbi_state::tailnet::PeerState::Offline,
        last_seen: Some(chrono::Utc::now() - chrono::TimeDelta::hours(2)),
        ..peer("ohmacky", "ohmacky.tail0000.ts.net")
    };
    let added = TailnetPeer { added: true, ..peer("build-server", "build-server") };
    stage_peers(cx, vec![TailnetPeer { alias: true, ..peer("devbox", "jlong@devbox") }, added, gone]);
}

#[gpui::test]
fn add_machine_picks_from_the_tailnet_by_mouse(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-tailnet", "alpha");
    write_pool("alpha", SMALL_POOL);
    stage_tailnet(cx);
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    s.click("tailnet-button");
    assert!(s.drawn("tailnet-menu") && s.drawn("tailnet-mark-0"));
    assert!(s.drawn("tailnet-offline-2") && !s.drawn("tailnet-offline-0"));
    s.click("tailnet-peer-1");
    assert!(s.drawn("tailnet-menu"), "one the project has can't be picked");
    assert_eq!(s.form_text(MachineField::Host), "");
    s.click("tailnet-peer-2");
    assert!(!s.drawn("tailnet-menu"));
    assert_eq!(s.form_text(MachineField::Host), "ohmacky.tail0000.ts.net");
    assert_eq!(s.form_text(MachineField::Name), "ohmacky");
    assert!(s.form_focused(MachineField::Host));
    let form = s.form();
    assert!(s.read(|_, cx| *form.read(cx).state().check() == Check::NotChecked), "nothing is tested");
    assert_eq!(s.machine_names(), ["This Mac", "Build server"], "or saved");

    // A name the user wrote is kept.
    s.type_in_form(MachineField::Name, "Build box");
    s.click("tailnet-button");
    s.click("tailnet-peer-0");
    assert_eq!(s.form_text(MachineField::Host), "jlong@devbox");
    assert_eq!(s.form_text(MachineField::Name), "Build box");
    s.type_in_form(MachineField::WorkDir, "/srv/p");
    s.click("machine-form-confirm");
    s.saved();
    let p = shelbi_state::load_project("alpha").unwrap();
    assert_eq!(p.machine("Build box").unwrap().host.as_deref(), Some("jlong@devbox"));
}

#[gpui::test]
fn add_machine_picks_from_the_tailnet_by_keyboard(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-tailnet-keys", "alpha");
    write_pool("alpha", SMALL_POOL);
    stage_tailnet(cx);
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    // Name, SSH host, Tailnet.
    s.h.cx.simulate_keystrokes("tab tab space");
    s.settle();
    assert!(s.drawn("tailnet-menu"));
    s.h.cx.simulate_keystrokes("escape");
    s.settle();
    assert!(!s.drawn("tailnet-menu") && s.machine_form().is_some(), "Esc closes only the menu");
    assert_eq!(s.form_text(MachineField::Host), "");
    s.h.cx.simulate_keystrokes("down down enter");
    s.settle();
    assert_eq!(s.form_text(MachineField::Host), "ohmacky.tail0000.ts.net", "past the one already added");
    assert_eq!(s.form_text(MachineField::Name), "ohmacky");
    assert!(s.form_focused(MachineField::Host));
    s.h.cx.simulate_keystrokes("escape");
    s.settle();
    assert!(s.machine_form().is_none(), "the form's own again");
}

#[gpui::test]
fn the_tailnet_is_offered_only_to_add_a_machine_and_only_when_there_is_one(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-no-tailnet", "alpha");
    write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    assert!(s.drawn("machine-host-input") && !s.drawn("tailnet-button"));
    s.h.cx.simulate_keystrokes("tab tab");
    s.settle();
    assert!(s.form_focused(MachineField::WorkDir), "today's Tab order");
    s.click("machine-form-cancel");

    let asked = std::sync::Arc::new(std::sync::Mutex::new(0));
    let reads = asked.clone();
    s.h.cx.update(|_, cx| {
        cx.set_global(crate::platform::launch::StagedPeers(std::sync::Arc::new(move || {
            *reads.lock().unwrap() += 1;
            vec![crate::views::launch::tests::peer("devbox", "devbox")]
        })))
    });
    s.click("machine-configure-Build server");
    assert!(s.drawn("machine-host-input") && !s.drawn("tailnet-button"));
    assert_eq!(*asked.lock().unwrap(), 0, "it isn't asked");
}

#[gpui::test]
fn a_verified_draft_is_recorded_only_once_it_is_added(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-verified-add", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let (mut s, records) = Settings::open_checked(cx, CheckOutcome::Checked(samples::ready()));
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "GPU box");
    s.type_in_form(MachineField::Host, "gpu-alias");
    s.type_in_form(MachineField::WorkDir, "/srv/my project");
    s.click("machine-test");
    s.saved();
    assert_eq!(s.check_title(), "Connection successful");
    assert!(s.drawn("machine-check-title"));
    assert!(records.lock().unwrap().is_empty(), "an unsaved draft records nothing");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "a check writes no config");

    s.click("machine-form-confirm");
    s.saved();
    assert!(s.machine_form().is_none());
    assert_eq!(
        *records.lock().unwrap(),
        [("GPU box".to_string(), "gpu-alias".to_string(), true)],
        "recorded under the saved name, bound to its host"
    );
}

#[gpui::test]
fn cancelling_a_verified_draft_records_nothing(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-verified-cancel", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let before = std::fs::read_to_string(&file).unwrap();
    let (mut s, records) = Settings::open_checked(cx, CheckOutcome::Checked(samples::ready()));
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "GPU box");
    s.type_in_form(MachineField::Host, "gpu-alias");
    s.type_in_form(MachineField::WorkDir, "/srv/p");
    s.click("machine-test");
    s.saved();
    s.key("escape");
    s.saved();
    assert!(s.machine_form().is_none());
    assert!(records.lock().unwrap().is_empty());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
}

#[gpui::test]
fn an_unverified_save_records_nothing(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-unverified", "alpha");
    write_pool("alpha", SMALL_POOL);
    let (mut s, records) = Settings::open_checked(cx, CheckOutcome::Checked(samples::needs_cli()));
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "GPU box");
    s.type_in_form(MachineField::Host, "gpu-alias");
    s.type_in_form(MachineField::WorkDir, "/srv/p");
    s.click("machine-test");
    s.saved();
    assert_eq!(s.check_title(), "Shelbi CLI needed");
    s.click("machine-form-confirm");
    s.saved();
    assert!(shelbi_state::load_project("alpha").unwrap().machine("GPU box").is_some(), "saving isn't gated");
    assert!(records.lock().unwrap().is_empty());
}

#[gpui::test]
fn a_configured_machine_verified_at_its_saved_host_is_recorded_and_an_edit_unverifies(cx: &mut TestAppContext) {
    let _home = Home::with_project("mf-verified-configure", "alpha");
    write_pool("alpha", SMALL_POOL);
    let (mut s, records) = Settings::open_checked(cx, CheckOutcome::Checked(samples::ready()));
    s.click("machine-configure-Build server");
    s.click("machine-test");
    s.saved();
    assert_eq!(s.check_title(), "Connection successful");
    assert_eq!(
        *records.lock().unwrap(),
        [("Build server".to_string(), "build-server".to_string(), true)]
    );
    s.type_in_form(MachineField::WorkDir, "/srv/elsewhere");
    assert_eq!(s.check_title(), "Not checked", "editing the directory drops the success");
    s.type_in_form(MachineField::Host, "build-2");
    s.click("machine-test");
    s.saved();
    assert_eq!(records.lock().unwrap().len(), 1, "a new host isn't the committed one until saved");
}

#[gpui::test]
fn closing_the_form_or_editing_its_host_stops_the_running_check(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering;
    let _home = Home::with_project("mf-cancel-check", "alpha");
    write_pool("alpha", SMALL_POOL);
    let (mut s, records) = Settings::open_checked(cx, CheckOutcome::Checked(samples::ready()));
    s.click("machine-configure-Build server");
    let flag = s.press_unparked(MachineFocus::Test);
    assert!(!flag.load(Ordering::Acquire));
    // Typed into the host before the check's work runs.
    let host = {
        let form = s.form();
        s.read(|_, cx| form.read(cx).input(MachineField::Host).clone())
    };
    s.h.cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(host.read(cx), cx);
        window.focus(&focus, cx);
    });
    s.h.cx.simulate_input("x");
    s.settle();
    assert_ne!(s.form_text(MachineField::Host), "build-server");
    assert!(flag.load(Ordering::Acquire), "an edit stops the stale check");
    assert_eq!(s.check_title(), "Not checked", "and its answer is dropped");

    let flag = s.press_unparked(MachineFocus::Test);
    let form = s.form();
    s.h.cx.update(|_, cx| form.update(cx, |_, cx| cx.emit(crate::views::machine_form::MachineFormEvent::Cancelled)));
    s.saved();
    assert!(s.machine_form().is_none());
    assert!(flag.load(Ordering::Acquire), "closing stops it");
    assert!(records.lock().unwrap().is_empty(), "a closed form takes no answer");
}

#[gpui::test]
fn switching_projects_closes_the_form(cx: &mut TestAppContext) {
    let home = Home::with_project("mf-switch", "alpha");
    write_pool("alpha", SMALL_POOL);
    crate::views::workflows_state::tests::write_project(&home.root, "beta");
    let (hub, _feeds) = crate::feeds::tests::canned_hub();
    cx.update(|cx| cx.set_global(hub));
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "box");
    s.update(|w, window, cx| w.switch_to("beta", window, cx));
    s.saved();
    assert!(s.machine_form().is_none(), "alpha's draft went with its page");
    assert!(!s.drawn("machine-form-layer"));
    let beta = shelbi_state::load_project("beta").unwrap();
    assert!(beta.machine("box").is_none());
}

#[gpui::test]
fn an_in_repo_project_saves_machines_to_its_local_half(cx: &mut TestAppContext) {
    let home = Home::with_project("mf-in-repo", "alpha");
    let projects = home.root.join("projects");
    let repo = home.root.join("repo");
    std::fs::create_dir_all(repo.join(".shelbi")).unwrap();
    let shared = "name: My project\ndefault_branch: main\ndefault_workflow: task\norchestrator:\n  runner: claude\n\
                  agent_runners:\n  claude:\n    command: claude\n    flags: []\n";
    std::fs::write(repo.join(".shelbi/project.yaml"), shared).unwrap();
    let local = projects.join("alpha").join("local.yaml");
    std::fs::write(&local, format!("repo: {}\n{SMALL_POOL}", repo.display())).unwrap();
    std::fs::remove_file(projects.join("alpha.yaml")).unwrap();
    let mut s = Settings::open_machines(cx, QuietOps::default());
    s.click("machines-add");
    s.type_in_form(MachineField::Name, "arm box");
    s.type_in_form(MachineField::Host, "arm");
    s.type_in_form(MachineField::WorkDir, "/srv/p");
    s.click("machine-form-confirm");
    s.saved();
    assert!(s.machine_form().is_none());
    assert!(std::fs::read_to_string(&local).unwrap().contains("arm box"));
    assert_eq!(std::fs::read_to_string(repo.join(".shelbi/project.yaml")).unwrap(), shared, "the committed half is untouched");
    assert!(s.drawn("machine-row-arm box"));
}

// ---- The workspace dialogs (`dt-workspace-settings-forms`) -------------------

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use shelbi_core::{Machine, Project, WorkspaceSpec};
use shelbi_orchestrator::pool_admin::{HookWiring, PoolOps, SessionState, WorktreeState};

use crate::views::workspace_dialog::{DialogService, WorkspaceDialog};

/// The fixture repo's worktree for `name`, as the form shows a local path
/// (joined with this OS's separator).
fn wt(name: &str) -> String {
    std::path::Path::new("/tmp/my-project").join(".shelbi").join("wt").join(name).display().to_string()
}
use shelbi_app::settings::workspace_form::Focus as Ctl;

/// The machines as the dialogs' service sees them: which worktrees exist
/// (by machine and workspace), which workspaces have an active task or work
/// at risk, and every side effect asked for.
#[derive(Default)]
struct FakeOps {
    present: Mutex<HashSet<(String, String)>>,
    active: Mutex<HashMap<String, String>>,
    at_risk: Mutex<HashMap<String, String>>,
    calls: Mutex<Vec<String>>,
}

impl FakeOps {
    /// SMALL_POOL's worktrees, all clean.
    fn small_pool() -> Arc<FakeOps> {
        let ops = FakeOps::default();
        for (m, w) in [("This Mac", "alpha"), ("Build server", "charlie")] {
            ops.present.lock().unwrap().insert((m.into(), w.into()));
        }
        Arc::new(ops)
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn call(&self, c: String) {
        self.calls.lock().unwrap().push(c);
    }
}

impl PoolOps for FakeOps {
    fn check_version(&self) -> Result<(), String> {
        Ok(())
    }
    fn active_task(&self, _: &Project, workspace: &str) -> Result<Option<String>, String> {
        Ok(self.active.lock().unwrap().get(workspace).cloned())
    }
    fn open_assignments(&self, _: &Project, workspace: &str) -> Result<Vec<String>, String> {
        Ok(self.active.lock().unwrap().get(workspace).cloned().into_iter().collect())
    }
    fn session(&self, _: &Project, _: &WorkspaceSpec) -> SessionState {
        SessionState::Dead
    }
    fn worktree(&self, machine: &Machine, w: &WorkspaceSpec) -> WorktreeState {
        if let Some(reason) = self.at_risk.lock().unwrap().get(&w.name) {
            return WorktreeState::AtRisk(reason.clone());
        }
        if self.present.lock().unwrap().contains(&(machine.name.clone(), w.name.clone())) {
            WorktreeState::Clean
        } else {
            WorktreeState::Missing
        }
    }
    fn materialize(&self, _: &Project, machine: &Machine, w: &WorkspaceSpec) -> Result<(), String> {
        self.call(format!("materialize {} {:?} {}", machine.name, machine.kind, w.name));
        self.present.lock().unwrap().insert((machine.name.clone(), w.name.clone()));
        Ok(())
    }
    fn wire_hooks(&self, _: &Project, _: &Machine, _: &WorkspaceSpec) -> Result<HookWiring, String> {
        Ok(HookWiring::Wired)
    }
    fn move_worktree(&self, _: &Project, machine: &Machine, from: &WorkspaceSpec, to: &WorkspaceSpec) -> Result<(), String> {
        self.call(format!("move {} {} {}", machine.name, from.name, to.name));
        let mut present = self.present.lock().unwrap();
        present.remove(&(machine.name.clone(), from.name.clone()));
        present.insert((machine.name.clone(), to.name.clone()));
        Ok(())
    }
    fn remove_worktree(&self, _: &Project, machine: &Machine, w: &WorkspaceSpec) -> Result<(), String> {
        self.call(format!("remove {} {}", machine.name, w.name));
        self.present.lock().unwrap().remove(&(machine.name.clone(), w.name.clone()));
        Ok(())
    }
    fn kill_session(&self, _: &Project, w: &WorkspaceSpec) -> Result<(), String> {
        self.call(format!("kill {}", w.name));
        Ok(())
    }
}

impl Settings {
    /// Settings ▸ Workspaces over SMALL_POOL, the dialogs' service over
    /// `ops`.
    fn open_pool_dialogs(cx: &mut TestAppContext, ops: &Arc<FakeOps>) -> Settings {
        let service = shelbi_orchestrator::pool_admin::workspace_service_with(ops.clone());
        cx.update(|cx| cx.set_global(DialogService(service)));
        Settings::open_workspaces(cx)
    }

    fn dialog(&self) -> Option<Entity<WorkspaceDialog>> {
        self.read(|w, _| w.pool_dialog())
    }

    fn with_dialog<R>(&self, f: impl FnOnce(&WorkspaceDialog, &App) -> R) -> R {
        let dialog = self.dialog().expect("a dialog is open");
        self.read(|_, cx| f(dialog.read(cx), cx))
    }

    fn field(&self, focus: Ctl) -> String {
        self.with_dialog(|d, cx| d.input(focus).read(cx).value().to_string())
    }

    /// Replace a dialog field's text by typing, as the user would.
    fn type_in(&mut self, focus: Ctl, text: &str) {
        let input = self.with_dialog(|d, _| d.input(focus));
        self.update(|_, window, cx| {
            let handle = gpui::Focusable::focus_handle(input.read(cx), cx);
            window.focus(&handle, cx);
            input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        });
        self.h.cx.simulate_input(text);
        self.settle();
    }

    fn dialog_focus(&self) -> Ctl {
        self.with_dialog(|d, _| d.form().expect("a form").focus())
    }

    /// Which page button holds the keyboard.
    fn page_focus(&mut self) -> Option<String> {
        let page = self.workspaces();
        self.h.cx.update(|window, cx| page.read(cx).focused(window, cx))
    }

    fn declared(&self) -> Vec<WorkspaceSpec> {
        shelbi_state::load_project("alpha").unwrap().workspaces
    }
}

#[gpui::test]
fn new_workspace_creates_one_through_the_shared_service(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-new", "alpha");
    write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    s.click("workspaces-new");
    assert!(s.drawn("workspace-dialog") && s.drawn("workspace-dialog-scrim"));
    assert_eq!(s.field(Ctl::Name), "bravo", "the first unused name");
    assert_eq!(s.field(Ctl::Location), wt("bravo"));
    assert_eq!(s.field(Ctl::Slot), "", "Automatic");
    assert!(!s.drawn("workspace-dialog-remove"), "no Remove in New");
    // The Settings form dialog: its fields stacked, Name over Machine; the
    // actions at the bottom right.
    let name = s.bounds("workspace-dialog-name").unwrap();
    let machine = s.bounds("workspace-dialog-machine").unwrap();
    assert!(name.bottom() < machine.top() && (name.left() - machine.left()).abs() < px(1.0));
    let panel = s.bounds("workspace-dialog").unwrap();
    assert!((panel.size.width - px(crate::views::settings_ui::FORM_W)).abs() < px(1.0));
    let submit = s.bounds("workspace-dialog-confirm").unwrap();
    assert!((panel.right() - submit.right() - px(32.0)).abs() < px(1.5), "bottom right");

    s.type_in(Ctl::Name, "echo");
    assert_eq!(s.field(Ctl::Location), wt("echo"), "follows the name");
    // A remote destination: the picker lists the configured machines.
    s.click("workspace-dialog-machine-button");
    assert!(s.drawn("workspace-dialog-machines"));
    s.click("workspace-dialog-machine-Build server");
    assert!(!s.drawn("workspace-dialog-machines"));
    assert_eq!(s.field(Ctl::Location), "/home/me/my-project/.shelbi/wt/echo");
    assert!(s.drawn("workspace-dialog-tags"), "the machine's linux is explained");
    assert!(s.with_dialog(|d, _| d.form().unwrap().inherited_note().unwrap().contains("linux")));
    s.type_in(Ctl::Slot, "0");
    s.click("workspace-dialog-confirm");
    s.saved();

    assert!(s.dialog().is_none(), "closes on success");
    assert_eq!(ops.calls(), ["materialize Build server Ssh echo"]);
    let echo = s.declared().into_iter().find(|w| w.name == "echo").expect("declared");
    assert_eq!((echo.machine.as_str(), echo.slot, echo.tags.len()), ("Build server", Some(0), 0));
    assert!(s.drawn("workspace-row-echo"), "the page reread the pool");
    assert_eq!(s.read(|w, _| w.pool_refreshes), 1, "and the sidebar follows");
    assert_eq!(s.page_focus().as_deref(), Some("new"), "focus back on New workspace");
}

#[gpui::test]
fn edit_starts_from_the_row_and_saves_only_its_own_tags(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-edit", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    s.click("workspace-edit-charlie");
    assert_eq!(s.field(Ctl::Name), "charlie", "the row's own workspace, not a fixture");
    assert_eq!(s.field(Ctl::Tags), "", "linux is the machine's");
    assert_eq!(s.field(Ctl::Location), "/home/me/my-project/.shelbi/wt/charlie");
    assert!(s.drawn("workspace-dialog-remove"));
    assert!(s.with_dialog(|d, _| !d.form().unwrap().can_submit()), "nothing to save yet");
    s.type_in(Ctl::Tags, "gpu");
    s.key("enter");
    s.saved();
    assert!(s.dialog().is_none());
    let charlie = s.declared().into_iter().find(|w| w.name == "charlie").unwrap();
    assert_eq!(charlie.tags, ["gpu"], "the machine's linux wasn't copied in");
    assert!(std::fs::read_to_string(&file).unwrap().contains("tags: [linux]"), "nor dropped from the machine");
    assert!(ops.calls().is_empty(), "tags alone are a config edit");
    assert_eq!(s.page_focus().as_deref(), Some("row charlie"));
}

#[gpui::test]
fn a_rename_moves_the_worktree_and_focus_follows_the_new_name(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-rename", "alpha");
    write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    s.click("workspace-edit-alpha");
    s.type_in(Ctl::Name, "alpha-web");
    assert_eq!(s.field(Ctl::Location), wt("alpha-web"));
    assert!(s.with_dialog(|d, _| d.form().unwrap().location_help().starts_with("Saving moves")));
    s.click("workspace-dialog-confirm");
    s.saved();
    assert!(s.dialog().is_none());
    assert_eq!(ops.calls(), ["move This Mac alpha alpha-web"]);
    assert!(s.declared().iter().any(|w| w.name == "alpha-web"));
    assert_eq!(s.page_focus().as_deref(), Some("row alpha-web"));
}

#[gpui::test]
fn a_refused_save_keeps_the_dialog_and_every_value(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-refused", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    ops.active.lock().unwrap().insert("charlie".into(), "fix-login".into());
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    let before = std::fs::read_to_string(&file).unwrap();
    s.click("workspace-edit-charlie");
    s.type_in(Ctl::Name, "charlie-2");
    s.type_in(Ctl::Slot, "4");
    s.click("workspace-dialog-confirm");
    s.saved();
    assert!(s.dialog().is_some(), "an error doesn't close it");
    assert!(s.drawn("workspace-dialog-error"));
    assert!(s.with_dialog(|d, _| d.form().unwrap().errors().general.clone().unwrap().contains("fix-login")));
    assert_eq!((s.field(Ctl::Name), s.field(Ctl::Slot)), ("charlie-2".into(), "4".into()));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "nothing written");

    // A check the form makes itself shows beside its field.
    s.type_in(Ctl::Name, "alpha");
    s.click("workspace-dialog-confirm");
    assert!(s.drawn("workspace-dialog-name-error"));
    assert_eq!(s.dialog_focus(), Ctl::Name);

    // Esc discards the draft and returns focus to the row.
    s.key("escape");
    assert!(s.dialog().is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    assert_eq!(s.page_focus().as_deref(), Some("row charlie"));
}

#[gpui::test]
fn a_second_submit_while_one_is_out_sends_nothing(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-once", "alpha");
    write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    s.click("workspaces-new");
    let dialog = s.dialog().unwrap();
    // Two Returns and an Esc before the job has run, then a frame.
    let window = s.h.window.clone();
    s.h.cx.update(|window_cx, cx| window.update(cx, |_, cx| {
        let window = window_cx;
        dialog.update(cx, |d, cx| {
            let enter = shelbi_state::keymap::KeyChord::parse("enter").unwrap();
            d.key(enter, window, cx);
            assert!(d.running());
            assert!(d.form().unwrap().busy());
            d.key(enter, window, cx);
            let esc = shelbi_state::keymap::KeyChord::parse("esc").unwrap();
            d.key(esc, window, cx);
        })
    }));
    s.h.cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(s.drawn("workspace-dialog-spinner"), "in-progress feedback");
    s.saved();
    assert_eq!(ops.calls(), ["materialize This Mac Local bravo"], "one request");
    assert!(s.dialog().is_none());
}

#[gpui::test]
fn the_dialog_holds_the_keyboard_until_it_closes(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-modal", "alpha");
    write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    s.click("workspace-edit-alpha");
    assert_eq!(s.dialog_focus(), Ctl::Name);
    let mut order = Vec::new();
    for _ in 0..8 {
        s.key("tab");
        order.push(s.dialog_focus());
    }
    assert_eq!(
        order,
        [
            Ctl::Machine,
            Ctl::Tags,
            Ctl::Location,
            Ctl::Slot,
            Ctl::Remove,
            Ctl::Cancel,
            Ctl::Submit,
            Ctl::Name,
        ],
        "Tab never leaves the dialog"
    );
    s.key("shift-tab");
    assert_eq!(s.dialog_focus(), Ctl::Submit);
    // The settings sidebar's chords wait.
    s.key(&crate::keys::test_keys::row_spec("ctrl-9"));
    assert_eq!(s.page(), Some(SettingsPage::Workspaces));
    assert!(s.dialog().is_some());
    // The machine picker from the keyboard.
    s.key("tab");
    s.key("tab");
    assert_eq!(s.dialog_focus(), Ctl::Machine);
    s.key("down");
    assert!(s.drawn("workspace-dialog-machines"));
    s.key("down");
    s.key("enter");
    assert!(!s.drawn("workspace-dialog-machines"));
    assert!(s.dialog().is_some(), "Return picked; it didn't save");
    assert_eq!(s.with_dialog(|d, _| d.form().unwrap().machine().to_string()), "Build server");
    s.key("escape");
    assert!(s.dialog().is_none());
    assert_eq!(s.page_focus().as_deref(), Some("row alpha"));
    // Esc on the page's button hands the keys back to the settings sidebar.
    s.key("escape");
    assert_eq!(s.page_focus(), None);
    assert_eq!(s.page(), Some(SettingsPage::Workspaces));
}

#[gpui::test]
fn removal_confirms_refuses_work_at_risk_then_removes(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-remove", "alpha");
    write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    ops.at_risk.lock().unwrap().insert("alpha".into(), "2 unpushed commits on jlong/x".into());
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    s.click("workspace-more-alpha");
    s.click("workspace-menu-remove-alpha");
    assert!(s.drawn("workspace-remove-prompt"));
    let body = s.with_dialog(|d, _| d.confirm().unwrap().body());
    assert!(body.contains(&format!("{} on This Mac", wt("alpha"))), "{body}");
    // Return on the default (Cancel) does nothing destructive.
    s.key("enter");
    assert!(s.dialog().is_none());
    assert_eq!(s.page_focus().as_deref(), Some("row alpha"));

    s.click("workspace-more-alpha");
    s.click("workspace-menu-remove-alpha");
    s.click("workspace-remove-confirm");
    s.saved();
    assert!(s.drawn("workspace-remove-error"), "the refusal shows in the confirmation");
    assert!(s.with_dialog(|d, _| d.confirm().unwrap().error().unwrap().contains("unpushed")));
    assert!(s.declared().iter().any(|w| w.name == "alpha"), "nothing forced");
    assert!(!ops.calls().iter().any(|c| c.starts_with("remove")));

    ops.at_risk.lock().unwrap().clear();
    s.click("workspace-remove-confirm");
    s.saved();
    assert!(s.dialog().is_none());
    assert_eq!(ops.calls(), ["kill alpha", "remove This Mac alpha"]);
    assert!(!s.declared().iter().any(|w| w.name == "alpha"));
    assert!(!s.drawn("workspace-row-alpha") && s.drawn("workspace-row-charlie"));
    assert_eq!(s.page_focus().as_deref(), Some("row charlie"), "the next row");
    assert_eq!(s.read(|w, _| w.pool_refreshes), 1);
}

#[gpui::test]
fn edits_remove_workspace_confirms_over_the_form(cx: &mut TestAppContext) {
    let _home = Home::with_project("wsd-edit-remove", "alpha");
    write_pool("alpha", SMALL_POOL);
    let ops = FakeOps::small_pool();
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    s.click("workspace-edit-charlie");
    s.click("workspace-dialog-remove");
    assert!(s.drawn("workspace-remove-prompt") && s.drawn("workspace-dialog"));
    s.click("workspace-remove-cancel");
    assert!(!s.drawn("workspace-remove-prompt") && s.drawn("workspace-dialog"), "back to the form");
    s.click("workspace-dialog-remove");
    s.click("workspace-remove-confirm");
    s.saved();
    assert!(s.dialog().is_none());
    assert!(ops.calls().contains(&"remove Build server charlie".to_string()), "the remote's worktree");
    assert_eq!(s.page_focus().as_deref(), Some("row alpha"), "the row before it, the last one gone");
}

#[gpui::test]
fn a_project_switch_drops_the_draft_unsaved(cx: &mut TestAppContext) {
    let home = Home::with_project("wsd-switch", "alpha");
    let file = write_pool("alpha", SMALL_POOL);
    crate::views::workflows_state::tests::write_project(&home.root, "beta");
    let (hub, _feeds) = crate::feeds::tests::canned_hub();
    cx.update(|cx| cx.set_global(hub));
    let ops = FakeOps::small_pool();
    let mut s = Settings::open_pool_dialogs(cx, &ops);
    let before = std::fs::read_to_string(&file).unwrap();
    s.click("workspaces-new");
    s.type_in(Ctl::Name, "golf");
    s.update(|w, window, cx| w.switch_to("beta", window, cx));
    s.saved();
    assert!(s.dialog().is_none(), "the draft went with alpha's settings");
    assert_eq!(s.page(), Some(SettingsPage::Workspaces));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    assert!(ops.calls().is_empty());
}

/// An editor's titlebar row moves the window from its empty space (the
/// traffic lights' room and past each side's buttons), never from Back.
fn assert_titlebar_drags(s: &mut Settings, prefix: &str) {
    use crate::elements::window_drag::test_log::{self, Call};
    let at = |s: &mut Settings, part: &str| {
        let selector: &'static str = Box::leak(format!("{prefix}-{part}").into_boxed_str());
        s.bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"))
    };
    let lead = at(s, "drag-lead");
    assert_eq!((lead.left(), lead.right()), (px(0.0), px(sidebar::BESIDE_TRAFFIC_LIGHTS)));
    let back = at(s, "back");
    assert_eq!(back.left(), px(sidebar::BESIDE_TRAFFIC_LIGHTS), "Back stays put");
    let beside = gpui::point(px(sidebar::TRAFFIC_LIGHTS_RIGHT + 4.0), lead.center().y);
    for (part, point) in [
        ("lead", beside),
        ("left", at(s, "drag-left").center()),
        ("right", at(s, "drag-right").center()),
    ] {
        assert_eq!(test_log::drag_from(&mut s.h.cx, point), [Call::Move], "{prefix} {part}");
    }
    assert!(at(s, "drag-left").size.width > px(0.0) && at(s, "drag-right").size.width > px(0.0));
    let button = |part: &str| -> &'static str { Box::leak(format!("{prefix}-{part}").into_boxed_str()) };
    crate::elements::window_controls::test_log::assert_clear(
        &mut s.h.cx,
        &[button("back"), button("save"), button("more")],
    );
    // Last: the press leaves the editor.
    assert_eq!(test_log::drag_from(&mut s.h.cx, back.center()), [], "{prefix}: Back is a button");
}

/// In macOS full screen an editor's titlebar row keeps no room for the traffic
/// lights, only the gap Back has where there are none at all.
fn assert_full_screen_drops_the_lights_room(s: &mut Settings, prefix: &str) {
    use crate::platform::full_screen::toggle;
    let at = |s: &mut Settings, part: &str| {
        let selector: &'static str = Box::leak(format!("{prefix}-{part}").into_boxed_str());
        s.bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"))
    };
    let windowed = s.h.cx.update(|window, _| window.viewport_size());
    let before = (at(s, "back"), at(s, "drag-lead"));
    toggle(&mut s.h.cx, windowed);
    let (back, lead) = (at(s, "back"), at(s, "drag-lead"));
    assert_eq!((back.left(), lead.right()), (px(12.0), px(12.0)), "{prefix}");
    toggle(&mut s.h.cx, windowed);
    assert_eq!((at(s, "back"), at(s, "drag-lead")), before, "{prefix}: the room is back");
}

#[gpui::test]
fn the_workflow_editors_titlebar_drops_the_lights_room_in_full_screen(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-full", "alpha");
    let mut s = Settings::open_editor(cx, "task");
    assert_full_screen_drops_the_lights_room(&mut s, "workflow-editor");
}

#[gpui::test]
fn the_agent_editors_titlebar_drops_the_lights_room_in_full_screen(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-full", "alpha");
    let mut s = Settings::open_agent(cx, "developer");
    assert_full_screen_drops_the_lights_room(&mut s, "agent-editor");
}

#[gpui::test]
fn the_workflow_editors_titlebar_moves_the_window_from_its_empty_space(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-drag", "alpha");
    let mut s = Settings::open_editor(cx, "task");
    assert_titlebar_drags(&mut s, "workflow-editor");
}

#[gpui::test]
fn the_agent_editors_titlebar_moves_the_window_from_its_empty_space(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("ad-drag", "alpha");
    let mut s = Settings::open_agent(cx, "developer");
    assert_titlebar_drags(&mut s, "agent-editor");
}

// ---- A narrow window (`desktop-views-break-in-a-narrow-window`) -------------

/// A window tiled at half a 1920pt screen, as Hyprland tiles a second one.
const HALF_SCREEN: f32 = 940.0;

impl Settings {
    fn narrow(&mut self) {
        self.h.cx.simulate_resize(gpui::size(px(HALF_SCREEN), px(1000.0)));
        self.settle();
    }

    /// `inner` lies inside `outer` across.
    fn assert_across(&mut self, inner: &'static str, outer: &'static str) {
        let (i, o) = (self.bounds(inner).expect(inner), self.bounds(outer).expect(outer));
        assert!(i.left() >= o.left() && i.right() <= o.right(), "{inner} {i:?} inside {outer} {o:?}");
    }
}

#[gpui::test]
fn the_agents_table_wraps_its_columns_under_the_name_in_a_narrow_window(cx: &mut TestAppContext) {
    let _home = crate::views::agents_state::tests::home_for("narrow-agents", "alpha");
    let mut s = Settings::open_agents(cx);
    s.narrow();
    let row = s.bounds("agent-row-developer").unwrap();
    // One letter a line ran the row 880pt tall: the name, its description,
    // then the columns under them.
    assert!(row.size.height < px(160.0), "the row reads across: {row:?}");
    s.assert_across("agent-row-developer", "agent-table");
    s.assert_across("agent-edit-developer", "agent-table");
    s.assert_across("agent-cell-developer-agent-name", "agent-table");
    // Under 640 the table keeps the name and the actions; Runner, Statuses
    // and Skills wrap under the name as lines, so the row grows past one
    // two-line row and no column draws on its own.
    assert!(row.size.height > px(56.0), "the columns wrap under the name: {row:?}");
    assert!(!s.drawn("agent-cell-developer-runner") && !s.drawn("agent-status-developer-in-progress"));
}

#[gpui::test]
fn the_workspaces_table_wraps_its_columns_under_the_name_in_a_narrow_window(cx: &mut TestAppContext) {
    let _home = Home::with_project("narrow-ws", "alpha");
    write_pool("alpha", SMALL_POOL);
    let mut s = Settings::open_workspaces(cx);
    s.narrow();
    let row = s.bounds("workspace-row-alpha").unwrap();
    assert!(row.size.height < px(160.0), "the row reads across: {row:?}");
    let name = s.bounds("workspace-cell-alpha-workspace-name").unwrap();
    assert!(name.size.width > px(0.0), "the name draws: {name:?}");
    s.assert_across("workspace-row-alpha", "workspace-table");
    s.assert_across("workspace-cell-alpha-workspace-name", "workspace-table");
    s.assert_across("machine-row-Build server", "machine-table");
}

#[gpui::test]
fn the_statuses_table_fits_a_narrow_window(cx: &mut TestAppContext) {
    let _home = Home::with_project("narrow-statuses", "alpha");
    let mut s = Settings::open_workflows(cx);
    s.narrow();
    for selector in ["status-row-todo", "status-category-todo", "status-delete-todo", "status-name-todo"] {
        s.assert_across(selector, "statuses-table");
    }
    let category = s.bounds("status-category-todo").unwrap();
    assert!(category.size.width >= px(120.0), "the picker keeps its label: {category:?}");
    let name = s.bounds("status-name-todo").unwrap();
    assert!(name.size.width >= px(100.0), "the name field keeps its room: {name:?}");
    // Under 640 the Category column wraps under the name as the Select
    // itself (a control column), not as a line of text.
    assert!(category.top() >= name.bottom(), "wrapped under the name: {category:?} {name:?}");
    assert!(s.drawn("status-category-todo-button"));
    s.click("status-category-todo");
    assert!(s.drawn("status-category-todo-menu"), "still a working Select");
    s.click("status-category-todo-option-2");
    s.saved();
    assert_eq!(config().status("todo").unwrap().category, shelbi_core::StatusCategory::Active);
}

#[gpui::test]
fn the_keybindings_fit_a_narrow_window(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    s.narrow();
    s.assert_across("keybindings-group-global", "settings-keybindings-column");
    s.assert_across("keybinding-sidebar-row-nav_up", "keybinding-sidebar-table");
    // Under 640 the table wraps its Shortcuts column under the action, as
    // the keycaps themselves: each still records its own chord.
    s.assert_across("keybinding-sidebar-nav_up-key-0", "keybinding-sidebar-row-nav_up");
    s.assert_across("keybinding-sidebar-nav_up-key-1", "keybinding-sidebar-row-nav_up");
    let name = s.bounds("keybinding-sidebar-cell-nav_up-action-name").unwrap();
    let second = s.bounds("keybinding-sidebar-nav_up-key-1").unwrap();
    assert!(second.top() >= name.bottom(), "under the action: {second:?} {name:?}");
    // The Keybindings page scrolls on its own: wheel the row above the fold,
    // as a user would.
    let page = s.bounds("keybindings").unwrap();
    if second.bottom() > page.bottom() {
        let dy = f32::from(second.bottom() - page.bottom()) + 40.0;
        s.h.cx.simulate_event(gpui::ScrollWheelEvent {
            position: page.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-dy))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        s.settle();
    }
    s.click("keybinding-sidebar-nav_up-key-1");
    let capture = s.page_read(|p| p.state().capture().map(|c| c.slot));
    assert_eq!(capture, Some(shelbi_app::settings::keybindings::Slot::Chord(1)), "the second chord records");
    let window = s.bounds("keybindings").unwrap();
    assert!(window.right() <= px(HALF_SCREEN), "the page is inside the window: {window:?}");
}

// ---- Track in the tracker (`tpw-ui`, `Plans/tracker-per-workflow.md` D3) ----

// ---- Produces (`result-workflow-field`) --------------------------------------

#[gpui::test]
fn the_produces_options_save_the_key_and_show_a_refusal(cx: &mut TestAppContext) {
    use shelbi_core::Produces;
    let home = Home::with_project("ed-produces", "alpha");
    let before = home.read("subtask.yaml");
    let mut s = Settings::open_editor(cx, "subtask");
    assert!(s.drawn("workflow-produces-options-0-dot") && !s.drawn("workflow-produces-options-1-dot"));

    // Its edges push and merge: Result is refused, and nothing changes.
    s.click("workflow-produces-options-1");
    let error = s.error_at(Field::Produces).expect("refused at the field");
    assert!(error.contains("`produces: result`"), "{error}");
    assert!(s.drawn("workflow-produces-options-0-dot") && !s.dirty());

    // Without those edges it reads as a result, and picking the picked option
    // writes that down.
    while !s.draft().transitions.unwrap_or_default().is_empty() && s.draft().inferred_produces() == Produces::Changes {
        let at = s.draft().transitions.unwrap().iter().position(|t| t.actions.iter().any(|a| a.needs_branch())).unwrap();
        s.edit(move |e, window, cx| e.make(Change::RemoveTransition(at), window, cx));
    }
    assert!(s.drawn("workflow-produces-options-1-dot"));
    s.click("workflow-produces-options-1");
    assert_eq!(s.draft().produces, Some(Produces::Result));
    s.click("workflow-editor-save");
    s.saved();
    assert_eq!(on_disk("subtask").produces, Some(Produces::Result));
    assert_ne!(home.read("subtask.yaml"), before);
}

#[gpui::test]
fn the_track_switch_hides_without_a_tracker(cx: &mut TestAppContext) {
    let _home = Home::with_project("ed-track-none", "alpha");
    let mut s = Settings::open_editor(cx, "subtask");
    assert!(!s.drawn("workflow-tracked"), "no tracker: no switch");
}

#[gpui::test]
fn the_track_switch_saves_the_setting_and_the_note_offers_the_move(cx: &mut TestAppContext) {
    use crate::views::workflow_editor_state::OpenIssue;
    let home = Home::with_project("ed-track", "alpha");
    crate::views::workflows_state::fixture::write_linear_project(&home.root.join("projects"), "alpha");
    let mut s = Settings::open_editor(cx, "subtask");
    assert!(s.drawn("workflow-tracked") && s.drawn("workflow-tracked-row-label"));
    let tracked = |s: &Settings| {
        let editor = s.editor().expect("the editor is open");
        s.read(|_, cx| editor.read(cx).state().is_some_and(|st| st.tracked()))
    };
    assert!(tracked(&s));
    assert!(!s.drawn("workflow-tracked-note"), "nothing out of place");

    s.click("workflow-tracked");
    assert!(!tracked(&s) && s.dirty());
    s.click("workflow-editor-save");
    s.saved();
    assert!(!on_disk("subtask").tracked);
    assert!(home.read("subtask.yaml").contains("\ntracked: false\n"));

    let issue = |id: &str| OpenIssue {
        id: id.into(),
        workflow: "subtask".into(),
        status: "todo".into(),
        home: shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Linear,
            identifier: Some(id.to_uppercase()),
            url: None,
            rank: None,
        },
    };
    let issues = vec![issue("eng-1"), issue("eng-2")];
    s.edit(move |e, _, cx| e.set_open_issues(issues, cx));
    assert!(s.drawn("workflow-tracked-note") && s.drawn("workflow-move-issues"));
    // The move goes issue by issue through the project's daemon: one a
    // workspace is working on is refused there, and the rest move.
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mover: crate::views::workflow_editor::Mover = std::sync::Arc::new({
        let sent = sent.clone();
        move |m: &shelbi_app::Mutation| {
            sent.lock().unwrap().push(m.clone());
            match m {
                shelbi_app::Mutation::MoveIssueHome { id, .. } if id == "eng-2" => {
                    Err("`eng-2` can't move while a workspace is working on it. Stop alpha first.".into())
                }
                _ => Ok(()),
            }
        }
    });
    s.edit(move |e, _, _| e.set_mover(mover));
    s.click("workflow-move-issues");
    s.saved();
    let to = shelbi_app::issue_home::IssueHomeTarget::Local;
    assert_eq!(
        *sent.lock().unwrap(),
        ["eng-1", "eng-2"].map(|id| shelbi_app::Mutation::MoveIssueHome { project: "alpha".into(), id: id.into(), to }).to_vec(),
        "each issue made local"
    );
    assert_eq!(s.error_at(Field::Tracked), None);
    let editor = s.editor().expect("the editor is open");
    let note = s.read(|_, cx| editor.read(cx).state().and_then(|st| st.move_note().map(str::to_string)));
    assert_eq!(note.as_deref(), Some("Moved 1 issue to Shelbi’s board. Skipped eng-2: Stop alpha first."));

    s.click("workflow-tracked");
    s.click("workflow-editor-save");
    s.saved();
    assert!(on_disk("subtask").tracked);
    assert!(!home.read("subtask.yaml").contains("tracked"));
}

// ---- The theme galleries (`themes-desktop`, `themes-per-mode`) ----------------

fn painted(s: &mut Settings) -> shelbi_app::theme::ThemeChoice {
    s.h.cx.update(|_, cx| cx.global::<Theme>().choice)
}

/// The desktop's saved theme keys.
fn saved_keys(view: &Entity<SettingsView>, s: &mut Settings) -> shelbi_state::ThemeSetting {
    s.read(|_, cx| view.read(cx).saved().theme_keys(shelbi_state::ThemeClient::Desktop))
}

fn palette(id: &str) -> shelbi_app::theme::ThemeChoice {
    shelbi_app::theme::ThemeChoice::parse(id).expect("a shipped palette")
}

/// Settings ▸ Appearance (⌃2) over `cfg`.
fn appearance_page(s: &mut Settings, cfg: shelbi_state::UserConfig) -> Entity<SettingsView> {
    s.key(&crate::keys::test_keys::row_spec("ctrl-2"));
    let view = s.read(|w, _| match &w.route {
        Route::Settings(view) => view.clone(),
        _ => panic!("settings is open"),
    });
    s.update(|_, window, cx| view.update(cx, |v, cx| v.load_config(cfg, window, cx)));
    s.settle();
    view
}

/// A config in `mode`, its dark mode theme `dark` (if any).
fn in_mode(mode: shelbi_state::ThemePreference, dark: Option<&str>) -> shelbi_state::UserConfig {
    let mut cfg = shelbi_state::UserConfig::default();
    cfg.desktop.appearance = Some(mode);
    cfg.desktop.dark_theme = dark.map(Into::into);
    cfg
}

#[gpui::test]
fn the_theme_galleries_list_each_modes_themes_with_roadster_kept(cx: &mut TestAppContext) {
    use shelbi_app::settings::theme_gallery::CardId;
    use shelbi_app::theme::{Appearance, ThemeChoice};
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = appearance_page(&mut s, shelbi_state::UserConfig::default());
    assert_eq!(s.page(), Some(SettingsPage::Appearance));
    let cards = s.read(|_, cx| view.read(cx).gallery().cards());
    assert_eq!(cards.len(), 24, "Roadster Light and the 5 light palettes, Roadster Dark and the 17 dark");
    assert_eq!(cards[0], CardId::new(Appearance::Light, ThemeChoice::Roadster));
    assert_eq!(cards[6], CardId::new(Appearance::Dark, ThemeChoice::Roadster));
    assert!(cards.iter().all(|c| c.choice.fits(c.mode)), "each section only its mode's themes");
    for selector in [
        "settings-theme-gallery",
        "settings-theme-section-light",
        "settings-theme-section-dark",
        "settings-theme-card-light-roadster",
        "settings-theme-card-dark-roadster",
        "settings-theme-card-dark-catppuccin",
        "settings-theme-card-light-catppuccin-latte",
        "settings-theme-Auto",
        "settings-theme-Light",
        "settings-theme-Dark",
        "settings-app-icon-retro",
    ] {
        assert!(s.drawn(selector), "{selector}");
    }
    assert!(!s.drawn("settings-theme-Omarchy"), "the Omarchy mode only where it runs");
    assert!(!s.drawn("settings-theme-card-dark-catppuccin-latte"), "a light palette isn't a dark mode theme");
    assert!(!s.drawn("settings-theme-notice"), "nothing to say");
    // The section Auto paints is the one tagged Active, and only it.
    let active = s.read(|_, cx| view.read(cx).active_section(cx)).expect("Auto paints a section");
    let other = match active {
        Appearance::Light => Appearance::Dark,
        Appearance::Dark => Appearance::Light,
    };
    let tag = |mode| -> &'static str {
        Box::leak(format!("{}-active", crate::views::settings::theme_section_selector(mode)).into_boxed_str())
    };
    assert!(s.drawn(tag(active)) && !s.drawn(tag(other)));
    // The light section sits above the dark one.
    let (light, dark) = (s.bounds("settings-theme-section-light").unwrap(), s.bounds("settings-theme-section-dark").unwrap());
    assert!(light.bottom() <= dark.top());
    // A thumbnail's sidebar runs down its left edge.
    let sidebar = s.bounds("theme-preview-sidebar").unwrap();
    let card = cards
        .iter()
        .map(|c| Box::leak(crate::views::settings::theme_card_selector(*c).into_boxed_str()) as &'static str)
        .filter_map(|selector| s.bounds(selector))
        .find(|card| card.contains(&sidebar.center()))
        .expect("the sidebar is in a card");
    assert!(sidebar.size.height > sidebar.size.width, "a narrow column");
    assert!(sidebar.left() - card.left() < px(12.0), "at the card's left edge");
    // The sidebar runs the preview's full height. The well (the preview plus
    // its gap above and below) is a fifth taller again than the 101 it was
    // after the thumbnails' first fifth, the card as wide as ever.
    use crate::views::settings::{THEME_CARD_PAD, THEME_CARD_W, THEME_PREVIEW_H, THEME_WELL_H};
    assert!((THEME_WELL_H - 101.0 * 1.2).abs() < 0.5, "{THEME_WELL_H}");
    assert!((THEME_PREVIEW_H - (THEME_WELL_H - 2.0 * THEME_CARD_PAD)).abs() < 0.5, "{THEME_PREVIEW_H}");
    assert!((sidebar.size.height - px(THEME_PREVIEW_H)).abs() < px(0.5), "{:?}", sidebar.size.height);
    assert!((card.size.width - px(THEME_CARD_W)).abs() < px(0.5), "{:?}", card.size.width);
}

#[gpui::test]
fn the_mode_switcher_and_the_app_icon_tiles_sit_on_the_page_unboxed(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    appearance_page(&mut s, shelbi_state::UserConfig::default());
    // No card, no Mode label, no per-mode description, no App icon row.
    for gone in [
        "settings-theme-mode-card",
        "settings-theme-mode-row",
        "settings-theme-mode-row-label",
        "settings-theme-mode-row-description",
        "settings-appearance-app-icon-card",
        "settings-general-app-icon",
    ] {
        assert!(!s.drawn(gone), "{gone}");
    }
    // App icon is a section heading and description, as Theme is.
    for part in [
        "settings-appearance-theme-title",
        "settings-appearance-theme-description",
        "settings-appearance-app-icon-title",
        "settings-appearance-app-icon-description",
        "settings-appearance-app-icon-tiles",
    ] {
        assert!(s.drawn(part), "{part}");
    }
    // The switcher sits under Theme's description, at its left edge and at
    // its own width, above the galleries.
    let theme_title = s.bounds("settings-appearance-theme-title").unwrap();
    let description = s.bounds("settings-appearance-theme-description").unwrap();
    let switcher = s.bounds("settings-theme-mode").unwrap();
    let light = s.bounds("settings-theme-section-light").unwrap();
    assert_eq!(switcher.left(), theme_title.left(), "the switcher isn't inset in a card");
    assert!(description.bottom() <= switcher.top() && switcher.bottom() <= light.top());
    assert!(switcher.size.width < description.size.width, "not stretched across the page");
    // App icon's heading lines up with Theme's; its tiles with the cards'.
    s.reveal("settings-appearance-app-icon-tiles");
    let theme_title = s.bounds("settings-appearance-theme-title").unwrap();
    let icon_title = s.bounds("settings-appearance-app-icon-title").unwrap();
    assert_eq!(icon_title.left(), theme_title.left());
    assert_eq!(icon_title.size.height, theme_title.size.height, "the same type");
    let tiles = s.bounds("settings-appearance-app-icon-tiles").unwrap();
    assert_eq!(tiles.left(), icon_title.left(), "the tiles aren't inset in a card");
    assert!(icon_title.bottom() <= tiles.top());
}

#[gpui::test]
fn hovering_a_card_previews_it_in_its_mode_and_leaving_the_gallery_restores(cx: &mut TestAppContext) {
    use shelbi_app::theme::ThemeChoice;
    use shelbi_state::ThemePreference;
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = appearance_page(&mut s, in_mode(ThemePreference::Dark, Some("roadster")));
    assert_eq!(painted(&mut s), ThemeChoice::Roadster);
    let dark_canvas = s.read(|_, cx| cx.global::<Theme>().canvas);

    let mocha = s.center("settings-theme-card-dark-catppuccin");
    s.mouse_move(mocha, false);
    assert_eq!(painted(&mut s), palette("catppuccin"), "the whole app shows it");
    assert_ne!(s.read(|_, cx| cx.global::<Theme>().canvas), dark_canvas);
    // Across the gap to the next card: no flash of the kept theme between.
    let ethereal = s.center("settings-theme-card-dark-ethereal");
    let mocha_card = s.bounds("settings-theme-card-dark-catppuccin").unwrap();
    let gap = gpui::point(mocha_card.right() + px(crate::views::settings::THEME_CARD_GAP / 2.0), mocha.y);
    assert!(!s.bounds("settings-theme-card-dark-ethereal").unwrap().contains(&gap), "between the cards");
    s.mouse_move(gap, false);
    assert_eq!(painted(&mut s), palette("catppuccin"), "still inside the gallery");
    s.mouse_move(ethereal, false);
    assert_eq!(painted(&mut s), palette("ethereal"));
    assert_eq!(saved_keys(&view, &mut s).dark_theme.as_deref(), Some("roadster"), "a preview isn't saved");
    // A light theme previews in the light slot: Dark mode shows no change.
    let latte = s.center("settings-theme-card-light-catppuccin-latte");
    s.mouse_move(latte, false);
    assert_eq!(painted(&mut s), ThemeChoice::Roadster, "the dark mode theme kept");
    assert_eq!(s.read(|_, cx| cx.global::<Theme>().canvas), dark_canvas);

    // Out of the galleries (the page's title): the kept theme again.
    s.mouse_move(ethereal, false);
    let title = s.center("settings-appearance-title");
    s.mouse_move(title, false);
    assert_eq!(painted(&mut s), ThemeChoice::Roadster);
    assert_eq!(s.read(|_, cx| cx.global::<Theme>().canvas), dark_canvas);
}

#[gpui::test]
fn each_mode_keeps_its_own_theme_and_the_mode_switches_between_them(cx: &mut TestAppContext) {
    use shelbi_app::theme::ThemeChoice;
    use shelbi_state::ThemePreference;
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = appearance_page(&mut s, in_mode(ThemePreference::Dark, None));
    s.click("settings-theme-card-dark-everforest");
    assert_eq!(painted(&mut s), palette("everforest"));
    assert_eq!(saved_keys(&view, &mut s).dark_theme.as_deref(), Some("everforest"));
    let everforest_terminal = crate::theme::omarchy::catalog_theme(shelbi_app::theme::catalog::palette("everforest").unwrap()).terminal;
    assert_eq!(s.read(|_, cx| cx.global::<Theme>().terminal), everforest_terminal, "the terminals take its colors");
    // Moving off it now keeps it.
    let title = s.center("settings-appearance-title");
    s.mouse_move(title, false);
    assert_eq!(painted(&mut s), palette("everforest"));

    // A pick in the section not painted moves only its check.
    s.click("settings-theme-card-light-white");
    assert_eq!(painted(&mut s), palette("everforest"), "Dark mode still paints the dark theme");
    let keys = saved_keys(&view, &mut s);
    assert_eq!((keys.light_theme.as_deref(), keys.dark_theme.as_deref()), (Some("white"), Some("everforest")));

    // Light mode paints the light mode theme; Dark brings the dark one back.
    s.click("settings-theme-Light");
    assert_eq!(painted(&mut s), palette("white"));
    assert!(!s.read(|_, cx| cx.global::<Theme>().is_dark()));
    s.click("settings-theme-Dark");
    assert_eq!(painted(&mut s), palette("everforest"));
    s.click("settings-theme-card-dark-roadster");
    assert_eq!(painted(&mut s), ThemeChoice::Roadster);
    let keys = saved_keys(&view, &mut s);
    assert_eq!(keys.theme, None, "the legacy key isn't written");
    assert_eq!(
        (keys.appearance, keys.light_theme.as_deref(), keys.dark_theme.as_deref()),
        (Some(ThemePreference::Dark), Some("white"), Some("roadster"))
    );
}

#[gpui::test]
fn change_theme_gives_the_gallery_the_keys_to_preview_keep_and_cancel(cx: &mut TestAppContext) {
    use shelbi_app::theme::ThemeChoice;
    use shelbi_state::ThemePreference;
    let mut s = Settings::open(cx);
    s.update(|w, window, cx| w.perform(HostCall::ChangeTheme, window, cx));
    s.settle();
    assert_eq!(s.page(), Some(SettingsPage::Appearance));
    let view = s.read(|w, _| match &w.route {
        Route::Settings(view) => view.clone(),
        _ => panic!("settings is open"),
    });
    s.update(|_, window, cx| view.update(cx, |v, cx| v.load_config(in_mode(ThemePreference::Dark, None), window, cx)));
    s.update(|_, window, cx| view.update(cx, |v, cx| v.focus_theme_gallery(window, cx)));
    s.settle();
    let cards = s.read(|_, cx| view.read(cx).gallery().cards());
    // The cursor starts on the painted section's theme: Roadster Dark.
    let at = cards.iter().position(|c| c.mode == shelbi_app::theme::Appearance::Dark).unwrap();
    assert_eq!(s.read(|_, cx| view.read(cx).gallery().cursor()), Some(cards[at]));

    s.key("right");
    assert_eq!(painted(&mut s), cards[at + 1].choice, "an arrow previews the next card");
    s.key("down");
    let below = cards[at + 1 + s.read(|_, cx| {
        shelbi_app::settings::theme_gallery::columns(
            view.read(cx).gallery_width().get(),
            crate::views::settings::THEME_CARD_W,
            crate::views::settings::THEME_CARD_GAP,
        )
    })];
    assert_eq!(painted(&mut s), below.choice, "down a row");
    s.key("escape");
    assert_eq!(painted(&mut s), ThemeChoice::Roadster, "Esc puts the kept theme back");
    assert_eq!(s.page(), Some(SettingsPage::Appearance), "the first Esc is the gallery's");
    assert_eq!(saved_keys(&view, &mut s).dark_theme, None);

    s.key("right");
    s.key("enter");
    assert_eq!(painted(&mut s), cards[at + 1].choice);
    assert_eq!(
        saved_keys(&view, &mut s).dark_theme.as_deref(),
        Some(cards[at + 1].choice.id()),
        "Return keeps and saves it"
    );
    s.key("escape");
    assert_eq!(painted(&mut s), cards[at + 1].choice, "nothing to cancel once kept");
}

#[gpui::test]
fn a_theme_shelbi_doesnt_ship_for_a_mode_shows_a_notice_above_the_gallery(cx: &mut TestAppContext) {
    use shelbi_app::theme::ThemeChoice;
    use shelbi_state::ThemePreference;
    let mut s = Settings::open(cx);
    s.open_settings();
    let view = appearance_page(&mut s, in_mode(ThemePreference::Dark, Some("ristretto")));
    assert!(s.drawn("settings-theme-notice"));
    assert_eq!(painted(&mut s), ThemeChoice::Roadster, "Roadster for that mode");
    let gallery = s.bounds("settings-theme-gallery").unwrap();
    assert!(s.bounds("settings-theme-notice").unwrap().bottom() <= gallery.top(), "above the gallery");
    s.click("settings-theme-card-dark-ethereal");
    assert!(!s.drawn("settings-theme-notice"), "a pick settles it");
    assert_eq!(saved_keys(&view, &mut s).dark_theme.as_deref(), Some("ethereal"));

    // A light theme named for dark mode: Roadster there, with the notice.
    s.update(|_, window, cx| {
        view.update(cx, |v, cx| v.load_config(in_mode(ThemePreference::Dark, Some("catppuccin-latte")), window, cx))
    });
    s.settle();
    assert!(s.drawn("settings-theme-notice"), "a light theme isn't a dark mode theme");

    // The Omarchy mode off Omarchy reads as Auto, and says so.
    s.update(|_, window, cx| view.update(cx, |v, cx| v.load_config(in_mode(ThemePreference::Omarchy, None), window, cx)));
    s.settle();
    assert!(s.drawn("settings-theme-notice"), "the Omarchy mode off Omarchy");
}

#[gpui::test]
fn on_omarchy_the_omarchy_mode_is_offered_and_another_mode_stops_following(cx: &mut TestAppContext) {
    use shelbi_app::theme::{Appearance, ThemeChoice};
    use shelbi_state::ThemePreference;
    let mut s = Settings::open(cx);
    s.open_settings();
    let tokyo = crate::theme::omarchy::catalog_theme(shelbi_app::theme::catalog::palette("tokyo-night").unwrap());
    s.update(|_, _, cx| crate::theme::set_system(Some(tokyo), cx));
    // Unset: the default, which follows Omarchy where it runs.
    let view = appearance_page(&mut s, shelbi_state::UserConfig::default());
    s.update(|_, window, cx| {
        crate::theme::apply_setting(shelbi_app::theme::ClientTheme::default(), window, cx)
    });
    s.settle();
    assert_eq!(painted(&mut s), ThemeChoice::Omarchy);
    assert_eq!(s.read(|_, cx| view.read(cx).theme_mode(cx)), ThemePreference::Omarchy);
    assert!(s.drawn("settings-theme-Omarchy"));
    assert!(!s.drawn("settings-theme-notice"));
    for mode in [Appearance::Light, Appearance::Dark] {
        let tag: &'static str =
            Box::leak(format!("{}-active", crate::views::settings::theme_section_selector(mode)).into_boxed_str());
        assert!(!s.drawn(tag), "neither section paints while following Omarchy");
    }
    // A pick keeps its mode's theme and goes on following Omarchy.
    s.click("settings-theme-card-dark-everforest");
    assert_eq!(painted(&mut s), ThemeChoice::Omarchy);
    assert_eq!(saved_keys(&view, &mut s).appearance, None, "the machine's default mode stays");

    s.click("settings-theme-Dark");
    assert_eq!(painted(&mut s), palette("everforest"));
    assert!(!s.read(|_, cx| cx.global::<Theme>().follows_omarchy()), "another mode stops following");
    // An Omarchy switch now changes nothing painted.
    let nord = crate::theme::omarchy::catalog_theme(shelbi_app::theme::catalog::palette("nord").unwrap());
    s.update(|_, _, cx| crate::theme::set_system(Some(nord), cx));
    s.settle();
    assert_eq!(painted(&mut s), palette("everforest"));

    s.click("settings-theme-Omarchy");
    assert_eq!(saved_keys(&view, &mut s).appearance, Some(ThemePreference::Omarchy));
    assert!(s.read(|_, cx| cx.global::<Theme>().follows_omarchy()));
    assert_eq!(
        s.read(|_, cx| cx.global::<Theme>().terminal),
        nord.terminal,
        "following again: the active theme's terminal colors"
    );
}

// ---- Settings ▸ Navigation (`nav-items-settings`) ---------------------------

use crate::views::navigation::{view_selector, NavigationPage};
use shelbi_core::NavView;

impl Settings {
    /// Settings on Navigation, its page loaded from `home`'s files.
    fn open_navigation(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        s.click("settings-nav-navigation");
        let page = s.navigation();
        s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
        s.saved();
        s
    }

    fn navigation(&self) -> Entity<NavigationPage> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).navigation(),
            _ => panic!("Settings is open"),
        })
    }

    /// The labels of the sidebar's nav rows, as the window's model has them.
    fn nav_labels(&self) -> Vec<String> {
        self.read(|w, _| w.model.nav.iter().map(|n| n.label.clone()).collect())
    }
}

#[gpui::test]
fn the_navigation_page_toggles_the_sidebars_views(cx: &mut TestAppContext) {
    let _home = Home::with_project("nav-page", "alpha");
    let mut s = Settings::open_navigation(cx);
    assert_eq!((s.page(), s.selected_row()), (Some(SettingsPage::Navigation), Some(SettingsPage::Navigation)));
    for view in NavView::ALL {
        assert!(s.drawn(view_selector(view)), "{view:?}");
    }
    // The defaults: Orchestrator, Issues, Documentation and Changelog on.
    let page = s.navigation();
    let shown = |s: &Settings| s.read(|_, cx| page.read(cx).form().shown());
    assert_eq!(shown(&s), NavView::DEFAULTS.to_vec());

    // On: written, and the sidebar lists it at once, in the fixed order.
    s.click("navigation-jobs-switch");
    s.saved();
    let on = [NavView::Orchestrator, NavView::Issues, NavView::Docs, NavView::Changelog, NavView::JobsReminders];
    assert_eq!(shown(&s), on);
    assert_eq!(s.nav_labels(), ["Orchestrator", "Issues", "Documentation", "Changelog", "Jobs & Reminders"]);
    assert_eq!(
        shelbi_state::workflow_config::project_nav("alpha"),
        on,
        "written as nav:"
    );

    // Off: gone from the sidebar.
    s.click("navigation-issues-switch");
    s.saved();
    assert_eq!(s.nav_labels(), ["Orchestrator", "Documentation", "Changelog", "Jobs & Reminders"]);
    assert!(!s.read(|w, _| w.model.nav_shows(&shelbi_app::nav::View::Issues)), "no ⌘I for a hidden view");
}

#[gpui::test]
fn the_navigation_page_reorders_by_drag_and_by_keys(cx: &mut TestAppContext) {
    use NavView::*;
    let _home = Home::with_project("nav-order", "alpha");
    let mut s = Settings::open_navigation(cx);
    let page = s.navigation();
    let rows = |s: &Settings| s.read(|_, cx| page.read(cx).form().rows());
    assert_eq!(rows(&s), NavView::ALL);
    for view in NavView::ALL {
        let handle: &'static str = Box::leak(format!("{}-handle", view_selector(view)).into_boxed_str());
        assert!(s.drawn(handle), "{view:?} has a handle");
    }
    assert!(s.above("navigation-docs", "navigation-changelog"));
    assert!(s.above("navigation-changelog", "navigation-jobs"), "Jobs & Reminders is last");

    // Changelog dragged by its handle onto the top half of Documentation:
    // the line shows above it while Changelog is carried, and the drop
    // lands it there and saves.
    let handle = s.center("navigation-changelog-handle");
    s.mouse_down(handle);
    s.mouse_move(gpui::point(handle.x, handle.y - px(6.0)), true);
    let docs = s.bounds("navigation-docs").expect("Documentation's row is drawn");
    let over = gpui::point(docs.center().x, docs.top() + px(4.0));
    s.mouse_move(over, true);
    assert!(s.drawn("navigation-docs-drop-line"), "the drop line shows where it lands");
    s.mouse_up(over);
    s.saved();
    assert!(!s.drawn("navigation-docs-drop-line"), "gone once dropped");
    assert_eq!(rows(&s), [Orchestrator, Issues, Changelog, Docs, JobsReminders]);
    assert!(s.above("navigation-changelog", "navigation-docs"), "drawn in the new order");
    assert_eq!(s.nav_labels(), ["Orchestrator", "Issues", "Changelog", "Documentation"]);
    assert_eq!(shelbi_state::workflow_config::project_nav("alpha"), [Orchestrator, Issues, Changelog, Docs]);

    // Hidden Jobs & Reminders, ⌥↑ on its focused handle: up one row,
    // saved; turned on, it shows in the sidebar where the list has it.
    let jobs = s.read(|_, cx| page.read(cx).handle(JobsReminders).clone());
    s.update(|_, window, cx| jobs.focus(window, cx));
    s.key("alt-up");
    s.saved();
    assert_eq!(rows(&s), [Orchestrator, Issues, Changelog, JobsReminders, Docs]);
    for _ in 0..2 {
        s.key("alt-up");
        s.saved();
    }
    assert_eq!(rows(&s), [Orchestrator, JobsReminders, Issues, Changelog, Docs]);
    s.click("navigation-jobs-switch");
    s.saved();
    assert_eq!(s.nav_labels(), ["Orchestrator", "Jobs & Reminders", "Issues", "Changelog", "Documentation"]);

    // A reload (a restart) reads the same order.
    s.update(|_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
    s.saved();
    assert_eq!(rows(&s), [Orchestrator, JobsReminders, Issues, Changelog, Docs]);
}

/// The settings sidebar takes the keys the page leaves it, so it has the
/// dark background until a field on the page is typed in; a dialog over the
/// page moves nothing (`focus-background`).
#[gpui::test]
fn the_settings_sidebar_is_dark_until_a_field_has_the_keys(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    terminal_page(&mut s, shelbi_state::UserConfig::default());
    s.h.focus_window();
    s.settle();
    assert!(s.read(|w, _| w.nav_is_dark()));
    s.click("settings-ansi-black-regular");
    assert!(!s.read(|w, _| w.nav_is_dark()), "a field on the page has the keys");
    // The tab renamed meanwhile (`rename-shell-tabs`): the page stays dark,
    // and the field has the keys again after.
    let id = s.read(|w, _| w.shown_id());
    let field = s.update(|_, window, cx| window.focused(cx)).expect("the field");
    s.update(|w, window, cx| w.begin_rename(&id, NamePlace::Tab, window, cx));
    s.settle();
    s.settle();
    assert!(s.read(|w, _| w.renaming() && !w.nav_is_dark()));
    s.key("escape");
    s.settle();
    assert!(s.update(|_, window, _| field.is_focused(window)), "the field has the keys again");
    assert!(!s.read(|w, _| w.renaming() || w.nav_is_dark()));
    // Back on the sidebar.
    s.h.focus_window();
    s.settle();
    assert!(s.read(|w, _| w.nav_is_dark()));
    // Renamed with the sidebar focused, it stays with the sidebar.
    s.update(|w, window, cx| w.begin_rename(&id, NamePlace::Tab, window, cx));
    s.settle();
    s.settle();
    assert!(s.read(|w, _| w.renaming() && w.nav_is_dark()));
    s.key("escape");
    s.settle();
    assert!(s.read(|w, _| w.nav_is_dark()));
}

#[path = "app_settings_focus_tests.rs"]
mod focus;

#[gpui::test]
fn the_icon_rows_choose_check_and_remove(cx: &mut TestAppContext) {
    let home = Home::with_project("props-icon", "alpha");
    let root = home.root.join("checkout");
    std::fs::create_dir_all(&root).unwrap();
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><rect width='8' height='8' fill='red'/></svg>";
    for name in ["checkout/a.svg", "checkout/b.svg", "outside.svg"] {
        std::fs::write(home.root.join(name), svg).unwrap();
    }
    let yaml = home.root.join("projects/alpha.yaml");
    let text = std::fs::read_to_string(&yaml).unwrap();
    let placed: Vec<String> = text
        .lines()
        .map(|line| match line.split_once("work_dir:") {
            Some((before, _)) => format!("{before}work_dir: '{}'", root.display()),
            None => line.to_string(),
        })
        .collect();
    std::fs::write(&yaml, placed.join("\n") + "\n").unwrap();
    let mut s = Settings::open_properties(cx);
    s.h.cx.update(|window, cx| {
        crate::project_icons::enable(cx);
        let alpha = shelbi_app::source::ProjectKey::local("alpha");
        crate::project_icons::want(window.window_handle().window_id(), vec![alpha], window.scale_factor(), cx);
    });
    let page = s.properties();
    assert!(s.above("properties-name", "properties-icon") && s.above("properties-icon", "properties-dark-icon"));
    assert!(s.above("properties-dark-icon", "properties-repository"));
    assert!(s.drawn("properties-icon-choose") && !s.drawn("properties-icon-remove"), "nothing to remove");
    let takes_dark = |s: &Settings| s.read(|_, cx| page.read(cx).form().takes_icon(true));
    assert!(!takes_dark(&s), "no dark one alone");

    let choose = |s: &mut Settings, dark: bool, path: std::path::PathBuf| {
        s.update(|_, window, cx| page.update(cx, |p, cx| p.choose_icon(dark, path.display().to_string(), window, cx)));
        s.saved();
    };
    let saved = || shelbi_state::load_project("alpha").unwrap().icon;
    choose(&mut s, false, home.root.join("outside.svg"));
    assert!(s.drawn("properties-icon-error"), "it says why");
    assert_eq!(saved(), None, "and saves nothing");

    choose(&mut s, false, root.join("a.svg"));
    let icon = shelbi_core::ProjectIcon::new("a.svg");
    assert_eq!(saved(), Some(shelbi_core::IconSetting::Icon(icon.clone())), "from the project's folder");
    assert!(!s.drawn("properties-icon-error") && s.drawn("properties-icon-remove"));
    assert!(s.drawn("properties-icon-preview") && s.drawn("properties-dark-icon-preview"), "Same as Icon shows it too");
    assert!(takes_dark(&s) && !s.drawn("properties-dark-icon-remove"));

    choose(&mut s, true, root.join("b.svg"));
    let both = shelbi_core::ProjectIcon { dark: Some("b.svg".into()), ..icon.clone() };
    assert_eq!(saved(), Some(shelbi_core::IconSetting::Icon(both)));

    // The file goes: its row says so.
    std::fs::remove_file(root.join("b.svg")).unwrap();
    s.h.cx.executor().advance_clock(Duration::from_millis(1100));
    s.saved();
    assert!(s.drawn("properties-dark-icon-error") && !s.drawn("properties-icon-error"));

    s.click("properties-dark-icon-remove");
    s.saved();
    assert_eq!(saved(), Some(shelbi_core::IconSetting::Icon(icon)));
    s.click("properties-icon-remove");
    s.saved();
    assert_eq!(saved(), Some(shelbi_core::IconSetting::Removed), "nothing looks for one again");
    assert!(!s.drawn("properties-icon-preview") && !takes_dark(&s));
}

// ---- Phones ------------------------------------------------------------------

impl Settings {
    fn phones(&self) -> Entity<crate::views::settings_phones::PhonesSettings> {
        self.read(|w, cx| match &w.route {
            Route::Settings(view) => view.read(cx).phones(),
            _ => panic!("Settings is open"),
        })
    }
}

#[gpui::test]
fn phones_opens_on_ctrl_5_touches_no_authorized_keys_and_asks_before_a_remove(cx: &mut TestAppContext) {
    use shelbi_app::settings::phones::PhonesDone;
    let mut s = Settings::open(cx);
    s.open_settings();
    s.key(&crate::keys::test_keys::row_spec("ctrl-5"));
    assert_eq!(s.page(), Some(SettingsPage::Phones));
    assert!(s.drawn("settings-page-phones") && s.drawn("settings-nav-phones"));
    // A test's page refuses its work, and says so.
    s.settle();
    assert!(s.drawn("phones-list-error"), "the refusal shows");

    let page = s.phones();
    s.update(|_, _, cx| {
        page.update(cx, |p, cx| {
            p.model().done(PhonesDone::Listed(Ok(vec![shelbi_app::phones::Phone {
                id: "johns-iphone".into(),
                name: "John's iPhone".into(),
                key: "ssh-ed25519 AAAA".into(),
                fingerprint: "SHA256:abc".into(),
                paired_at: chrono::Utc::now(),
                authorized_keys: "/nowhere/authorized_keys".into(),
                line: String::new(),
                last_used: None,
            }])));
            cx.notify();
        })
    });
    s.settle();
    assert!(s.drawn("phones-row-johns-iphone") && s.drawn("phones-add-button"));
    s.click("phones-remove-johns-iphone");
    assert!(s.drawn("phones-remove"), "Remove asks first");
    s.key("escape");
    assert!(!s.drawn("phones-remove"), "Esc keeps it");
    assert!(s.drawn("phones-row-johns-iphone"));
}
