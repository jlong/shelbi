//! The focus keys on a split Documentation page (`docs-ctrl-l`): its column,
//! the document and a shell beside it, one place at a time. On Linux a
//! terminal keeps every plain Ctrl key, so the walks are macOS's.

use super::super::super::docs_tests::docs_has_keys;
use super::super::super::window_tests::click_in;
use super::*;
use crate::views::docs::tests::{ask_of, FakeHub};
use crate::window_state::DocsKeys;

/// The Documentation opened by a click in the nav, the README open from
/// Search, and a shell split to its right, which has the keyboard.
fn split_docs(cx: &mut TestAppContext) -> (Fixture, Win, PaneId, Scratch) {
    let hub = Arc::new(std::sync::Mutex::new(FakeHub::sample()));
    cx.update(|cx| {
        cx.set_global(crate::views::docs::DocsPorts {
            ask: ask_of(&hub),
            store: shelbi_app::settings::store::Disk::store("alpha"),
        })
    });
    let (f, h, _state, scratch) = pages(cx);
    update(cx, h, |w, window, _| {
        w.reduce_motion = Rc::new(|| true);
        w.model.nav = shelbi_app::view::nav_items(&[shelbi_core::NavView::Orchestrator, shelbi_core::NavView::Docs]);
        window.activate_window();
    });
    draw(cx, h);
    click_in(cx, h, "sidebar-nav-Documentation");
    draw(cx, h);
    draw(cx, h);
    assert!(has(cx, h, DocsKeys::Search));
    vcx(cx, h).simulate_input("read");
    keys(cx, h, "enter");
    draw(cx, h);
    let shell = shell_pane(cx, h);
    draw(cx, h);
    assert!(pane_has_keys(cx, h, &shell));
    (f, h, shell, scratch)
}

fn has(cx: &mut TestAppContext, h: Win, part: DocsKeys) -> bool {
    update(cx, h, |w, window, cx| docs_has_keys(w, part, window, cx))
}

fn press(cx: &mut TestAppContext, h: Win, key: &str) {
    keys(cx, h, key);
    draw(cx, h);
}

fn nav_dark(cx: &mut TestAppContext, h: Win) -> bool {
    read(cx, h, |w, _| w.nav_is_dark())
}

#[gpui::test]
fn the_focus_keys_walk_the_column_the_document_and_the_shell(cx: &mut TestAppContext) {
    if !crate::keys::MAC {
        return;
    }
    let (_f, h, shell, _s) = split_docs(cx);
    let main = main_id(cx, h);
    for _ in 0..2 {
        press(cx, h, "ctrl-h");
        assert!(has(cx, h, DocsKeys::Document), "the document first");
        assert_eq!(focused(cx, h), main);
        press(cx, h, "ctrl-h");
        assert!(has(cx, h, DocsKeys::Search) && nav_dark(cx, h), "then the column");
        press(cx, h, "ctrl-h");
        assert!(has(cx, h, DocsKeys::Search), "the leftmost place");
        press(cx, h, "ctrl-l");
        assert!(has(cx, h, DocsKeys::Document) && !nav_dark(cx, h), "the pane focused last");
        press(cx, h, "ctrl-l");
        assert!(pane_has_keys(cx, h, &shell), "then the one on its right");
        assert_eq!(focused(cx, h), shell);
    }
}

/// The column clicked while the shell is the focused pane: Ctrl+L goes back
/// to the shell, Ctrl+H stays, and the palette gives the keyboard back to
/// the column, not to the shell.
#[gpui::test]
fn the_column_over_a_focused_shell_is_the_column(cx: &mut TestAppContext) {
    if !crate::keys::MAC {
        return;
    }
    let (_f, h, shell, _s) = split_docs(cx);
    // Another to its right: the shell isn't to be taken for the column and
    // passed over.
    let right = shell_pane(cx, h);
    press(cx, h, "ctrl-h");
    assert!(pane_has_keys(cx, h, &shell));
    click_in(cx, h, "docs-filter-field");
    draw(cx, h);
    draw(cx, h);
    assert!(has(cx, h, DocsKeys::Search) && nav_dark(cx, h));
    assert_eq!(focused(cx, h), shell, "the pane focused last");
    press(cx, h, "ctrl-h");
    assert!(has(cx, h, DocsKeys::Search), "there is nothing left of it");
    press(cx, h, "ctrl-space");
    press(cx, h, "escape");
    assert!(has(cx, h, DocsKeys::Search), "the palette gives it back");
    press(cx, h, "ctrl-l");
    assert!(pane_has_keys(cx, h, &shell) && !nav_dark(cx, h));
    press(cx, h, "ctrl-space");
    press(cx, h, "escape");
    assert!(pane_has_keys(cx, h, &shell), "it is the shell's now");
    press(cx, h, "ctrl-l");
    assert!(pane_has_keys(cx, h, &right));
}

/// A shell on the document's left is the pane beside the column.
#[gpui::test]
fn a_shell_left_of_the_document_is_never_skipped(cx: &mut TestAppContext) {
    if !crate::keys::MAC {
        return;
    }
    let (_f, h, shell, _s) = split_docs(cx);
    update(cx, h, |w, window, cx| w.run_pane_command(PaneCommand::Swap(Direction::Left), window, cx));
    draw(cx, h);
    draw(cx, h);
    let left = layout(cx, h);
    press(cx, h, "ctrl-l");
    press(cx, h, "ctrl-l");
    assert!(has(cx, h, DocsKeys::Document), "the document is on the right: {left:?}");
    press(cx, h, "ctrl-h");
    assert!(pane_has_keys(cx, h, &shell));
    press(cx, h, "ctrl-h");
    assert!(has(cx, h, DocsKeys::Search) && nav_dark(cx, h));
    press(cx, h, "ctrl-space");
    press(cx, h, "escape");
    assert!(has(cx, h, DocsKeys::Search), "the palette gives it back");
    press(cx, h, "ctrl-l");
    assert!(pane_has_keys(cx, h, &shell), "the pane focused last");
    press(cx, h, "ctrl-l");
    assert!(has(cx, h, DocsKeys::Document));
}

/// Return in Search over a focused shell: the document it opens has the
/// keyboard, and its pane the window's focus.
#[gpui::test]
fn return_in_search_takes_the_focus_from_the_shell(cx: &mut TestAppContext) {
    let (_f, h, shell, _s) = split_docs(cx);
    click_in(cx, h, "docs-filter-field");
    draw(cx, h);
    draw(cx, h);
    assert!(has(cx, h, DocsKeys::Search));
    assert_eq!(focused(cx, h), shell);
    press(cx, h, "escape");
    vcx(cx, h).simulate_input("awa");
    press(cx, h, "enter");
    draw(cx, h);
    assert!(has(cx, h, DocsKeys::Document) && !nav_dark(cx, h));
    assert_eq!(focused(cx, h), main_id(cx, h));
}
