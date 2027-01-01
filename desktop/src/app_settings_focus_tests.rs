//! Which side of Settings has the keyboard, by the background each is painted
//! on (`settings-focus-surface`): the page once it is pressed or Ctrl+L goes
//! to it, until the sidebar takes the keys back, on every page.

use gpui::{point, Modifiers, MouseButton, Point, VisualTestContext, WindowHandle};
use shelbi_app::settings::pages;

use super::super::surface_host::painted;
use super::super::window_tests as windows;
use super::*;
use crate::keys::test_keys::row_spec;

/// The side of Settings that is lit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lit {
    Sidebar,
    Page,
}
use Lit::{Page, Sidebar};

/// The side painted on the canvas, inside its edge; the other must be on the
/// window's background, and the lit one must be the card.
fn lit_in(vcx: &mut VisualTestContext) -> Lit {
    let column = vcx.debug_bounds("leading-column").expect("the sidebar shows");
    let page = vcx.debug_bounds("settings").expect("the page shows");
    // Clear of the card's round corners, and of a notice's band.
    let y = column.top() + column.size.height * 0.6;
    let sides = [column, page].map(|side| point(side.left() + px(3.0), y));
    let (fills, theme, card) = vcx.update(|window, cx| {
        let fills = sides.map(|at| painted::fill(window, at).expect("painted"));
        (fills, *cx.global::<Theme>(), crate::theme::card::bounds(window, cx).expect("a card"))
    });
    let lit = fills.map(|fill| {
        let lit = painted::same(fill, theme.canvas);
        assert!(lit || painted::same(fill, theme.sidebar), "neither surface: {fill:?}");
        lit
    });
    let (side, at) = match lit {
        [true, false] => (Sidebar, sides[0]),
        [false, true] => (Page, sides[1]),
        both => panic!("one side is lit, not {both:?}"),
    };
    assert!(card.contains(&at), "the lit side is the card");
    side
}

impl Settings {
    fn lit(&mut self) -> Lit {
        self.settle();
        lit_in(&mut self.h.cx)
    }

    fn press(&mut self, at: Point<Pixels>) {
        self.h.cx.simulate_click(at, Modifiers::none());
        self.settle();
    }

    /// The page's empty corner, at its foot on the right.
    fn empty_space(&mut self) -> Point<Pixels> {
        let page = self.bounds("settings").expect("the page shows");
        page.bottom_right() - point(px(12.0), px(24.0))
    }

    fn view(&self) -> Entity<SettingsView> {
        self.read(|w, _| match &w.route {
            Route::Settings(view) => view.clone(),
            _ => panic!("Settings is open"),
        })
    }

    fn focused(&mut self) -> Option<gpui::FocusHandle> {
        self.h.cx.update(|window, cx| window.focused(cx))
    }

    fn scrolled(&self) -> f32 {
        let view = self.view();
        self.read(|_, cx| -f32::from(view.read(cx).page_scroll(cx).offset().y))
    }

    /// A window no page fits in.
    fn short(&mut self) {
        self.h.cx.simulate_resize(gpui::size(px(900.0), px(380.0)));
        self.settle();
    }

    /// The Terminal page, with a field focused.
    fn on_a_field(cx: &mut TestAppContext) -> Settings {
        let mut s = Settings::open(cx);
        s.open_settings();
        terminal_page(&mut s, shelbi_state::UserConfig::default());
        s.click("settings-font-size");
        assert!(!s.page_focused() && !s.window_focused(), "the field has the keys");
        s
    }
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// `page`'s scaffold's name, its parts' debug selectors' prefix.
fn scaffold(page: SettingsPage) -> &'static str {
    match page {
        SettingsPage::General => "settings-general",
        SettingsPage::Appearance => "settings-appearance",
        SettingsPage::Keybindings => "settings-keybindings",
        SettingsPage::Terminal => "settings-terminal",
        SettingsPage::Phones => "settings-phones",
        SettingsPage::Properties => "settings-properties",
        SettingsPage::Orchestrator => "settings-orchestrator",
        SettingsPage::Workspaces => "settings-workspaces",
        SettingsPage::Workflows => "settings-workflows",
        SettingsPage::Agents => "settings-agents",
        SettingsPage::Issues => "settings-issues",
        SettingsPage::Docs => "settings-docs",
        SettingsPage::Changelog => "settings-changelog",
        SettingsPage::Navigation => "settings-navigation",
    }
}

#[gpui::test]
fn every_page_takes_the_keys_from_a_press_or_ctrl_l_and_gives_them_back(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    assert_eq!(s.lit(), Sidebar, "Settings opens on its sidebar");
    for page in pages() {
        s.click(page.selector());
        assert_eq!(s.page(), Some(page));
        assert_eq!(s.lit(), Sidebar, "{page:?}: picked in the sidebar");
        // Empty space, its title, its eyebrow.
        let corner = s.empty_space();
        s.press(corner);
        assert_eq!(s.lit(), Page, "{page:?}: empty space");
        for part in ["title", "eyebrow"] {
            s.key("ctrl-h");
            assert_eq!(s.lit(), Sidebar, "{page:?}: Ctrl+H");
            s.click(leak(format!("{}-{part}", scaffold(page))));
            assert_eq!(s.lit(), Page, "{page:?}: its {part}");
        }
        s.key("ctrl-h");
        s.key("ctrl-l");
        assert_eq!(s.lit(), Page, "{page:?}: Ctrl+L");
        // The scrolling keys are the page's, not the sidebar's.
        assert!(s.page_focused(), "{page:?}");
        let end = {
            let view = s.view();
            s.read(|_, cx| f32::from(view.read(cx).page_scroll(cx).max_offset().y))
        };
        s.key("end");
        assert_eq!(s.scrolled(), end, "{page:?}: End");
        s.key("home");
        assert_eq!(s.scrolled(), 0.0, "{page:?}: Home");
        assert_eq!((s.selected_row(), s.page()), (Some(page), Some(page)));
        assert_eq!(s.lit(), Page, "{page:?}: still");
        // And back by a press on the sidebar, off its rows.
        s.click("settings-title");
        assert_eq!(s.lit(), Sidebar, "{page:?}: the sidebar pressed");
    }
}

/// The sidebar's own ways about keep it lit: its arrows, Return and ⌃N.
#[gpui::test]
fn changing_pages_leaves_the_keys_where_they_are(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    for key in ["down", "enter", "up", "enter"] {
        s.key(key);
        assert_eq!(s.lit(), Sidebar, "{key}");
    }
    s.key(&row_spec("ctrl-3"));
    assert_eq!((s.page(), s.lit()), (Some(SettingsPage::Keybindings), Sidebar));
    // From the page, the new page has them.
    s.key("ctrl-l");
    for (n, page) in [(4, SettingsPage::Terminal), (9, SettingsPage::Agents), (1, SettingsPage::General)] {
        s.key(&row_spec(&format!("ctrl-{n}")));
        assert_eq!((s.page(), s.lit()), (Some(page), Page), "from the page");
    }
    // From a control on it too, though the control went with its page.
    s.key(&row_spec("ctrl-3"));
    s.click("keybindings-search");
    s.key(&row_spec("ctrl-1"));
    assert_eq!((s.page(), s.lit()), (Some(SettingsPage::General), Page));
    assert!(s.page_focused());
    // ⌘, again is the sidebar's.
    s.open_settings();
    assert_eq!(s.lit(), Sidebar, "opened again");
    // Esc leaves from the page as from the sidebar.
    s.key("ctrl-l");
    s.key("escape");
    assert_eq!(s.page(), None);
}

#[gpui::test]
fn the_scrolling_keys_scroll_the_focused_page(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    general_page(&mut s, shelbi_state::UserConfig::default());
    s.short();
    s.key("down");
    assert_eq!((s.selected_row(), s.scrolled()), (Some(SettingsPage::Appearance), 0.0), "the sidebar's");
    s.key("up");
    s.key("ctrl-l");
    s.key("down");
    let line = s.scrolled();
    assert!(line > 0.0);
    s.key("down");
    assert_eq!(s.scrolled(), line * 2.0);
    s.key("up");
    assert_eq!(s.scrolled(), line);
    s.key("up");
    s.key("up");
    assert_eq!(s.scrolled(), 0.0, "no further than the top");
    s.key("pagedown");
    let screen = s.scrolled();
    assert!(screen > line);
    s.key("pageup");
    assert_eq!(s.scrolled(), 0.0);
    s.key("end");
    let end = s.scrolled();
    assert!(end >= screen);
    s.key("pagedown");
    assert_eq!(s.scrolled(), end, "no further than the end");
    s.key("home");
    assert_eq!(s.scrolled(), 0.0);
    assert_eq!((s.selected_row(), s.lit()), (Some(SettingsPage::General), Page), "the selection never moved");
    // On a control they are the control's.
    s.key("tab");
    assert!(!s.page_focused());
    s.key("pagedown");
    assert_eq!(s.scrolled(), 0.0);
}

#[gpui::test]
fn ctrl_l_goes_back_to_the_control_that_had_the_keys(cx: &mut TestAppContext) {
    let mut s = Settings::on_a_field(cx);
    let field = s.focused();
    assert_eq!(s.lit(), Page);
    s.key("ctrl-l");
    assert_eq!(s.focused(), field, "already there");
    s.click("settings-title");
    assert_eq!(s.lit(), Sidebar);
    s.key("ctrl-l");
    assert_eq!((s.focused(), s.lit()), (field.clone(), Page));
    // A page with none of its own has them itself, and this one still
    // remembers.
    s.click("settings-nav-general");
    s.key("ctrl-l");
    assert!(s.page_focused());
    s.click("settings-nav-terminal");
    s.key("ctrl-l");
    assert_eq!(s.focused(), field);
    // One that has gone leaves the page.
    s.key("ctrl-h");
    s.click("settings-nav-general");
    let gone = s.h.cx.update(|_, cx| cx.focus_handle());
    s.update(|_, window, cx| window.focus(&gone, cx));
    s.settle();
    assert_eq!(s.lit(), Sidebar, "never drawn: the lit side stands");
    s.key("ctrl-l");
    s.h.focus_window();
    s.key("ctrl-l");
    assert!(s.page_focused());
}

/// A control that lets its keys go, or goes away with them, leaves them with
/// the page.
#[gpui::test]
fn a_control_that_gives_up_the_keys_leaves_them_to_the_page(cx: &mut TestAppContext) {
    let mut s = Settings::on_a_field(cx);
    s.key("escape");
    assert_eq!((s.page_focused(), s.lit()), (true, Page), "Esc in a field");
    assert_eq!(s.page(), Some(SettingsPage::Terminal), "it left the field, not Settings");

    // The picker's trigger has them once it closes, then the page.
    s.click("settings-font-button");
    s.key("escape");
    assert_eq!(s.lit(), Page, "a closed picker");
    s.key("escape");
    assert!(s.page_focused());

    // An empty search.
    s.key(&row_spec("ctrl-3"));
    s.click("keybindings-search");
    s.key("c");
    s.key("escape");
    s.key("escape");
    assert_eq!((s.page_focused(), s.lit()), (true, Page), "the search");

    // Let go of altogether, and gone from the page.
    s.click("keybindings-search");
    s.update(|_, window, cx| window.blur(cx));
    s.settle();
    assert_eq!((s.page_focused(), s.lit()), (true, Page), "blurred");
    s.key("ctrl-h");
    s.update(|_, window, cx| window.blur(cx));
    s.settle();
    assert_eq!((s.window_focused(), s.lit()), (true, Sidebar), "the sidebar's stay its own");
}

#[gpui::test]
fn a_tables_rows_leave_the_keys_to_the_page(cx: &mut TestAppContext) {
    let _home = Home::with_project("sf-table", "alpha");
    let mut s = Settings::open_agents(cx);
    let page = s.agents();
    assert_eq!(s.lit(), Sidebar);
    s.key("ctrl-l");
    s.key("tab");
    assert!(!s.page_focused() && !s.window_focused(), "Tab goes to its first control");
    let first = s.focused();
    assert_eq!(s.lit(), Page);
    s.key("tab");
    assert_ne!(s.focused(), first, "and on");
    s.key("shift-tab");
    assert_eq!(s.focused(), first);
    s.update(|_, window, cx| {
        let page = page.read(cx).table().clone();
        page.update(cx, |t, cx| t.focus(window, cx));
    });
    s.settle();
    assert!(!s.page_focused());
    s.key("escape");
    assert_eq!((s.page_focused(), s.lit()), (true, Page), "Esc in its rows");
}

/// Tab from the page goes to a control on it, and stays on the page.
#[gpui::test]
fn tab_walks_the_pages_controls(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    general_page(&mut s, shelbi_state::UserConfig::default());
    s.key("ctrl-l");
    s.key("tab");
    let editor = s.view();
    let editor = s.read(|_, cx| gpui::Focusable::focus_handle(editor.read(cx).tool_select(ToolSetting::Editor).read(cx), cx));
    assert_eq!(s.focused(), Some(editor.clone()), "General's first is Editor");
    assert_eq!(s.selected_row(), Some(SettingsPage::General), "not the sidebar's");
    let mut seen = 1;
    loop {
        s.key("tab");
        assert_eq!(s.lit(), Page);
        assert!(!s.page_focused() && !s.window_focused());
        if s.focused() == Some(editor.clone()) {
            break;
        }
        seen += 1;
        assert!(seen < 50, "it comes round");
    }
    assert!(seen > 3, "{seen}");
    // In the sidebar Tab is still its own.
    s.key("ctrl-h");
    s.key("tab");
    assert_eq!(s.selected_row(), Some(SettingsPage::Appearance));
}

/// What floats over Settings moves neither side's background, and the keys
/// go back where they were.
#[gpui::test]
fn what_floats_over_settings_leaves_the_lit_side(cx: &mut TestAppContext) {
    let mut s = Settings::on_a_field(cx);
    let field = s.focused();
    for from in ["the sidebar", "the page", "a field"] {
        match from {
            "the sidebar" => s.key("ctrl-h"),
            "the page" => {
                let corner = s.empty_space();
                s.press(corner);
            }
            _ => s.click("settings-font-size"),
        }
        let (was, had) = (s.lit(), s.focused());
        let back = |s: &mut Settings, what: &str| {
            assert_eq!((s.lit(), s.focused()), (was, had.clone()), "{from}: {what}");
        };
        assert_eq!(was, if from == "the sidebar" { Sidebar } else { Page });
        assert!(from != "a field" || had == field);

        s.update(|w, window, cx| w.open_palette(window, cx));
        assert_eq!(s.lit(), was, "{from}: under the palette");
        s.key("escape");
        back(&mut s, "the palette closed");

        s.update(|w, window, cx| w.open_feedback(window, cx));
        assert_eq!(s.lit(), was, "{from}: under a dialog");
        s.key("escape");
        assert!(!s.read(|w, _| w.modal_open()));
        back(&mut s, "the dialog closed");

        // A dialog the palette opened.
        s.update(|w, window, cx| w.open_palette(window, cx));
        s.settle();
        s.update(|w, window, cx| w.open_feedback(window, cx));
        assert_eq!(s.lit(), was);
        s.key("escape");
        back(&mut s, "the palette's dialog closed");

        let tab = s.bounds("tab-alpha").expect("the tab").center();
        s.h.cx.simulate_mouse_down(tab, MouseButton::Right, Modifiers::none());
        s.h.cx.simulate_mouse_up(tab, MouseButton::Right, Modifiers::none());
        s.h.cx.run_until_parked();
        assert!(s.read(|w, _| w.tab_menu.is_open()));
        assert_eq!(s.lit(), was, "{from}: under a menu");
        s.key("escape");
        back(&mut s, "the menu closed");
        assert!(s.page().is_some(), "{from}: Settings is still open");

        let id = s.read(|w, _| w.shown_id());
        s.update(|w, window, cx| w.begin_rename(&id, NamePlace::Tab, window, cx));
        assert_eq!(s.lit(), was, "{from}: a tab renamed");
        assert!(s.read(|w, _| w.renaming()));
        s.key("escape");
        back(&mut s, "the name kept");
    }
}

/// The page's own menu and picker float over it too.
#[gpui::test]
fn the_pages_own_menu_leaves_the_page_lit(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    s.click("settings-keybindings-menu");
    assert!(s.drawn("settings-open-keys"));
    assert_eq!(s.lit(), Page, "opened on the page");
    let corner = s.empty_space();
    s.press(corner);
    assert!(!s.drawn("settings-open-keys"));
    assert_eq!(s.lit(), Page, "closed");
}

/// A notice's band and the gap that resizes the sidebar are neither side's.
#[gpui::test]
fn a_press_beside_them_moves_nothing(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.update(|w, _, _| w.banner = Some("A notice".into()));
    for from in [Sidebar, Page] {
        s.key(if from == Page { "ctrl-l" } else { "ctrl-h" });
        for beside in ["banner", "sidebar-resize"] {
            s.h.click_selector(beside);
            assert_eq!(s.lit(), from, "{beside}");
        }
        let window = s.h.cx.update(|window, _| window.viewport_size());
        s.press(point(window.width - px(3.0), px(300.0)));
        assert_eq!(s.lit(), from, "the window's edge");
        // The keys still work.
        s.key(&row_spec("ctrl-1"));
        s.key("home");
        assert_eq!(s.lit(), from);
    }
}

/// With the sidebar hidden the page is all there is, and has the keys.
#[gpui::test]
fn a_hidden_sidebar_leaves_the_keys_to_the_page(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    general_page(&mut s, shelbi_state::UserConfig::default());
    s.short();
    s.click("settings-toggle");
    s.settle();
    assert!(!s.drawn("settings-sidebar"));
    assert!(s.page_focused());
    s.key("down");
    assert!(s.scrolled() > 0.0);
    s.update(|w, window, cx| w.open_palette(window, cx));
    s.settle();
    assert!(s.window_focused(), "the palette's keys stay with it");
    s.key("escape");
    assert!(s.page_focused());
    s.click("tab-bar-sidebar");
    assert_eq!(s.lit(), Page, "it comes back without them");
}

/// The workflow editor has the window, and hands the keys back to the side it
/// was opened from.
#[gpui::test]
fn the_editor_gives_the_keys_back_to_the_side_it_opened_from(cx: &mut TestAppContext) {
    let _home = Home::with_project("sf-editor", "alpha");
    let mut s = Settings::open_workflows(cx);
    for from in [Sidebar, Page] {
        s.key(if from == Page { "ctrl-l" } else { "ctrl-h" });
        let name = s.read(|_, cx| s.workflows().read(cx).state().config().expect("read").workflows().next().expect("one").name.clone());
        s.update(|w, window, cx| w.edit_workflow(name, window, cx));
        s.settle();
        assert!(!s.drawn("settings-sidebar") && s.window_focused(), "the editor's keys are the window's");
        s.key("escape");
        assert!(s.drawn("settings-sidebar"), "Esc is its Back");
        assert_eq!(s.lit(), from);
    }
}

/// On a translucent window each side is one coat of glass, whichever is lit,
/// on every page.
#[gpui::test]
fn no_page_paints_over_the_glass(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.h.cx.update(|_, cx| {
        let glass = cx.global::<Theme>().with_opacity(0.7);
        crate::theme::install(glass, cx);
    });
    for page in pages() {
        s.click(page.selector());
        for side in ["ctrl-h", "ctrl-l"] {
            s.key(side);
            s.settle();
            let (column, area) = (s.bounds("leading-column").unwrap(), s.bounds("settings").unwrap());
            for region in [column, area] {
                let at = point(region.left() + px(3.0), column.bottom() - px(20.0));
                let coats = s.h.cx.update(|window, _| painted::coats(window, at));
                assert_eq!(coats.len(), 1, "{page:?}, {side}: {coats:?}");
            }
        }
    }
}

/// In light and in dark, the form bar pinned to the page's foot and the
/// search pinned to its head are on the page's own surface.
#[gpui::test]
fn what_is_pinned_to_a_page_follows_it(cx: &mut TestAppContext) {
    let mut s = Settings::open_keybindings(cx);
    for (mode, system) in
        [(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark), (shelbi_state::ThemePreference::Light, gpui::WindowAppearance::Light)]
    {
        s.h.cx.update(|_, cx| crate::theme::install(Theme::resolve(mode, system), cx));
        for from in [Sidebar, Page] {
            s.key(if from == Page { "ctrl-l" } else { "ctrl-h" });
            let page = s.view();
            s.update(|_, _, cx| {
                let scroll = page.read(cx).page_scroll(cx);
                scroll.set_offset(point(px(0.0), -scroll.max_offset().y));
                cx.notify();
            });
            assert_eq!(s.lit(), from, "{mode:?}");
            let bar = s.bounds("keybindings-toolbar-pinned").expect("the search is pinned");
            let (fill, theme) = s.h.cx.update(|window, cx| {
                let at = point(bar.left() + px(16.0), bar.top() + px(3.0));
                (painted::fill(window, at).expect("painted"), *cx.global::<Theme>())
            });
            let want = if from == Page { theme.canvas } else { theme.sidebar };
            assert!(painted::same(fill, want), "{mode:?}, {from:?} lit: {fill:?}");
        }
        // A press on it, which the rows under it don't see, is the page's.
        s.key("ctrl-h");
        let bar = s.bounds("keybindings-toolbar-pinned").expect("still pinned");
        s.press(point(bar.left() + px(16.0), bar.top() + px(3.0)));
        assert_eq!(s.lit(), Page, "{mode:?}: pressed");
    }
}

/// The card slides between the sidebar and the page, and what is pinned to
/// the page, opaque over the rows under it, shows it pass.
#[gpui::test]
fn the_card_slides_in_settings_and_under_the_pinned_search(cx: &mut TestAppContext) {
    let mut s = Settings::open(cx);
    s.open_settings();
    s.update(|w, window, cx| w.open_settings(Some(SettingsPage::Keybindings), window, cx));
    s.settle();
    s.key("ctrl-l");
    let page = s.view();
    s.update(|_, _, cx| {
        let scroll = page.read(cx).page_scroll(cx);
        scroll.set_offset(point(px(0.0), -scroll.max_offset().y));
        cx.notify();
    });
    assert_eq!(s.lit(), Page);
    // Along the bar's top, clear of the page's corners, where nothing in
    // it is.
    let bar = s.bounds("keybindings-toolbar-pinned").expect("the search is pinned");
    let spots: Vec<Point<Pixels>> = s.h.cx.update(|window, cx| {
        let theme = *cx.global::<Theme>();
        let along = |i: i32| point(bar.left() + px(14.0) + (bar.size.width - px(28.0)) * (i as f32 / 47.0), bar.top() + px(3.0));
        let bare = |at: &Point<Pixels>| {
            painted::fill(window, *at).is_some_and(|fill| painted::same(fill, theme.canvas) || painted::same(fill, theme.sidebar))
        };
        (0..48).map(along).filter(bare).collect()
    });
    assert!(spots.len() > 20, "{} spots", spots.len());
    s.h.key("ctrl-h");
    s.h.draw();
    let (mut frames, mut both) = (0, 0);
    while s.read(|w, _| w.card_slides()) {
        let (card, fills, theme) = s.h.cx.update(|window, cx| {
            let card = crate::theme::card::bounds(window, cx).expect("a card");
            let fills: Vec<_> = spots
                .iter()
                // Clear of the card's edge.
                .filter(|at| [card.left(), card.right()].iter().all(|edge| (at.x - *edge).abs() > px(crate::theme::card::RADIUS)))
                .map(|at| (card.contains(at), painted::fill(window, *at).expect("painted")))
                .collect();
            (card, fills, *cx.global::<Theme>())
        });
        for (on, fill) in &fills {
            let want = if *on { theme.canvas } else { theme.sidebar };
            assert!(painted::same(*fill, want), "frame {frames}: on the card: {on}, {card:?}: {fill:?}");
        }
        both += usize::from(fills.iter().any(|(on, _)| *on) && fills.iter().any(|(on, _)| !*on));
        frames += 1;
        s.now.set(s.now.get() + Duration::from_millis(16));
        s.h.draw();
    }
    assert!(frames > 8 && both > 2, "{frames} frames, {both} with the card's edge in the bar");
    let region = s.bounds("leading-column").expect("drawn");
    let card = s.h.cx.update(|window, cx| crate::theme::card::bounds(window, cx)).expect("a card");
    assert!((card.left() - region.left()).abs() < px(1.0), "{card:?} on {region:?}");
    // And back.
    s.h.key("ctrl-l");
    s.h.draw();
    assert!(s.read(|w, _| w.card_slides()));
    assert_eq!(s.lit(), Page);
}

/// Settings with no project has both sides too.
#[gpui::test]
fn settings_with_no_project_has_both_sides(cx: &mut TestAppContext) {
    let f = windows::fixture(cx);
    cx.update(|cx| cx.set_global(TerminalSettings::default()));
    let h = windows::open(cx, &f, "alpha", 0);
    windows::update(cx, h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    windows::update(cx, h, |w, window, cx| w.after_quit_project(ProjectKey::local("alpha"), window, cx));
    windows::update(cx, h, |w, window, cx| w.perform(HostCall::OpenSettings, window, cx));
    let lit = |cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>| {
        windows::draw(cx, h);
        windows::draw(cx, h);
        lit_in(&mut windows::vcx(cx, h))
    };
    assert!(windows::read(cx, h, |w, _| w.settings_alone()));
    assert_eq!(lit(cx, h), Sidebar);
    windows::click_in(cx, h, "settings-general-title");
    assert_eq!(lit(cx, h), Page);
    windows::vcx(cx, h).simulate_keystrokes("ctrl-h");
    assert_eq!(lit(cx, h), Sidebar);
    windows::vcx(cx, h).simulate_keystrokes("ctrl-l");
    assert_eq!(lit(cx, h), Page);
    windows::vcx(cx, h).simulate_keystrokes(&row_spec("ctrl-3"));
    assert_eq!(windows::read(cx, h, |w, _| w.settings_nav.page()), SettingsPage::Keybindings);
    assert_eq!(lit(cx, h), Page);
    windows::vcx(cx, h).simulate_keystrokes("escape");
    windows::draw(cx, h);
    assert!(!windows::read(cx, h, |w, _| matches!(w.route, Route::Settings(_))), "Esc leaves from the page");
}
