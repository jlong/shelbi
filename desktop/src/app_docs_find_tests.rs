//! Find in the open document (`docs-find-in-page`), by its real keys through
//! the window: ⌘F (Ctrl+F) with the document focused opens the field over
//! it, and with the column focused still goes to the tree's Search.

use super::*;

const FIND: &str = if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" };

impl W {
    /// The README open with `text` and the keyboard in it, as a person gets
    /// there: Search, Return, Ctrl+L.
    fn reading(cx: &mut TestAppContext, text: &str) -> W {
        let mut w = W::open(cx);
        w.hub.lock().unwrap().entries.get_mut("README.md").unwrap().2 = text.into();
        w.update(|w, _, _| w.tap = None);
        w.settle();
        w.h.click_selector("sidebar-nav-Documentation");
        w.settle();
        w.h.cx.simulate_input("read");
        w.find_key("enter");
        w.find_key("ctrl-l");
        assert!(w.has_keys(DocsKeys::Document));
        w
    }

    fn find_key(&mut self, key: &str) {
        self.h.key(key);
        self.settle();
    }

    fn find_type(&mut self, text: &str) {
        self.h.cx.simulate_input(text);
        self.settle();
    }

    fn doc(&self) -> Entity<crate::views::doc_editor::DocEditor> {
        self.read(|w, cx| w.docs.as_ref().unwrap().read(cx).doc_editor()).expect("the editor shows")
    }

    fn status(&self) -> Option<String> {
        self.doc().read_with(&self.h.cx, |e, _| e.find_status())
    }

    fn doc_text(&self) -> String {
        self.doc().read_with(&self.h.cx, |e, _| e.text().to_string())
    }

    /// Whether the selected match is inside the part of the document showing.
    fn match_shows(&mut self) -> bool {
        let at = self.doc().read_with(&self.h.cx, |e, _| e.point_of(e.model.head())).expect("painted");
        self.h.cx.debug_bounds("docs-doc-body").expect("the document").contains(&at)
    }

    fn saves(&self) -> usize {
        let hub = self.hub.lock().unwrap();
        hub.asked.iter().filter(|r| matches!(r, shelbi_app::docs::DocsRequest::Write { .. })).count()
    }
}

fn long() -> String {
    let parts: String = (0..80).map(|i| format!("## Part {i}\n\nneedle {i} in the hay.\n\n")).collect();
    format!("# Read me\n\n{parts}")
}

#[gpui::test]
fn the_shortcut_finds_in_the_focused_document(cx: &mut TestAppContext) {
    let text = long();
    let mut w = W::reading(cx, &text);
    w.find_key(FIND);
    assert!(w.drawn("doc-find"), "the field shows");
    assert_eq!(w.status().as_deref(), Some(""), "nothing is searched for yet");
    w.find_type("needle");
    assert_eq!(w.status().as_deref(), Some("1 of 80"));
    w.find_key("shift-enter");
    assert_eq!(w.status().as_deref(), Some("80 of 80"));
    assert!(w.match_shows(), "the last match scrolls into view");
    w.find_key("enter");
    assert_eq!(w.status().as_deref(), Some("1 of 80"));
    assert!(w.match_shows(), "and back to the first");
    w.find_type("zzz");
    assert_eq!(w.status().as_deref(), Some("No matches"));
    w.find_key("escape");
    assert_eq!(w.status(), None);
    assert!(w.has_keys(DocsKeys::Document), "the keyboard is back in the document");
    assert_eq!(w.doc_text(), text);
    assert_eq!(w.saves(), 0, "finding saves nothing");
}

/// With the column focused the key is the tree's, as it was.
#[gpui::test]
fn the_shortcut_in_the_column_goes_to_its_search(cx: &mut TestAppContext) {
    let mut w = W::reading(cx, "# Read me\n\nneedle\n");
    w.focus_tree();
    w.settle();
    w.find_key(FIND);
    assert!(w.has_keys(DocsKeys::Search));
    assert!(!w.drawn("doc-find"));
    // The palette's docs search is there from the find field too.
    w.find_key("ctrl-l");
    w.find_key(FIND);
    w.find_key("ctrl-space");
    assert!(w.h.overlay_open());
    w.find_key("escape");
    // Back in the field, not the text: Return there would replace the match.
    w.find_type("needle");
    w.find_key("enter");
    assert_eq!(w.status().as_deref(), Some("1 of 1"));
    assert_eq!(w.doc_text(), "# Read me\n\nneedle\n");
    // Ctrl+H and Ctrl+L go to the column and back to it too.
    w.find_key("ctrl-h");
    w.find_key("ctrl-l");
    w.find_type("s");
    assert_eq!(w.status().as_deref(), Some("No matches"));
}

/// The arrows and ✕ do what the keys do, and leave the keyboard in the field.
#[gpui::test]
fn the_buttons_step_and_close(cx: &mut TestAppContext) {
    let mut w = W::reading(cx, "one one one\n");
    w.find_key(FIND);
    w.find_type("one");
    w.h.click_selector("doc-find-next");
    w.settle();
    assert_eq!(w.status().as_deref(), Some("2 of 3"));
    w.h.click_selector("doc-find-previous");
    w.settle();
    assert_eq!(w.status().as_deref(), Some("1 of 3"));
    w.find_key("enter");
    assert_eq!(w.status().as_deref(), Some("2 of 3"), "the field still has the keyboard");
    w.h.click_selector("doc-find-close");
    w.settle();
    assert_eq!(w.status(), None);
    assert!(w.has_keys(DocsKeys::Document));
    assert_eq!(w.doc_text(), "one one one\n");
}

/// A query that stops matching leaves nothing highlighted, and one that
/// matches again carries on from there.
#[gpui::test]
fn a_query_without_matches_highlights_nothing(cx: &mut TestAppContext) {
    let mut w = W::reading(cx, "one two one\n");
    w.find_key(FIND);
    w.find_type("one");
    let marks = |w: &W| w.doc().read_with(&w.h.cx, |e, _| (e.find_matches().len(), e.model.has_selection()));
    assert_eq!(marks(&w), (2, true));
    w.find_type("x");
    assert_eq!((w.status().as_deref(), marks(&w)), (Some("No matches"), (0, false)));
    w.find_key("backspace");
    assert_eq!((w.status().as_deref(), marks(&w)), (Some("1 of 2"), (2, true)));
    // The key again selects the query: typing replaces it.
    w.find_key(FIND);
    w.find_type("two");
    assert_eq!(w.status().as_deref(), Some("1 of 1"));
}

/// The text changing under an open find: by a person, then by the hub.
#[gpui::test]
fn the_matches_follow_the_text(cx: &mut TestAppContext) {
    let mut w = W::reading(cx, "one two one\n");
    w.find_key(FIND);
    w.find_type("one");
    w.update(|w, window, cx| {
        let editor = w.docs.as_ref().unwrap().read(cx).doc_editor().unwrap();
        editor.update(cx, |e, cx| e.focus_at(true, window, cx));
    });
    w.find_type(" one");
    assert_eq!(w.status().as_deref(), Some("3 matches"), "the caret is on none");
    let editor = w.doc();
    editor.update(&mut w.h.cx, |e, cx| e.set_from_outside("one\n", cx));
    w.settle();
    assert_eq!(w.status().as_deref(), Some("1 match"));
    // Esc in the text closes find, and stays in the document.
    w.find_key("escape");
    assert_eq!(w.status(), None);
    assert!(w.has_keys(DocsKeys::Document));
    w.find_key("escape");
    assert!(w.has_keys(DocsKeys::Tree), "with no find open Esc goes to the tree, as before");
}

/// Another document has no find open, and the keyboard is in it.
#[gpui::test]
fn another_document_starts_without_find(cx: &mut TestAppContext) {
    let mut w = W::reading(cx, "one one\n");
    w.find_key(FIND);
    w.find_type("one");
    w.update(|w, window, cx| {
        w.docs.clone().unwrap().update(cx, |v, cx| v.open_at("Plans/awareness-v2.md", window, cx));
    });
    w.settle();
    w.settle();
    assert_eq!(w.status(), None);
    assert!(!w.drawn("doc-find"));
    assert!(w.has_keys(DocsKeys::Document));
    assert_eq!(w.saves(), 0);
}
