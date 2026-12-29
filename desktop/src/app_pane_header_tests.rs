//! The header every pane has (`pane-headers`): one shape whatever the pane
//! shows, its line with the focus, its ⋮ menu acting on its own pane, and
//! the terminal under it.

use shelbi_app::panes::Direction;

use super::super::super::window_tests::click_in;
use super::*;
use crate::panes::header::{PaneSpot, HEADER_H};

/// A pane dragged by its header (`pane-header-drag`).
#[path = "app_pane_drag_tests.rs"]
mod drag;

/// The edges between panes and beside the sidebar, dragged (`pane-edge-drag`).
#[path = "app_pane_edge_tests.rs"]
mod edges;

/// [`pages`], the highlight where the focus is at once.
fn steady(cx: &mut TestAppContext) -> (Fixture, Win, Arc<State>, Scratch) {
    let (f, h, state, scratch) = pages(cx);
    update(cx, h, |w, _, _| {
        w.reduce_motion = Rc::new(|| true);
        w.land_card();
    });
    draw(cx, h);
    (f, h, state, scratch)
}

/// `what` of the header in region `region` (`pane-header-main`).
fn part(cx: &mut TestAppContext, h: Win, what: &str, region: &str) -> Option<Bounds<Pixels>> {
    bounds_in(cx, h, leak(format!("pane-{what}-{region}")))
}

fn header(cx: &mut TestAppContext, h: Win, region: &str) -> Bounds<Pixels> {
    part(cx, h, "header", region).unwrap_or_else(|| panic!("{region} has a header"))
}

/// The regions of a page split with `pane`.
fn regions(pane: &PaneId) -> [String; 2] {
    ["main".into(), format!("pane-{pane}")]
}

/// Which of `regions` have the bottom line.
fn lined(cx: &mut TestAppContext, h: Win, regions: &[String]) -> Vec<String> {
    draw(cx, h);
    regions.iter().filter(|r| part(cx, h, "line", r).is_some()).cloned().collect()
}

/// The open ⋮ menu's pane and rows.
fn menu(cx: &mut TestAppContext, h: Win) -> Option<(PaneSpot, Vec<Option<String>>)> {
    read(cx, h, |w, _| w.pane_menu().spot().cloned().map(|spot| (spot, w.pane_menu().labels())))
}

fn labels(rows: &[Option<&str>]) -> Vec<Option<String>> {
    rows.iter().map(|r| r.map(str::to_string)).collect()
}

fn open_menu(cx: &mut TestAppContext, h: Win, region: &str) {
    click_in(cx, h, leak(format!("pane-more-{region}")));
    cx.run_until_parked();
    draw(cx, h);
}

fn press_menu_key(cx: &mut TestAppContext, h: Win) {
    keys(cx, h, &crate::menus::tree::keystroke(&crate::keys::pane_menu_chord()).unwrap());
}

/// The same header on every page, alone and beside a shell: its height, its
/// ⋮, and its line, which only the focused pane has.
#[gpui::test]
fn every_page_and_its_split_panes_have_the_same_header(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = steady(cx);
    let pages = [
        Page::Orchestrator,
        Page::Issues,
        Page::Docs,
        Page::Changelog,
        Page::Activity,
        Page::Machines,
        Page::Jobs,
        ws("one"),
        rv("r-1"),
    ];
    for page in pages {
        go(cx, h, &page);
        update(cx, h, |w, window, cx| w.focus_main(window, cx));
        // A review's keys start in its panel, in the sidebar's place.
        let lone = if matches!(page, Page::Review(_)) { vec![] } else { vec!["main"] };
        assert_eq!(lined(cx, h, &["main".into()]), lone, "{page:?}: alone and focused");
        let area = bounds_in(cx, h, "main-area").unwrap();
        let alone = header(cx, h, "main");
        assert_eq!((alone.top(), alone.left(), alone.right()), (area.top(), area.left(), area.right()), "{page:?}");
        update(cx, h, |w, window, cx| w.focus_sidebar(window, cx));
        assert!(lined(cx, h, &["main".into()]).is_empty(), "{page:?}: the sidebar has the focus");
        update(cx, h, |w, window, cx| w.focus_main(window, cx));

        let shell = shell_pane(cx, h);
        let both = regions(&shell);
        assert_eq!(lined(cx, h, &both), [both[1].as_str()], "{page:?}: the new shell's alone");
        let [main, side] = both.clone().map(|r| (header(cx, h, &r), part(cx, h, "more", &r).unwrap()));
        for (bar, more) in [main, side] {
            assert_eq!(bar.size.height, px(HEADER_H), "{page:?}");
            assert_eq!(more.size, size(px(32.0), px(32.0)), "{page:?}");
            assert_eq!(bar.right() - more.right(), px(10.0), "{page:?}: the ⋮ hangs 2 past the header's 12");
            assert_eq!(more.center().y, bar.center().y, "{page:?}");
        }
        assert_eq!(main.0.top(), side.0.top(), "{page:?}: side by side at one height");
        chord(cx, h, PaneCommand::Focus(Direction::Left));
        assert_eq!(lined(cx, h, &both), lone, "{page:?}: the line went with the focus");
    }
}

/// While the highlight slides, each header has the line for as long as some of
/// the highlight is on its pane. (Where on it: `app_card_slide_tests.rs`.)
#[gpui::test]
fn the_line_goes_in_step_with_the_highlight(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = steady(cx);
    let shell = shell_pane(cx, h);
    let both = regions(&shell);
    let now = Rc::new(std::cell::Cell::new(std::time::Instant::now()));
    let clock = now.clone();
    update(cx, h, move |w, _, _| {
        w.clock = Rc::new(move || clock.get());
        w.reduce_motion = Rc::new(|| false);
    });
    draw(cx, h);
    assert_eq!(lined(cx, h, &both), [both[1].as_str()]);
    update(cx, h, |w, window, cx| w.run_pane_command(PaneCommand::Focus(Direction::Left), window, cx));
    draw(cx, h);
    let mut shared = 0;
    for _ in 0..60 {
        now.set(now.get() + Duration::from_millis(16));
        shared += usize::from(lined(cx, h, &both).len() == 2);
    }
    assert!(shared > 0, "both have some of it on the way");
    assert_eq!(lined(cx, h, &both), ["main"]);
}

/// The line's color, as the screen gets it: in every theme the color of a
/// pane without the focus.
#[gpui::test]
fn the_line_is_an_unselected_panes_color(cx: &mut TestAppContext) {
    use shelbi_app::theme::{Appearance, ClientTheme, ThemeChoice, ThemePreference};
    let (_f, h, _, _s) = steady(cx);
    go(cx, h, &Page::Changelog);
    let shell = shell_pane(cx, h);
    let both = regions(&shell);
    let light = ClientTheme::roadster(ThemePreference::Light);
    let dark = ClientTheme::roadster(ThemePreference::Dark);
    let palette = |id| ThemeChoice::parse(id).expect("a palette");
    let settings = [
        light,
        light.with_slot(Appearance::Light, palette("catppuccin-latte")),
        dark,
        dark.with_slot(Appearance::Dark, palette("tokyo-night")),
    ];
    for (setting, contrast) in settings.into_iter().flat_map(|s| [(s, 0), (s, 50)]) {
        let theme = Theme::resolve_in(None, setting, contrast, gpui::WindowAppearance::Light);
        cx.update(|cx| crate::theme::install(theme, cx));
        for (to, on, off) in [(Direction::Left, &both[0], &both[1]), (Direction::Right, &both[1], &both[0])] {
            chord(cx, h, PaneCommand::Focus(to));
            let what = format!("{setting:?} at {contrast}%, {on} focused");
            assert_eq!(lined(cx, h, &both), [on.as_str()], "{what}");
            let (bar, line) = (header(cx, h, on), part(cx, h, "line", on).unwrap());
            assert_eq!((line.size.height, line.bottom()), (px(1.0), bar.bottom()), "{what}");
            let coats = update(cx, h, |_, window, _| painted::coats(window, line.center()));
            let top = *coats.last().expect("painted");
            let unselected = painted_in(cx, h, if off == "main" { "pane-main".into() } else { off.clone() });
            assert!(top.a >= 1.0 && painted::same(top, unselected), "{what}: {top:?}, not {unselected:?}");
            assert!(!painted::same(top, theme.canvas), "{what}: it shows on the highlight");
        }
    }
}

/// The shell's header: 16 in, the icon, 8, the name; and a page's name at
/// the same height beside it.
#[gpui::test]
fn names_line_up_and_a_page_is_named_as_in_the_sidebar(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = steady(cx);
    go(cx, h, &Page::Changelog);
    let shell = shell_pane(cx, h);
    let [main, side] = regions(&shell);
    for region in [&main, &side] {
        let (bar, name) = (header(cx, h, region), part(cx, h, "name", region).expect("a name"));
        assert_eq!(name.left() - bar.left(), px(16.0 + 20.0 + 8.0), "{region}");
        assert_eq!(name.center().y, bar.center().y, "{region}");
    }
}

/// The icon in the header of `region`: a page's or a program's, or the mark of
/// the runner an agent's pane is on.
fn icon(cx: &mut TestAppContext, h: Win, region: &str) -> Option<&'static str> {
    draw(cx, h);
    let named = ["robot", "command-line", "claude", "codex", "opencode", "antigravity", "pi"];
    let mut there = named.into_iter().filter(|name| part(cx, h, "icon", &format!("{region}-{name}")).is_some());
    let one = there.next();
    assert_eq!(there.next(), None, "{region} has one icon");
    one
}

/// Panes side by side each have the mark of the runner their own session is
/// on, in the slot every header's icon has, and what the session runs decides
/// it, not what was asked for.
#[gpui::test]
fn an_agents_pane_has_its_own_runners_mark(cx: &mut TestAppContext) {
    use shelbi_app::panes::RunnerKey;
    let (_f, h, state, _s) = steady(cx);
    go(cx, h, &Page::Changelog);
    let developer = LaunchKind::Agent("developer".into());
    let codex = LaunchKind::Runner(RunnerKey::Cli(RunnerKind::Codex));
    let aider = LaunchKind::Runner(RunnerKey::Generic("aider".into()));
    state.runs(&developer, Some(RunnerKind::Claude));
    let left = split_with(cx, h, PaneCommand::SplitRight, developer.clone());
    // A wrapper around Codex: its session can't be told by name, but Codex is
    // what was asked for.
    let right = split_with(cx, h, PaneCommand::SplitDown, codex.clone());
    let custom = split_with(cx, h, PaneCommand::SplitDown, aider);
    let of = |id: &PaneId| format!("pane-{id}");
    assert_eq!(icon(cx, h, &of(&left)), Some("claude"));
    assert_eq!(icon(cx, h, &of(&right)), Some("codex"));
    assert_eq!(icon(cx, h, &of(&custom)), Some("robot"), "one Shelbi doesn't know");
    for (id, name) in [(&left, "claude"), (&right, "codex"), (&custom, "robot")] {
        let region = of(id);
        let (bar, slot) = (header(cx, h, &region), part(cx, h, "icon", &format!("{region}-{name}")).unwrap());
        assert_eq!((slot.left() - bar.left(), slot.size), (px(16.0), size(px(20.0), px(20.0))), "{name}");
        assert_eq!(slot.center().y, bar.center().y, "{name}");
        let title = part(cx, h, "name", &region).expect("its name");
        assert_eq!(title.left() - slot.right(), px(8.0), "{name}: its name after it");
        assert!(part(cx, h, "more", &region).is_some(), "{name}: its menu");
    }

    // Relaunched, the agent is on another runner now: so is its mark. Until
    // the new session says so, the pane has the icon any agent has.
    age(cx, h, &left);
    state.exit(&left, Some(1), None);
    cx.run_until_parked();
    assert_eq!(icon(cx, h, &of(&left)), Some("claude"), "the ended pane is still that session's");
    state.runs(&developer, Some(RunnerKind::Codex));
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_relaunch(&at, &left, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(icon(cx, h, &of(&left)), Some("codex"));
}

/// A split pane keeps its header while it is choosing, and after its program
/// ended.
#[gpui::test]
fn a_choosing_and_an_ended_pane_keep_the_header(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    chord(cx, h, PaneCommand::SplitRight);
    let id = focused(cx, h);
    let region = format!("pane-{id}");
    let at = header(cx, h, &region);
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    draw(cx, h);
    assert_eq!(header(cx, h, &region), at);
    age(cx, h, &id);
    state.exit(&id, Some(3), None);
    cx.run_until_parked();
    draw(cx, h);
    assert!(card(cx, h, &id).is_some(), "it ended");
    assert_eq!(header(cx, h, &region), at);
}

/// The ⋮ by the mouse: its rows, and its commands act on its own pane, which
/// takes the focus.
#[gpui::test]
fn the_menu_acts_on_the_pane_it_was_opened_from(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    go(cx, h, &Page::Changelog);
    // Never split: nothing to zoom, equalize or close.
    open_menu(cx, h, "main");
    let (spot, rows) = menu(cx, h).expect("open");
    assert_eq!(spot.id, None);
    assert_eq!(rows, labels(&[Some("Split Right"), Some("Split Down")]));
    keys(cx, h, "escape");
    assert!(menu(cx, h).is_none());

    let shell = shell_pane(cx, h);
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    let region = format!("pane-{shell}");
    open_menu(cx, h, &region);
    assert_eq!(focused(cx, h), shell, "its pane takes the focus");
    let all = ["Split Right", "Split Down", "Zoom Pane", "Equalize Panes", "Close Pane"];
    assert_eq!(menu(cx, h).unwrap().1, labels(&all.map(Some)));
    click_in(cx, h, "pane-menu-zoom");
    cx.run_until_parked();
    draw(cx, h);
    assert!(menu(cx, h).is_none(), "a choice closes it");
    assert_eq!(layout(cx, h).zoomed(), Some(&shell));

    // Zoomed: the chip stands left of the ⋮, over neither it nor the name.
    let chip = bounds_in(cx, h, "pane-zoom-chip").expect("the chip");
    let (name, more) = (part(cx, h, "name", &region).unwrap(), part(cx, h, "more", &region).unwrap());
    assert!(name.right() <= chip.left() && chip.right() + px(8.0) <= more.left(), "{name:?} {chip:?} {more:?}");
    assert_eq!(chip.center().y, more.center().y);
    open_menu(cx, h, &region);
    assert_eq!(menu(cx, h).unwrap().1[2].as_deref(), Some("Unzoom Pane"));
    click_in(cx, h, "pane-menu-zoom");
    cx.run_until_parked();
    draw(cx, h);
    assert!(layout(cx, h).zoomed().is_none());

    // The main pane's, from the shell's focus: it isn't closed.
    open_menu(cx, h, "main");
    assert_eq!(focused(cx, h), main_id(cx, h));
    assert!(!menu(cx, h).unwrap().1.contains(&Some("Close Pane".into())));
    keys(cx, h, "escape");

    // The shell's Close closes the shell.
    open_menu(cx, h, &region);
    click_in(cx, h, "pane-menu-close");
    cx.run_until_parked();
    draw(cx, h);
    if layout(cx, h).len() > 1 {
        chord(cx, h, PaneCommand::Close);
    }
    assert_eq!(layout(cx, h).len(), 1);
    assert_eq!(state.ended(), [shell]);
}

/// The ⋮ by the keyboard, from a terminal: the menu takes the keys, the
/// program none, and the terminal has them again after it.
#[gpui::test]
fn the_menu_opens_and_runs_from_the_keyboard(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    let shell = shell_pane(cx, h);
    assert!(pane_has_keys(cx, h, &shell));
    let sent = || *state.inputs.lock().unwrap();
    let before = sent();
    press_menu_key(cx, h);
    assert_eq!(menu(cx, h).expect("open").0.id.as_ref(), Some(&shell));
    keys(cx, h, "x");
    keys(cx, h, "escape");
    assert!(menu(cx, h).is_none() && pane_has_keys(cx, h, &shell));
    press_menu_key(cx, h);
    press_menu_key(cx, h);
    assert!(menu(cx, h).is_none(), "the key closes it too");

    // Its first row is lit; down twice is Zoom.
    press_menu_key(cx, h);
    keys(cx, h, "down down enter");
    draw(cx, h);
    assert!(menu(cx, h).is_none());
    assert_eq!(layout(cx, h).zoomed(), Some(&shell));
    assert_eq!(sent(), before, "the program got none of it");

    // Another page shows: the menu goes.
    press_menu_key(cx, h);
    assert!(menu(cx, h).is_some());
    go(cx, h, &Page::Changelog);
    draw(cx, h);
    assert!(menu(cx, h).is_none());
}

/// A press on a header's empty area focuses its pane.
#[gpui::test]
fn a_press_on_the_header_focuses_its_pane(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = steady(cx);
    go(cx, h, &Page::Changelog);
    let shell = shell_pane(cx, h);
    let main = main_id(cx, h);
    for (region, id) in [("main".to_string(), main), (format!("pane-{shell}"), shell.clone())] {
        let bar = header(cx, h, &region);
        // Its middle, clear of the name and what stands at the right.
        vcx(cx, h).simulate_click(point(bar.left() + bar.size.width * 0.45, bar.bottom() - px(4.0)), Modifiers::none());
        cx.run_until_parked();
        draw(cx, h);
        assert_eq!(focused(cx, h), id, "{region}");
        assert_eq!(pane_has_keys(cx, h, &shell), id == shell, "{region}");
        assert_eq!(lined(cx, h, std::slice::from_ref(&region)), [region.as_str()]);
    }
}

/// The terminal starts under the header: its rows are what is left, and a
/// drag over its first line selects that line.
#[gpui::test]
fn the_terminal_lines_up_under_the_header(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    let shell = shell_pane(cx, h);
    // The session takes the size it was sent, as a real one does.
    let sent = state.resizes.lock().unwrap().iter().rev().find(|(id, _)| *id == shell).map(|(_, s)| *s).unwrap();
    state.stream(&shell).unbounded_send(SessionEvent::Resized { seq: 0, cols: sent.cols, rows: sent.rows }).unwrap();
    state.output(&shell, "first line\r\nsecond line");
    cx.run_until_parked();
    draw(cx, h);
    lines_up(cx, h, &shell);
    let pane = read(cx, h, |w, cx| w.shown_panes().unwrap().sessions[&shell].view.read(cx).pane().unwrap().clone());
    let (grid, _, line, _) = pane.read_with(cx, |p, _| p.last_frame()).unwrap();
    assert_eq!(sent.rows, (grid.size.height / line).floor() as u16, "what the program was told");

    let shown = pane.read_with(cx, |p, _| p.shown_rows());
    assert_eq!(shown[0].trim_end(), "first line");
    let row = grid.top() + line * 0.5;
    let mut v = vcx(cx, h);
    v.simulate_mouse_down(point(grid.left() + px(1.0), row), MouseButton::Left, Modifiers::none());
    v.simulate_mouse_move(point(grid.left() + px(300.0), row), MouseButton::Left, Modifiers::none());
    v.simulate_mouse_up(point(grid.left() + px(300.0), row), MouseButton::Left, Modifiers::none());
    draw(cx, h);
    // A finished drag copies what it went over.
    let text = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(text.as_deref().map(str::trim_end), Some("first line"));
}

/// At the smallest a pane goes, the Issues header still has its ⋮, its
/// filters and its buttons, side by side inside it.
#[gpui::test]
fn the_smallest_issues_pane_keeps_its_controls(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = steady(cx);
    go(cx, h, &Page::Issues);
    let shell = shell_pane(cx, h);
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    for _ in 0..60 {
        chord(cx, h, PaneCommand::Resize(Direction::Left));
    }
    let bar = header(cx, h, "main");
    let min = read(cx, h, |w, _| w.shown_panes().unwrap().metrics.min_main.w);
    assert!(bar.size.width < px(min + 20.0), "as small as it goes: {bar:?}, {min}");
    let more = part(cx, h, "more", "main").unwrap();
    assert_eq!(bar.right() - more.right(), px(10.0));
    assert_eq!(more.size.width, px(32.0));
    let row: Vec<_> = ["workflow-chip", "workspace-chip", "board-search", "new-issue"]
        .into_iter()
        .map(|s| (s, bounds_in(cx, h, s).unwrap_or_else(|| panic!("{s} is drawn"))))
        .collect();
    for ((a, left), (b, right)) in row.iter().zip(&row[1..]) {
        assert!(left.right() <= right.left(), "{a} runs into {b}: {left:?} {right:?}");
    }
    let last = row.last().unwrap().1;
    assert!(last.right() <= more.left(), "{last:?} under the ⋮ {more:?}");
    assert!(drawn(cx, h, format!("pane-more-pane-{shell}")));
}
