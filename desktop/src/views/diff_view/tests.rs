//! The view through its real paths: keys down the focus path, clicks on what's
//! drawn, the session's worker threads (over a patch in memory).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use gpui::{Modifiers, TestAppContext, VisualTestContext, WindowAppearance};
use shelbi_app::diff::{HunkFilter, ImageMode, NoticeKind, TargetKind, ThreadPart, ViewMode};
use shelbi_app::theme::ThemePreference;

use super::canned::{Opened, SAMPLE_PATCH};
use super::*;

struct Host {
    view: gpui::Entity<DiffView>,
}

impl Render for Host {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().flex().child(self.view.clone())
    }
}

struct Harness {
    view: gpui::Entity<DiffView>,
    cx: VisualTestContext,
    opened: Opened,
}

fn target() -> DiffTarget {
    DiffTarget { project: "demo".into(), workspace: "review-1".into(), kind: TargetKind::Review, task: Some("t".into()) }
}

fn open_with(cx: &mut TestAppContext, patch: &str, place: FilePlace) -> Harness {
    open_deps(cx, place, |opened| DiffDeps::canned(patch, opened))
}

fn open_deps(cx: &mut TestAppContext, place: FilePlace, deps: impl FnOnce(Opened) -> DiffDeps) -> Harness {
    cx.update(|cx| {
        cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
        gpui_kit::init(cx);
    });
    let opened: Opened = Arc::default();
    let deps = deps(opened.clone());
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            let view = cx.new(|cx| DiffView::new(target(), place.clone(), &deps, cx));
            cx.new(|_| Host { view })
        })
        .unwrap()
    });
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut vcx).unwrap().read_with(&vcx, |h, _| h.view.clone());
    vcx.update(|window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    let mut h = Harness { view, cx: vcx, opened };
    h.wait(|s| !s.loading());
    h.draw();
    h
}

fn open(cx: &mut TestAppContext) -> Harness {
    open_with(cx, SAMPLE_PATCH, FilePlace::Local("/wt".into()))
}

impl Harness {
    /// Let the worker threads land until `done`.
    fn wait(&mut self, done: impl Fn(&DiffState) -> bool) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            self.look();
            if self.view.read_with(&self.cx, |v, _| done(v.state())) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the worker threads didn't land");
    }

    /// What the workers finished, in.
    fn look(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|_, cx| self.view.update(cx, |v, cx| v.poll_now(cx)));
        self.cx.run_until_parked();
    }

    fn draw(&mut self) {
        self.look();
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
        self.draw();
    }

    fn drawn(&mut self, selector: &'static str) -> bool {
        self.draw();
        self.cx.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        self.draw();
        let at = self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).center();
        self.cx.simulate_click(at, Modifiers::none());
        self.cx.run_until_parked();
    }

    fn read<R>(&self, f: impl FnOnce(&DiffView) -> R) -> R {
        self.view.read_with(&self.cx, |v, _| f(v))
    }

    fn cursor(&self) -> usize {
        self.read(|v| v.state().cursor())
    }

    fn file(&self) -> Option<usize> {
        self.read(|v| v.state().current_file())
    }

    fn mode(&self) -> &'static str {
        self.read(|v| v.state().mode().label())
    }

    fn row_count(&self) -> usize {
        self.read(|v| v.state().table().len())
    }
}

#[gpui::test]
fn it_opens_on_the_first_file_with_its_files_listed(cx: &mut TestAppContext) {
    let mut h = open(cx);
    assert_eq!(h.read(|v| v.state().changeset().files.len()), 5);
    assert!(h.drawn("diff-file-list"));
    assert!(h.drawn("diff-body"));
    assert!(h.drawn("diff-status"));
    assert!(h.drawn("diff-file-4"), "every file has its row");
    assert_eq!(files_summary(5, 8, 7), "Files 5 · +8 −7");
    assert_eq!(h.read(|v| v.state().status()), "NORMAL · unified · all lines · 1/5 · ? help");
}

#[gpui::test]
fn nothing_to_show_says_so(cx: &mut TestAppContext) {
    let mut h = open_with(cx, "", FilePlace::Local("/wt".into()));
    assert!(h.drawn("diff-empty"));
    assert!(!h.drawn("diff-file-list"));
}

#[gpui::test]
fn the_movement_keys_reach_the_state(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("j");
    assert_eq!(h.cursor(), 1);
    h.keys("k");
    assert_eq!(h.cursor(), 0);
    // Counts, two-key bindings, shifted letters.
    h.keys("3 j");
    assert_eq!(h.cursor(), 3);
    h.keys("g g");
    assert_eq!(h.cursor(), 0);
    h.keys("shift-g");
    assert_eq!(h.cursor(), h.row_count() - 1);
    h.keys("g g");
    // Files.
    h.keys("l");
    assert_eq!(h.file(), Some(1));
    h.keys("h");
    assert_eq!(h.file(), Some(0));
    h.keys("ctrl-n");
    assert_eq!(h.file(), Some(1));
    h.keys("g g");
    // Pages, half pages.
    h.keys("ctrl-d");
    assert!(h.cursor() > 0);
    h.keys("ctrl-u");
    assert_eq!(h.cursor(), 0);
    h.keys("space");
    assert!(h.cursor() > 0);
    h.keys("b");
    assert_eq!(h.cursor(), 0);
    h.keys("ctrl-f");
    assert!(h.cursor() > 0);
    h.keys("pageup");
    assert_eq!(h.cursor(), 0);
    // Changes, and empty lines.
    h.keys("] h");
    let first_change = h.cursor();
    assert!(first_change > 0);
    h.keys("] h");
    assert!(h.cursor() > first_change);
    h.keys("[ h");
    assert_eq!(h.cursor(), first_change);
    h.keys("g g");
    h.keys("}");
    assert!(h.cursor() > 0, "the blank context line");
    h.keys("{");
    assert!(h.cursor() > 0, "none above it: it stays put");
}

#[gpui::test]
fn the_view_centers_on_the_cursor_and_the_cursor_on_the_view(cx: &mut TestAppContext) {
    let mut h = open_with(cx, &long_patch(), FilePlace::Local("/wt".into()));
    h.keys("1 0 0 j");
    assert_eq!(h.cursor(), 100);
    h.keys("z z");
    let (top, height) = h.read(|v| (v.state().top(), v.state().visible_rows().len()));
    assert_eq!(top, 100 - height / 2);
    h.keys("g g");
    h.keys("shift-m");
    assert_eq!(h.cursor(), h.read(|v| v.state().visible_rows().len()) / 2);
}

#[gpui::test]
fn character_finds_move_along_the_line(cx: &mut TestAppContext) {
    let mut h = open(cx);
    // review.rs: `        self.task = Some(id);`
    h.keys("l");
    h.keys("] h");
    assert_eq!(h.read(|v| v.state().col()), 0);
    h.keys("f s");
    let first = h.read(|v| v.state().col());
    assert!(first > 0);
    h.keys(";");
    assert!(h.read(|v| v.state().col()) > first);
    h.keys("shift-f s");
    assert_eq!(h.read(|v| v.state().col()), first);
    h.keys("t =");
    assert!(h.read(|v| v.state().col()) > 0);
}

#[gpui::test]
fn the_view_keys_change_what_is_drawn(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let unified = h.row_count();
    h.keys("s");
    assert_eq!(h.read(|v| v.state().view()), ViewMode::Split);
    assert!(h.row_count() < unified, "edits pair up");
    h.keys("s");
    assert_eq!(h.read(|v| v.state().view()), ViewMode::Unified);
    h.keys("tab");
    assert_eq!(h.read(|v| v.state().filter()), HunkFilter::Additions);
    h.keys("tab");
    assert_eq!(h.read(|v| v.state().filter()), HunkFilter::Deletions);
    h.keys("shift-tab");
    assert_eq!(h.read(|v| v.state().filter()), HunkFilter::Additions);
    h.keys("shift-tab");
    assert_eq!(h.read(|v| v.state().filter()), HunkFilter::All);
    h.keys("shift-b");
    assert!(h.read(|v| v.state().blame_on()));
    h.wait(|s| {
        let path = &s.changeset().files[0].path;
        s.blame_for(path).is_some()
    });
    h.draw();
}

#[gpui::test]
fn folds_hide_and_show_rows(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let all = h.row_count();
    h.keys("] h");
    h.keys("z c");
    assert!(h.row_count() < all);
    h.keys("z o");
    assert_eq!(h.row_count(), all);
    h.keys("z a");
    assert!(h.row_count() < all);
    h.keys("z a");
    assert_eq!(h.row_count(), all);
    h.keys("z shift-c");
    assert!(h.row_count() < all);
    h.keys("z shift-o");
    assert_eq!(h.row_count(), all);
    h.keys("z shift-m");
    assert_eq!(h.row_count(), 5, "every file down to its header");
    h.keys("z shift-r");
    assert_eq!(h.row_count(), all);
}

#[gpui::test]
fn a_search_prompts_then_finds_across_files(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("/");
    assert_eq!(h.mode(), "SEARCH");
    assert!(h.drawn("diff-search-prompt"));
    // A capital reaches the query as typed: smart case.
    h.keys("g o n e");
    assert_eq!(h.read(|v| match v.state().mode() {
        Mode::Search { query } => query.clone(),
        _ => String::new(),
    }), "gone");
    h.keys("enter");
    assert_eq!(h.mode(), "NORMAL");
    assert_eq!(h.read(|v| v.state().match_count()), 1);
    assert_eq!(h.file(), Some(2), "the deleted file");
    h.keys("escape");
    assert_eq!(h.read(|v| v.state().match_count()), 0, "Esc lets go of the marks");
    h.keys("/");
    h.keys("s e l f enter");
    let many = h.read(|v| v.state().match_count());
    assert!(many > 1);
    assert_eq!(h.read(|v| v.state().current_match()), Some(1));
    h.keys("n");
    assert_eq!(h.read(|v| v.state().current_match()), Some(2));
    h.keys("shift-n");
    assert_eq!(h.read(|v| v.state().current_match()), Some(1));
}

#[gpui::test]
fn the_file_palette_jumps_and_goes_over_to_commands(cx: &mut TestAppContext) {
    let mut h = open(cx);
    // The diff's Ctrl-p, ahead of the window's palette.
    h.keys("ctrl-p");
    assert_eq!(h.mode(), "PALETTE");
    assert!(h.drawn("diff-palette"));
    h.keys("o l d");
    assert!(h.drawn("diff-palette-selected"));
    h.keys("enter");
    assert_eq!(h.mode(), "NORMAL");
    assert_eq!(h.file(), Some(2));

    h.keys("ctrl-p");
    h.keys(">");
    assert!(h.read(|v| matches!(v.state().mode(), Mode::Palette(p) if p.mode == shelbi_app::diff::palette::PaletteMode::Commands)));
    h.keys("backspace");
    assert!(h.read(|v| matches!(v.state().mode(), Mode::Palette(p) if p.mode == shelbi_app::diff::palette::PaletteMode::Files)));
    h.keys("escape");
    assert_eq!(h.mode(), "NORMAL");
}

#[gpui::test]
fn a_palette_row_clicks(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys(":");
    assert!(h.drawn("diff-palette"));
    // Unified or split is the first command.
    h.click("diff-palette-row-0");
    assert_eq!(h.mode(), "NORMAL");
    assert_eq!(h.read(|v| v.state().view()), ViewMode::Split);
}

#[gpui::test]
fn the_commit_dropdown_reads_one_commit(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.click("diff-commits-button");
    assert!(h.drawn("diff-commits-option-3"), "all, uncommitted, two commits");
    let (button, menu) = (h.bounds("diff-commits-button"), h.bounds("diff-commits-menu"));
    assert_eq!((menu.left(), menu.top()), (button.left(), button.bottom() + px(4.0)), "under its button");
    h.click("diff-commits-option-2");
    h.wait(|s| !s.loading() && s.scope_label() == "abc1234");
    assert_eq!(h.read(|v| v.state().changeset().scope.clone()), shelbi_app::diff::CommitScope::Commit("abc1234def".into()));
    // `c` opens the same menu, on the commit that shows.
    h.keys("c");
    assert!(h.drawn("diff-commits-menu"));
    assert_eq!(h.mode(), "NORMAL");
    h.keys("up enter");
    h.wait(|s| !s.loading() && s.scope_label() == "uncommitted");
    assert!(h.diff_has_keys());
}

impl Harness {
    fn against(&self) -> String {
        self.read(|v| v.state().changeset().against.clone())
    }

    /// The diff, and not a field in it, has the keyboard.
    fn diff_has_keys(&mut self) -> bool {
        let view = self.view.clone();
        self.cx.update(|window, cx| view.read(cx).contains_focus(window))
    }

    /// The base menu's rows: each one's label and what it says after it, then
    /// its note.
    fn base_rows(&mut self) -> (Vec<(String, String)>, Option<String>) {
        self.draw();
        self.view.read_with(&self.cx, |v, cx| {
            let select = v.menus.bases.select.read(cx);
            let options = select.shown_options(cx).into_iter();
            let detail = |d: Option<gpui::SharedString>| d.unwrap_or_default().to_string();
            (options.map(|o| (o.label.to_string(), detail(o.detail))).collect(), select.note_text())
        })
    }

    fn base_label(&mut self) -> String {
        self.draw();
        self.view.read_with(&self.cx, |v, cx| v.menus.bases.select.read(cx).label_text())
    }
}

fn row(label: &str, detail: &str) -> (String, String) {
    (label.to_string(), detail.to_string())
}

/// The view over `canned`, with `hold` over its branches and other bases.
fn open_canned(cx: &mut TestAppContext, canned: impl Fn() -> super::canned::Canned + 'static) -> Harness {
    open_deps(cx, FilePlace::Local("/wt".into()), |opened| DiffDeps::over(canned, opened))
}

#[gpui::test]
fn the_base_is_a_dropdown_with_one_arrow_and_nothing_after_it(cx: &mut TestAppContext) {
    use super::canned::DEFAULT_BASE;
    let mut h = open(cx);
    assert!(h.drawn("pane-header-main"));
    assert_eq!(h.base_label(), DEFAULT_BASE, "no arrow of its own in the label");
    assert!(h.drawn("diff-base-button-right"), "the header's own chevron");
    assert!(!h.drawn("diff-base-note"));

    h.click("diff-base-button");
    let (button, menu) = (h.bounds("diff-base-button"), h.bounds("diff-base-menu"));
    assert_eq!((menu.left(), menu.top()), (button.left(), button.bottom() + px(4.0)), "under its button");
    assert!(!h.drawn("diff-palette"));
    h.wait(|s| matches!(s.base().branches, Some(Ok(_))));
    assert_eq!(h.base_rows(), (vec![row(DEFAULT_BASE, "default"), row("main", "project base"), row("origin/main", "remote")], None));
    let marked = |h: &Harness| h.view.read_with(&h.cx, |v, cx| v.menus.bases.select.read(cx).selected_index());
    assert_eq!(marked(&h), Some(0), "the base on show is checked");

    h.click("diff-base-option-1");
    h.wait(|s| !s.loading() && s.changeset().against == "main");
    assert_eq!(h.base_label(), "main");
    assert!(!h.drawn("diff-base-menu"));
    assert!(!h.drawn("diff-base-note"), "nor beside another branch");
    assert!(h.diff_has_keys());

    // `g b` opens the same menu: the pick is checked, the default still named.
    h.keys("g b");
    assert_eq!(h.bounds("diff-base-menu").top(), h.bounds("diff-base-button").bottom() + px(4.0));
    assert_eq!(h.mode(), "NORMAL");
    h.wait(|s| matches!(s.base().branches, Some(Ok(_))));
    assert_eq!(h.base_rows().0[0], row(DEFAULT_BASE, "default"));
    assert_eq!(marked(&h), Some(1));
    // It opened on the branch that shows: the one above is the default.
    h.keys("up enter");
    h.wait(|s| !s.loading() && s.changeset().against == DEFAULT_BASE);
    assert!(h.read(|v| v.state().base_header().is_default));
}

#[gpui::test]
fn the_base_menu_searches_and_takes_a_ref_that_isnt_listed(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let cursor = h.cursor();
    h.keys("g b");
    h.wait(|s| matches!(s.base().branches, Some(Ok(_))));
    // Letters the diff has keys for go to the search.
    h.keys("m a i n");
    assert_eq!(h.cursor(), cursor);
    assert_eq!(h.base_rows().0, [row("main", "project base"), row("origin/main", "remote")], "`main` is listed: no row for it as typed");
    h.keys("~ 2");
    assert_eq!(h.base_rows().0, [row("Compare with “main~2”", "a branch, tag or commit")]);
    h.keys("enter");
    h.wait(|s| !s.loading() && s.changeset().against == "main~2");
    assert_eq!(h.base_label(), "main~2");
    assert!(h.diff_has_keys());
    h.keys("j");
    assert_eq!(h.cursor(), cursor + 1, "the diff's keys work again");

    // The typed ref stays findable, and checked.
    h.keys("g b");
    h.wait(|s| matches!(s.base().branches, Some(Ok(_))));
    assert_eq!(h.base_rows().0.last(), Some(&row("main~2", "")));
    // A commit or a tag no branch has the name of.
    h.keys("v 1 enter");
    h.wait(|s| !s.loading() && s.changeset().against == "v1");
}

#[gpui::test]
fn escape_or_a_click_elsewhere_closes_a_menu_and_the_diff_has_the_keys(cx: &mut TestAppContext) {
    let mut h = open(cx);
    for button in ["diff-base-button", "diff-commits-button"] {
        let menu = if button == "diff-base-button" { "diff-base-menu" } else { "diff-commits-menu" };
        h.click(button);
        assert!(h.drawn(menu));
        assert!(!h.diff_has_keys(), "the search has them");
        h.keys("escape");
        assert!(!h.drawn(menu));
        assert!(h.diff_has_keys());

        // The press only closes it: the row under it isn't clicked.
        h.click(button);
        assert!(h.drawn(menu));
        let cursor = h.cursor();
        let body = h.bounds("diff-body");
        h.cx.simulate_click(body.bottom_right() - gpui::point(px(20.0), px(20.0)), Modifiers::none());
        assert!(!h.drawn(menu));
        assert!(h.diff_has_keys());
        assert_eq!(h.cursor(), cursor);

        // A second click on the button closes it too.
        h.click(button);
        h.click(button);
        assert!(!h.drawn(menu));
        assert!(h.diff_has_keys());
    }
    assert_eq!(h.against(), super::canned::DEFAULT_BASE);
}

#[gpui::test]
fn the_base_menu_closes_when_the_keyboard_goes_elsewhere(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("g b");
    assert!(h.drawn("diff-base-menu"));
    let view = h.view.clone();
    let held = h.cx.update(|window, cx| view.read(cx).holds_focus(window, cx));
    assert!(held, "a host hiding the view knows to take the keyboard back");
    let elsewhere = h.cx.update(|window, cx| {
        let handle = cx.focus_handle();
        window.focus(&handle, cx);
        handle
    });
    assert!(!h.drawn("diff-base-menu"));
    assert!(h.cx.update(|window, _| elsewhere.is_focused(window)), "and it doesn't take the keyboard");
}

#[gpui::test]
fn a_base_menu_says_its_branches_are_coming_and_a_read_spins(cx: &mut TestAppContext) {
    use super::canned::{Canned, Hold, DEFAULT_BASE};
    let hold = Hold::default();
    let held = hold.clone();
    let mut h = open_canned(cx, move || Canned::new(SAMPLE_PATCH).holding_bases(held.clone()));
    let lock = hold.lock().unwrap();
    h.click("diff-base-button");
    let known = vec![row(DEFAULT_BASE, "default"), row("main", "project base")];
    assert_eq!(h.base_rows(), (known, Some("Listing branches…".to_string())));
    assert!(!h.drawn("diff-base-pending"));
    drop(lock);
    h.wait(|s| matches!(s.base().branches, Some(Ok(_))));
    assert_eq!((h.base_rows().0.len(), h.base_rows().1), (3, None), "they came in while it was open");

    let lock = hold.lock().unwrap();
    h.click("diff-base-option-1");
    assert_eq!(h.base_label(), "main", "the pick, while it's read");
    assert!(h.drawn("diff-base-pending"));
    assert!(!h.drawn("diff-base-note"));
    // Another can be picked meanwhile.
    h.keys("g b");
    assert!(h.drawn("diff-base-menu"));
    h.keys("escape");
    drop(lock);
    h.wait(|s| !s.loading() && s.changeset().against == "main");
    assert!(!h.drawn("diff-base-pending"));
}

#[gpui::test]
fn a_base_menu_says_why_its_branches_cant_be_listed(cx: &mut TestAppContext) {
    use super::canned::Canned;
    let mut h = open_canned(cx, || Canned::new(SAMPLE_PATCH).unlisted("the machine is offline, and it was a long way to go to find that out"));
    h.keys("g b");
    h.wait(|s| s.base().branches.is_some());
    let (rows, note) = h.base_rows();
    assert_eq!(rows.len(), 2, "the default and the project's base are still there");
    assert!(note.unwrap().starts_with("Couldn't list the branches: the machine is offline"));
}

#[gpui::test]
fn a_narrow_pane_shortens_the_base_and_keeps_its_arrow(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let wide = h.bounds("diff-base-button").size.width;
    h.cx.simulate_resize(gpui::size(px(240.0), px(500.0)));
    let (button, arrow) = (h.bounds("diff-base-button"), h.bounds("diff-base-button-right"));
    let header = h.bounds("pane-header-main");
    assert!(button.size.width < wide, "{button:?}");
    assert!(button.size.width >= px(44.0));
    assert!(arrow.right() <= button.right() && button.right() <= header.right(), "{arrow:?} in {button:?} in {header:?}");
    h.click("diff-base-button");
    assert!(h.bounds("diff-base-menu").left() >= px(8.0), "inside the window");
}

#[gpui::test]
fn a_base_that_isnt_there_keeps_the_diff_and_says_why(cx: &mut TestAppContext) {
    use super::canned::MISSING_BASE;
    let mut h = open(cx);
    let files = h.read(|v| v.state().changeset().files.len());
    let view = h.view.clone();
    h.cx.update(|_, cx| {
        view.update(cx, |v, cx| {
            let effects = v.session.state_mut().choose_base(MISSING_BASE);
            let effects = v.session.carry_out(effects);
            v.client_effects(effects, cx);
        })
    });
    h.wait(|s| s.base().failed.is_some());
    assert!(h.drawn("diff-base-error"));
    assert!(h.drawn("diff-file-0"), "the diff on show stays");
    assert_eq!(h.read(|v| v.state().changeset().files.len()), files);
    assert!(!h.drawn("diff-failed"));
}

#[gpui::test]
fn help_lists_the_live_bindings_and_any_key_closes_it(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("?");
    assert_eq!(h.mode(), "HELP");
    assert!(h.drawn("diff-help"));
    assert!(h.drawn("diff-help-CursorDown"));
    assert!(h.drawn("diff-help-SendToAgent"));
    h.keys("j");
    assert_eq!(h.mode(), "HELP", "j scrolls");
    h.keys("q");
    assert_eq!(h.mode(), "NORMAL");
    assert!(!h.drawn("diff-help"));
}

#[gpui::test]
fn the_file_list_clicks_and_holds_the_keyboard(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.click("diff-file-3");
    assert_eq!(h.file(), Some(3));
    assert!(h.read(DiffView::list_focus));
    h.keys("j");
    assert_eq!(h.file(), Some(4), "j steps through the files");
    h.keys("k");
    assert_eq!(h.file(), Some(3));
    // Space on the list marks it viewed.
    h.keys("space");
    assert!(h.read(|v| v.state().is_viewed(&v.state().changeset().files[3])));
    h.keys("space");
    assert!(!h.read(|v| v.state().is_viewed(&v.state().changeset().files[3])));
    // Enter goes back to the rows, where Space pages.
    h.keys("enter");
    assert!(!h.read(DiffView::list_focus));
    let before = h.cursor();
    h.keys("g g");
    h.keys("space");
    assert_ne!(h.cursor(), before);
}

#[gpui::test]
fn a_check_click_marks_the_file_without_moving(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.click("diff-file-check-1");
    assert_eq!(h.file(), Some(0), "the cursor stays");
    assert!(h.read(|v| v.state().is_viewed(&v.state().changeset().files[1])));
    h.click("diff-file-check-1");
    assert!(!h.read(|v| v.state().is_viewed(&v.state().changeset().files[1])));
}

#[gpui::test]
fn the_list_key_hides_it_and_opening_it_hands_it_the_keyboard(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("\\");
    assert!(!h.drawn("diff-file-list"));
    assert!(!h.read(DiffView::list_focus));
    h.keys("\\");
    assert!(h.drawn("diff-file-list"));
    assert!(h.read(DiffView::list_focus));
    h.keys("j");
    assert_eq!(h.file(), Some(1));
    h.keys("escape");
    assert!(!h.read(DiffView::list_focus));
    assert!(h.drawn("diff-file-list"), "Esc only gives back the keyboard");
}

/// One long added file: more rows than any window.
fn long_patch() -> String {
    let lines: String = (0..400).map(|i| format!("+let line_{i} = {i};\n")).collect();
    format!("diff --git a/long.rs b/long.rs\nnew file mode 100644\n--- /dev/null\n+++ b/long.rs\n@@ -0,0 +1,400 @@\n{lines}")
}

#[gpui::test]
fn a_click_places_the_cursor_and_the_wheel_scrolls(cx: &mut TestAppContext) {
    let mut h = open_with(cx, &long_patch(), FilePlace::Local("/wt".into()));
    h.draw();
    let geometry = h.read(|v| v.geometry);
    let row_h = geometry.row_h;
    assert!(row_h > px(0.0));
    let at = gpui::point(geometry.bounds.origin.x + px(200.0), geometry.bounds.origin.y + row_h * 3.5);
    h.cx.simulate_click(at, Modifiers::none());
    h.cx.run_until_parked();
    assert_eq!(h.cursor(), 3);
    assert!(h.read(|v| v.state().table().len() > v.state().visible_rows().len()), "the rows overflow");

    h.cx.simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), -(row_h * 2.0))),
        ..Default::default()
    });
    h.cx.run_until_parked();
    assert_eq!(h.read(|v| v.state().top()), 2);
    assert_eq!(h.cursor(), 3, "still in view, so it stays");
    // A sideways stroke is the long lines', not the rows'.
    h.cx.simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(-40.0), px(-1.0))),
        ..Default::default()
    });
    h.cx.run_until_parked();
    assert_eq!(h.read(|v| v.state().top()), 2);
}

#[gpui::test]
fn a_chevron_click_folds_the_header(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.draw();
    let geometry = h.read(|v| v.geometry);
    let all = h.row_count();
    let at = gpui::point(geometry.bounds.origin.x + px(4.0), geometry.bounds.origin.y + geometry.row_h * 1.5);
    h.cx.simulate_click(at, Modifiers::none());
    h.cx.run_until_parked();
    assert!(h.row_count() < all, "the hunk's header folded it");
}

#[gpui::test]
fn ctrl_g_opens_the_file_at_the_line(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("l");
    h.keys("] h");
    h.keys("ctrl-g");
    let opened = h.opened.lock().unwrap().clone();
    let want = std::path::Path::new("/wt").join("crates/shelbi-app/src/review.rs");
    assert_eq!(opened, [(want.display().to_string(), Some(122))]);
    assert!(h.read(|v| v.state().flash().is_some_and(|f| f.starts_with("Opened"))));
}

#[gpui::test]
fn a_file_elsewhere_says_why_it_cant_open(cx: &mut TestAppContext) {
    let mut h = open_with(cx, SAMPLE_PATCH, FilePlace::Elsewhere("It's on gpu".into()));
    h.keys("] h");
    h.keys("ctrl-g");
    assert!(h.opened.lock().unwrap().is_empty());
    assert_eq!(h.read(|v| v.state().flash().map(str::to_string)), Some("It's on gpu".to_string()));
}

#[gpui::test]
fn visual_lines_yank_to_the_clipboard(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("l");
    h.keys("] h");
    h.keys("v");
    assert_eq!(h.mode(), "VISUAL");
    h.keys("j");
    h.keys("y");
    assert_eq!(h.mode(), "NORMAL");
    let clip = h.cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert_eq!(clip, "        self.task = Some(id);\n        let fresh = self.running.insert(id.to_string());");
}

/// The patch's changed icon is read in the background, and its answer lays the
/// rows out again. This one lands after `v` every time.
#[gpui::test]
fn a_selection_survives_an_image_read_that_finishes_after_it(cx: &mut TestAppContext) {
    let hold = super::canned::Hold::default();
    let reads = hold.clone();
    let held = hold.lock().unwrap();
    let mut h = open_deps(cx, FilePlace::Local("/wt".into()), move |opened| {
        DiffDeps::over(move || super::canned::Canned::new(SAMPLE_PATCH).holding_images(reads.clone()), opened)
    });
    let icon = |s: &DiffState| {
        s.table().rows.iter().find_map(|r| match *r {
            Row::Notice { file, kind: kind @ NoticeKind::Binary } => Some(s.notice_text(file, kind)),
            _ => None,
        })
    };
    h.keys("l");
    h.keys("] h");
    h.keys("v");
    let asked = h.read(|v| icon(v.state())).unwrap();
    assert!(asked.contains("loading the preview"), "{asked}");
    drop(held);
    h.wait(|s| icon(s).is_some_and(|text| !text.contains("loading the preview")));
    assert_eq!(h.mode(), "VISUAL");
    h.keys("j");
    h.keys("y");
    let clip = h.cx.read_from_clipboard().and_then(|c| c.text()).unwrap();
    assert_eq!(clip, "        self.task = Some(id);\n        let fresh = self.running.insert(id.to_string());");
}

#[gpui::test]
fn a_comment_opens_its_editor_and_lands_on_its_line(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("] h");
    let rows = h.row_count();
    h.keys("enter");
    assert_eq!(h.mode(), "COMMENT");
    assert!(h.drawn("diff-draft"));
    h.keys("n i c e");
    h.keys("enter");
    assert_eq!(h.mode(), "NORMAL");
    assert!(!h.drawn("diff-draft"));
    assert_eq!(h.row_count(), rows + 1, "the thread's row");
    assert_eq!(h.read(|v| v.state().comments()[0].body.clone()), "nice");
    assert_eq!(h.read(|v| v.state().comments()[0].author.name.clone()), "jlong");
    // Its keys, on the thread's row.
    h.keys("r");
    assert_eq!(h.mode(), "COMMENT");
    h.keys("o k enter");
    h.keys("g g");
    h.keys("] c");
    assert!(h.read(|v| matches!(v.state().table().rows[v.state().cursor()], Row::Thread { .. })));
    h.keys("shift-y");
    assert!(h.cx.read_from_clipboard().and_then(|c| c.text()).unwrap().contains("nice"));
    h.keys("d");
    assert!(h.read(|v| v.state().comments().is_empty()));
}

#[gpui::test]
fn a_click_off_the_palette_closes_it_and_one_on_it_doesnt(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("ctrl-p");
    h.click("diff-palette-query");
    assert_eq!(h.mode(), "PALETTE");
    h.draw();
    let overlay = h.cx.debug_bounds("diff-overlay").unwrap();
    let below = gpui::point(overlay.center().x, overlay.bottom() - px(4.0));
    h.cx.simulate_click(below, Modifiers::none());
    h.cx.run_until_parked();
    assert_eq!(h.mode(), "NORMAL");
}

#[gpui::test]
fn esc_with_nothing_held_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let mut h = open(cx);
    let released = Rc::new(std::cell::Cell::new(0));
    let sink = released.clone();
    h.cx.update(|_, cx| {
        cx.subscribe(&h.view, move |_, ev: &DiffViewEvent, _| {
            if *ev == DiffViewEvent::ReleaseFocus {
                sink.set(sink.get() + 1);
            }
        })
        .detach();
    });
    h.keys("v");
    h.keys("escape");
    assert_eq!(released.get(), 0, "it let go of the selection");
    h.keys("3");
    h.keys("escape");
    assert_eq!(released.get(), 0, "it let go of the count");
    h.keys("escape");
    assert_eq!(released.get(), 1);
}

#[gpui::test]
fn the_window_keeps_what_the_diff_has_no_use_for(cx: &mut TestAppContext) {
    let h = open(cx);
    let wants = |h: &Harness, spec: &str| {
        let chord = KeyChord::parse(spec).unwrap();
        h.cx.read(|cx| h.view.read(cx).wants_key(chord, cx))
    };
    assert!(wants(&h, "ctrl-p"), "the file palette");
    assert!(wants(&h, "?"), "help");
    assert!(wants(&h, "j"));
    assert!(wants(&h, "g"), "starts a two-key binding");
    assert!(!wants(&h, "ctrl-space"), "the window's palette");
    let platform = |spec: &str| crate::keys::app_chord(spec).canonical();
    assert!(!wants(&h, &platform("super-k")), "the window's palette");
    assert!(!wants(&h, &platform("super-1")), "a tab's chord");
    assert!(!wants(&h, "ctrl-1"), "the sidebar's row chord");
    assert!(!wants(&h, "ctrl-h"), "the focus move");
    assert!(!wants(&h, "esc"), "nothing held to let go of");
}

// ---- Sending and reverting -------------------------------------------------

fn open_kind(cx: &mut TestAppContext, kind: TargetKind) -> (Harness, Arc<Mutex<Vec<DiffViewEvent>>>) {
    cx.update(|cx| {
        cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
        gpui_kit::init(cx);
    });
    let opened: Opened = Arc::default();
    let deps = DiffDeps::canned(SAMPLE_PATCH, opened.clone());
    let events: Arc<Mutex<Vec<DiffViewEvent>>> = Arc::default();
    let heard = events.clone();
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            let target = DiffTarget { kind, ..target() };
            let view = cx.new(|cx| DiffView::new(target, FilePlace::Local("/wt".into()), &deps, cx));
            cx.subscribe(&view, move |_, ev: &DiffViewEvent, _| heard.lock().unwrap().push(ev.clone())).detach();
            cx.new(|_| Host { view })
        })
        .unwrap()
    });
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut vcx).unwrap().read_with(&vcx, |h, _| h.view.clone());
    vcx.update(|window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    let mut h = Harness { view, cx: vcx, opened };
    h.wait(|s| !s.loading());
    h.draw();
    (h, events)
}

/// A comment on the first changed line, through the keys.
fn comment_on_a_line(h: &mut Harness) {
    h.keys("j j j");
    h.keys("enter");
    assert_eq!(h.mode(), "COMMENT");
    h.keys("w h y enter");
    h.wait(|s| s.comments().len() == 1);
}

#[gpui::test]
fn gy_in_a_workspace_delivers_and_marks_them_sent(cx: &mut TestAppContext) {
    let (mut h, events) = open_kind(cx, TargetKind::Workspace);
    comment_on_a_line(&mut h);
    h.keys("g shift-y");
    h.wait(|s| s.comments()[0].sent);
    assert_eq!(h.read(|v| v.state().flash().map(str::to_string)).as_deref(), Some("Sent 1 comment to the agent"));
    assert!(!events.lock().unwrap().iter().any(|e| matches!(e, DiffViewEvent::Reject(_))));
}

#[gpui::test]
fn gy_in_a_review_asks_its_host_for_reject(cx: &mut TestAppContext) {
    let (mut h, events) = open_kind(cx, TargetKind::Review);
    comment_on_a_line(&mut h);
    h.keys("g shift-y");
    let asked = events.lock().unwrap().iter().find_map(|e| match e {
        DiffViewEvent::Reject(reason) => Some(reason.clone()),
        _ => None,
    });
    assert!(asked.expect("a reject").contains("jlong: why"));
    assert!(!h.read(|v| v.state().comments()[0].sent), "not until the reject lands");
    // `gA` is the Reviewer's.
    h.keys("g shift-a");
    h.wait(|s| s.comments()[0].sent);
    assert_eq!(h.read(|v| v.state().flash().map(str::to_string)).as_deref(), Some("Sent 1 comment to the Reviewer"));
}

#[gpui::test]
fn revert_asks_on_the_status_line_and_a_review_has_none(cx: &mut TestAppContext) {
    let (mut h, _) = open_kind(cx, TargetKind::Workspace);
    h.keys("j j g shift-r");
    h.wait(|s| matches!(s.mode(), Mode::Confirm(_)));
    assert!(h.drawn("diff-revert-confirm"));
    h.keys("n");
    assert_eq!(h.mode(), "NORMAL");
    assert!(!h.drawn("diff-revert-confirm"));
    h.keys("g shift-r");
    h.wait(|s| matches!(s.mode(), Mode::Confirm(_)));
    h.keys("y");
    h.wait(|s| s.flash().is_some_and(|f| f.starts_with("Undid")));

    let (mut review, _) = open_kind(cx, TargetKind::Review);
    review.keys("j j g shift-r");
    assert_eq!(review.mode(), "NORMAL");
    assert!(review.read(|v| v.state().flash().unwrap_or("").contains("checkout of the branch")));
    review.keys("?");
    assert!(!review.drawn("diff-help-RevertFile"), "a review doesn't list it");
    assert!(review.drawn("diff-help-SendToReviewer"));
}

// ---- The pull request ------------------------------------------------------

fn open_pr(cx: &mut TestAppContext, pr: Result<shelbi_app::diff::pr::PrDetails, String>) -> Harness {
    cx.update(|cx| {
        cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
        gpui_kit::init(cx);
    });
    let opened: Opened = Arc::default();
    let deps = DiffDeps::canned_with(SAMPLE_PATCH, Some(pr), Arc::default(), opened.clone());
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            let view = cx.new(|cx| DiffView::new(target(), FilePlace::Local("/wt".into()), &deps, cx));
            cx.new(|_| Host { view })
        })
        .unwrap()
    });
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut vcx).unwrap().read_with(&vcx, |h, _| h.view.clone());
    vcx.update(|window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    let mut h = Harness { view, cx: vcx, opened };
    h.wait(|s| !s.loading() && (s.pr().details.is_some() || s.pr().why.is_some()));
    h.draw();
    h
}

fn pr_text(h: &Harness, part: shelbi_app::diff::PrPart) -> String {
    h.read(|v| v.state().pr_row(part).iter().map(|s| s.text.clone()).collect())
}

fn to_thread(h: &mut Harness) {
    let row = h
        .read(|v| v.state().table().rows.iter().position(|r| matches!(r, Row::Thread { .. })))
        .expect("a thread's row");
    h.cx.update(|_, cx| h.view.update(cx, |v, cx| {
        v.session.state_mut().click_row(row);
        cx.notify();
    }));
    h.draw();
}

#[gpui::test]
fn the_block_and_the_thread_are_rows_of_the_diff(cx: &mut TestAppContext) {
    use shelbi_app::diff::PrPart;
    let mut h = open_pr(cx, Ok(super::canned::sample_pr()));
    let rows = h.read(|v| v.state().table().rows.clone());
    assert_eq!(rows[0], Row::Pr { part: PrPart::Title });
    assert_eq!(h.cursor(), 0, "the block is what a new view opens on");
    assert_eq!(
        pr_text(&h, PrPart::Title),
        "▾ #2155 Record a task's PR  jlong · jlong/task-pr-metadata → main"
    );
    assert_eq!(
        pr_text(&h, PrPart::Status),
        "✓ approved by alice · ✗ changes requested by bob · checks ✓1 ✗1 ●1 (lint) · 1 thread open"
    );
    let head = rows.iter().position(|r| matches!(r, Row::Thread { part: ThreadPart::Head, .. })).unwrap();
    let Row::Line { file, hunk, line } = rows[head - 1] else { panic!("{:?}", rows[head - 1]) };
    assert!(h.read(|v| v.state().line(file, hunk, line).unwrap().text.contains("self.running.insert")));
    let Row::Thread { thread, .. } = rows[head] else { panic!() };
    assert_eq!(h.read(|v| v.state().thread_tag(thread).unwrap().0), "[unresolved]");
    // Painting them is the custom element's: it has to get through a frame.
    h.keys("shift-g");
    assert!(h.drawn("diff-body"));
}

#[gpui::test]
fn o_and_the_chevron_fold_the_block(cx: &mut TestAppContext) {
    use shelbi_app::diff::PrPart;
    let mut h = open_pr(cx, Ok(super::canned::sample_pr()));
    h.keys("o");
    assert!(h.read(|v| v.state().pr().folded));
    assert!(matches!(h.read(|v| v.state().table().rows[2]), Row::File { .. }));
    h.keys("o");
    assert_eq!(h.read(|v| v.state().table().rows[2]), Row::Pr { part: PrPart::Gap });
    let body = h.cx.debug_bounds("diff-body").expect("the body").origin;
    h.cx.simulate_click(body + gpui::point(gpui::px(4.0), gpui::px(4.0)), Modifiers::none());
    h.cx.run_until_parked();
    assert!(h.read(|v| v.state().pr().folded), "the chevron");
}

#[gpui::test]
fn i_shows_the_panel_and_esc_closes_it(cx: &mut TestAppContext) {
    let mut h = open_pr(cx, Ok(super::canned::sample_pr()));
    h.keys("i");
    assert_eq!(h.mode(), "PR INFO");
    assert!(h.drawn("diff-pr-info"));
    assert!(h.drawn("diff-pr-info-row-0"));
    h.keys("j");
    h.keys("escape");
    assert_eq!(h.mode(), "NORMAL");
    assert!(!h.drawn("diff-pr-info"));
}

#[gpui::test]
fn x_goes_to_github_and_says_what_came_back(cx: &mut TestAppContext) {
    let mut h = open_pr(cx, Ok(super::canned::sample_pr()));
    to_thread(&mut h);
    h.keys("x");
    h.wait(|s| s.flash() == Some("Done on GitHub"));
}

#[gpui::test]
fn enter_replies_and_the_editor_says_where_it_goes(cx: &mut TestAppContext) {
    let mut h = open_pr(cx, Ok(super::canned::sample_pr()));
    to_thread(&mut h);
    h.keys("enter");
    assert_eq!(h.mode(), "COMMENT");
    assert!(h.drawn("diff-draft"));
    h.keys("h i enter");
    assert_eq!(h.mode(), "NORMAL");
    h.wait(|s| s.flash() == Some("Done on GitHub"));
}

#[gpui::test]
fn r_and_c_write_through_gh_with_the_verdict_tab_picks(cx: &mut TestAppContext) {
    use shelbi_app::diff::draft::DraftTarget;
    use shelbi_app::diff::ReviewEvent;
    let mut h = open_pr(cx, Ok(super::canned::sample_pr()));
    h.keys("shift-c");
    assert!(h.read(|v| v.state().comment_on_github()));
    h.keys("shift-r");
    assert_eq!(h.mode(), "COMMENT");
    h.keys("tab");
    let picked = h.read(|v| match v.state().mode() {
        Mode::Comment(draft) => draft.target.clone(),
        other => panic!("{other:?}"),
    });
    assert_eq!(picked, DraftTarget::Review { event: ReviewEvent::Approve });
    assert!(h.drawn("diff-draft"));
    h.keys("enter");
    h.wait(|s| s.flash() == Some("Done on GitHub"));
}

#[gpui::test]
fn github_silent_the_diff_still_opens_and_the_block_says_why(cx: &mut TestAppContext) {
    use shelbi_app::diff::PrPart;
    let mut h = open_pr(cx, Err("Can't reach GitHub".to_string()));
    assert_eq!(h.read(|v| v.state().changeset().files.len()), 5);
    assert_eq!(pr_text(&h, PrPart::Status), "PR details aren't here: Can't reach GitHub");
    assert!(h.drawn("diff-body"));
    h.keys("shift-r");
    assert_eq!(h.mode(), "NORMAL");
    assert_eq!(
        h.read(|v| v.state().flash().map(str::to_string)).as_deref(),
        Some("The pull request isn't here: Can't reach GitHub")
    );
}

#[gpui::test]
fn the_help_lists_the_pull_request_keys(cx: &mut TestAppContext) {
    let mut h = open(cx);
    h.keys("?");
    assert!(h.drawn("diff-help-ToggleResolved"));
    assert!(h.drawn("diff-help-PrInfo"));
}

// ---- Changed images --------------------------------------------------------

/// Named in the order the changeset sorts them.
const IMAGES: &str = "diff --git a/a-both.png b/a-both.png
Binary files a/a-both.png and b/a-both.png differ
diff --git a/b-new.png b/b-new.png
new file mode 100644
Binary files /dev/null and b/b-new.png differ
diff --git a/c-gone.png b/c-gone.png
deleted file mode 100644
Binary files a/c-gone.png and /dev/null differ
diff --git a/d-broken.png b/d-broken.png
new file mode 100644
Binary files /dev/null and b/d-broken.png differ
diff --git a/x.rs b/x.rs
--- a/x.rs
+++ b/x.rs
@@ -1 +1 @@
-old
+new
";

fn open_images(cx: &mut TestAppContext) -> Harness {
    cx.update(|cx| {
        cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
        gpui_kit::init(cx);
    });
    let one = |w: u32, h: u32, shade: u8| super::canned::png(w, h, move |_, _| [shade, 0, 0, 255]);
    // Its header reads, and there's no picture after it.
    let broken = one(40, 40, 5)[..40].to_vec();
    let files = Arc::new(vec![
        ("a-both.png".to_string(), false, one(80, 40, 1)),
        ("a-both.png".to_string(), true, one(100, 60, 2)),
        ("b-new.png".to_string(), true, one(50, 40, 3)),
        ("c-gone.png".to_string(), false, one(50, 40, 4)),
        ("d-broken.png".to_string(), true, broken),
    ]);
    let opened: Opened = Arc::default();
    let deps = DiffDeps::canned_with(IMAGES, None, files, opened.clone());
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |_, cx| {
            let view = cx.new(|cx| DiffView::new(target(), FilePlace::Local("/wt".into()), &deps, cx));
            cx.new(|_| Host { view })
        })
        .unwrap()
    });
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut vcx).unwrap().read_with(&vcx, |h, _| h.view.clone());
    vcx.update(|window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    let mut h = Harness { view, cx: vcx, opened };
    h.wait(|s| !s.loading());
    // Drawing asks for the images, then decodes the files that landed, which
    // finds the damaged one: keep drawing, as the wake does in the app.
    let start = Instant::now();
    loop {
        h.draw();
        let damaged = h.read(|v| {
            v.state().table().rows.iter().any(|r| match *r {
                Row::Notice { file: 3, kind } => v.state().notice_text(3, kind).contains("damaged"),
                _ => false,
            })
        });
        if damaged && h.read(|v| v.pictures.decoded()) == 4 {
            return h;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "the images didn't land");
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Harness {
    fn bounds(&mut self, selector: &'static str) -> gpui::Bounds<Pixels> {
        self.draw();
        self.cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"))
    }
}

#[gpui::test]
fn a_changed_image_shows_before_and_after_with_their_labels(cx: &mut TestAppContext) {
    let mut h = open_images(cx);
    let (old, new) = (h.bounds("diff-image-old-0"), h.bounds("diff-image-new-0"));
    assert_eq!((old.size.width, old.size.height), (px(80.0), px(40.0)));
    assert_eq!((new.size.width, new.size.height), (px(100.0), px(60.0)));
    assert!(old.right() < new.left() && old.top() == new.top(), "side by side");
    let label = h.bounds("diff-image-label-new-0");
    assert!(label.bottom() <= new.top() && label.left() == new.left(), "each label is over its picture");
}

#[gpui::test]
fn an_added_or_deleted_image_shows_the_side_there_is(cx: &mut TestAppContext) {
    let mut h = open_images(cx);
    assert!(h.drawn("diff-image-new-1") && !h.drawn("diff-image-old-1"));
    assert!(h.drawn("diff-image-old-2") && !h.drawn("diff-image-new-2"));
    for missing in ["diff-image-label-old-1", "diff-image-label-new-2"] {
        assert!(h.drawn(missing), "{missing} says it's missing");
    }
    assert!(!h.drawn("diff-image-mode-1") && !h.drawn("diff-image-mode-2"), "nothing to switch");
}

#[gpui::test]
fn the_mode_button_switches_to_an_onion_skin_and_back(cx: &mut TestAppContext) {
    let mut h = open_images(cx);
    h.click("diff-image-mode-0");
    assert_eq!(h.read(|v| v.state().image_mode()), ImageMode::OnionSkin);
    let row = h.cursor();
    assert_eq!(h.read(|v| v.state().table().rows[row]), Row::Image { file: 0, line: 0 }, "the click lands on its row");
    let (old, new) = (h.bounds("diff-image-old-0"), h.bounds("diff-image-new-0"));
    assert_eq!(old.origin, new.origin, "laid over each other");
    // The keyboard's still the diff's, so its keys switch back.
    h.keys("enter");
    assert_eq!(h.read(|v| v.state().image_mode()), ImageMode::SideBySide);
    h.keys("shift-o");
    assert_eq!(h.read(|v| v.state().image_mode()), ImageMode::OnionSkin);
    assert_eq!(h.mode(), "NORMAL");
}

#[gpui::test]
fn a_damaged_image_leaves_its_file_and_the_rest_of_the_diff(cx: &mut TestAppContext) {
    let mut h = open_images(cx);
    assert!(!h.drawn("diff-image-3"));
    let notice = h.read(|v| {
        v.state().table().rows.iter().find_map(|r| match *r {
            Row::Notice { file: 3, kind } => Some(v.state().notice_text(3, kind)),
            _ => None,
        })
    });
    assert!(notice.as_ref().is_some_and(|n| n.contains("the file is damaged")), "{notice:?}");
    assert!(h.drawn("diff-file-3"), "it's still in the list");
    h.keys("l l l");
    assert_eq!(h.file(), Some(3));
    h.keys("l");
    assert_eq!(h.file(), Some(4));
}
