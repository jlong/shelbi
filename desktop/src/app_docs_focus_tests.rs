//! The focus keys on the Documentation page (`docs-ctrl-l`), by their real
//! keys: Ctrl+L from the column (Search, the tree or a name being edited) to
//! the content pane, whatever it shows, and Ctrl+H back to the part of the
//! column that had the keyboard.

use super::*;

const RIGHT: &str = "ctrl-l";
const LEFT: &str = "ctrl-h";

impl W {
    /// A window whose commands run, after a click on Documentation in the
    /// nav: the keyboard is in Search.
    fn clicked(cx: &mut TestAppContext, set: impl FnOnce(&mut FakeHub)) -> W {
        let mut w = W::open(cx);
        set(&mut w.hub.lock().unwrap());
        w.update(|w, _, _| w.tap = None);
        w.settle();
        w.h.click_selector("sidebar-nav-Documentation");
        w.settle();
        w
    }

    fn press(&mut self, key: &str) {
        self.h.key(key);
        self.settle();
    }

    /// Press the keys and draw once: what a focus key set moving still is.
    fn press_only(&mut self, key: &str) {
        self.h.key(key);
        self.h.draw();
    }

    fn dark(&self) -> bool {
        self.read(|w, _| w.nav_is_dark())
    }

    /// Whether the content pane itself has the keyboard and the highlight.
    fn on_content(&mut self) -> bool {
        let has = self.update(|w, window, cx| {
            let docs = w.docs.as_ref().unwrap().read(cx);
            docs.content_handle().is_focused(window) && docs.keys() == DocsKeys::Document
        });
        has && !self.dark()
    }

    fn text(&mut self) -> String {
        let editor = self.read(|w, cx| w.docs.as_ref().unwrap().read(cx).doc_editor()).expect("the editor shows");
        editor.read_with(&self.h.cx, |e, _| e.text().to_string())
    }

    fn filter(&self) -> String {
        self.read(|w, cx| w.docs.as_ref().unwrap().read(cx).tree().filter().to_string())
    }

    /// Open the document `name` finds with Return, and go back to Search.
    fn open_from_search(&mut self, name: &str) {
        self.h.cx.simulate_input(name);
        self.press("enter");
        self.press(LEFT);
        assert!(self.has_keys(DocsKeys::Search));
    }
}

#[gpui::test]
fn ctrl_l_from_search_types_in_the_open_document(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    assert!(w.has_keys(DocsKeys::Search) && w.dark());
    w.open_from_search("read");
    w.press_only(RIGHT);
    assert!(w.has_keys(DocsKeys::Document), "the keyboard is there at once");
    assert!(w.read(|w, _| w.card_slides()), "the highlight slides after it");
    w.settle();
    assert!(!w.dark());
    let before = w.text();
    w.h.cx.simulate_input("typed");
    w.settle();
    assert_ne!(w.text(), before);
    assert!(w.text().contains("typed"), "{}", w.text());
    assert_eq!(w.filter(), "read", "Search keeps its text");
    assert!(w.drawn("docs-row-README.md") && !w.drawn("docs-row-Plans/awareness-v2.md"), "and its filter");
    // Again at the right edge: it stays.
    w.press(RIGHT);
    assert!(w.has_keys(DocsKeys::Document));
}

/// Return in Search opens the document and goes to it. Keys pressed before
/// it is read go nowhere: not to Search, nor to the document it replaces.
#[gpui::test]
fn return_in_search_goes_to_the_document_it_opens(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    w.open_from_search("read");
    let readme = w.hub.lock().unwrap().entries["README.md"].2.clone();
    let docs = w.read(|w, _| w.docs.clone().unwrap());
    w.press("escape");
    w.h.cx.simulate_input("awa");
    w.h.cx.update(|window, cx| {
        for key in ["enter", "x", "y"] {
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
        }
        assert!(docs.read(cx).doc_editor().is_none(), "not read yet");
        assert!(docs.read(cx).content_handle().is_focused(window));
    });
    w.settle();
    assert!(w.has_keys(DocsKeys::Document) && !w.dark());
    assert_eq!(w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).open_path().map(str::to_string)).as_deref(), Some("Plans/awareness-v2.md"));
    assert_eq!(w.hub.lock().unwrap().entries["README.md"].2, readme);
    assert_eq!(w.filter(), "awa");
    w.h.cx.simulate_input("typed");
    w.settle();
    assert!(w.text().contains("typed") && !w.text().contains("xy"), "{}", w.text());
    assert_eq!(w.filter(), "awa");
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Search) && w.dark());
}

/// On the document already open, and with nothing found, Return leaves the
/// keyboard in Search.
#[gpui::test]
fn return_in_search_stays_there_when_it_opens_nothing(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    w.open_from_search("read");
    let renaming = |w: &W| w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).renaming().is_some());
    w.press("enter");
    assert!(w.has_keys(DocsKeys::Search) && w.dark() && !renaming(&w), "already open");
    w.h.cx.simulate_input("zzz");
    w.press("enter");
    assert!(w.has_keys(DocsKeys::Search) && w.dark() && !renaming(&w), "no match");
    assert_eq!(w.filter(), "readzzz");
}

/// A held document opens in its editor, under the bar with Resolve.
#[gpui::test]
fn return_in_search_goes_to_a_held_documents_editor(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |hub| hub.hold("README.md", "# Read me\n\nours\n", "# Read me\n\ntheirs\n"));
    w.h.cx.simulate_input("read");
    w.press("enter");
    assert!(w.drawn("docs-doc-held") && w.has_keys(DocsKeys::Document));
}

#[gpui::test]
fn ctrl_h_goes_back_to_the_part_of_the_column_that_had_the_keyboard(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    w.open_from_search("read");
    for part in [DocsKeys::Search, DocsKeys::Tree] {
        if part == DocsKeys::Tree {
            w.h.click_selector("docs-row-README.md");
            w.settle();
        }
        for _ in 0..2 {
            w.press(RIGHT);
            assert!(w.has_keys(DocsKeys::Document) && !w.dark(), "{part:?}");
            w.press(LEFT);
            assert!(w.has_keys(part) && w.dark(), "{part:?}");
        }
        // There is nothing further left.
        w.press(LEFT);
        assert!(w.has_keys(part) && w.dark(), "{part:?}: at the left edge");
    }
    assert_eq!(w.filter(), "read");
}

/// What comes back after the palette is the part a focus key went to.
#[gpui::test]
fn the_palette_gives_back_where_a_focus_key_went(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    for (key, open, part) in [
        (LEFT, false, DocsKeys::Search),
        (RIGHT, true, DocsKeys::Document),
        (LEFT, true, DocsKeys::Search),
    ] {
        if open && part == DocsKeys::Document {
            w.open_from_search("read");
        }
        w.press(key);
        w.press("ctrl-space");
        assert!(w.h.overlay_open());
        w.press("escape");
        assert!(w.has_keys(part), "{part:?}");
    }
    // The pane itself, with no document to have it.
    let mut w = W::clicked(cx, |_| {});
    w.press(RIGHT);
    w.press("ctrl-space");
    w.press("escape");
    assert!(w.on_content());
}

#[gpui::test]
fn ctrl_l_goes_to_the_content_pane_with_no_document_open(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    assert!(w.drawn("docs-main-empty"));
    w.press_only(RIGHT);
    assert!(w.read(|w, _| w.card_slides()), "the highlight slides there");
    w.settle();
    assert!(w.on_content());
    w.press(RIGHT);
    assert!(w.on_content());
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Search) && w.dark());
    // Esc goes to the tree, as from a document.
    w.press(RIGHT);
    w.press("escape");
    assert!(w.has_keys(DocsKeys::Tree) && w.dark());
    // A press on the empty pane gives it the keyboard too.
    w.h.click_selector("docs-main-empty");
    w.settle();
    assert!(w.on_content());
}

/// Pressed before the document is read: the pane has the keyboard, then the
/// document. Nothing has run between the open and the key.
#[gpui::test]
fn ctrl_l_ahead_of_the_document_ends_in_it(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    let docs = w.read(|w, _| w.docs.clone().unwrap());
    w.h.cx.update(|window, cx| {
        docs.update(cx, |v, cx| v.open_doc("README.md", window, cx));
        assert!(docs.read(cx).doc_editor().is_none(), "not read yet");
        window.dispatch_keystroke(gpui::Keystroke::parse(RIGHT).unwrap(), cx);
        assert!(docs.read(cx).content_handle().is_focused(window));
    });
    w.settle();
    assert!(w.has_keys(DocsKeys::Document) && !w.dark());
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Search), "and Ctrl+H goes back");
}

/// Pressed before the docs themselves are read, with a document to come.
#[gpui::test]
fn ctrl_l_ahead_of_the_docs_ends_in_the_document(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.settle();
    w.update(|w, _, _| {
        w.tap = None;
        w.docs_saved = DocsLeft { document: Some("README.md".into()), ..DocsLeft::default() };
    });
    let window = w.h.window.clone();
    w.h.cx.update(|win, cx| {
        window.update(cx, |w, cx| w.perform(HostCall::ShowView(View::Docs), win, cx));
        win.draw(cx).clear(cx);
        win.dispatch_keystroke(gpui::Keystroke::parse(RIGHT).unwrap(), cx);
        let docs = window.read(cx).docs.clone().unwrap();
        assert!(docs.read(cx).doc_editor().is_none(), "not read yet");
        assert!(docs.read(cx).content_handle().is_focused(win));
    });
    w.settle();
    w.settle();
    assert!(w.has_keys(DocsKeys::Document));
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Search), "Search is there by now");
}

/// A document that can't be read, and one held by a conflict: the pane has
/// the keyboard, its scrolling keys work, and the document has it after.
#[gpui::test]
fn a_conflict_and_an_error_take_the_keyboard(cx: &mut TestAppContext) {
    let side = |who: &str| {
        let parts: String = (0..60).map(|i| format!("## Part {i}\n\n{who} {i}.\n\n")).collect();
        format!("# Read me\n\n{parts}")
    };
    let mut w = W::clicked(cx, |hub| hub.hold("README.md", &side("ours"), &side("theirs")));
    w.open_from_search("read");
    w.press(RIGHT);
    assert!(w.has_keys(DocsKeys::Document));
    // The document's bar opens the conflict in its place.
    w.h.click_selector("docs-doc-held-resolve");
    w.settle();
    w.settle();
    assert!(w.drawn("docs-conflict-body") && w.on_content(), "from the editor it hid");
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Search) && w.dark());
    w.press(RIGHT);
    assert!(w.on_content());
    let offset = |w: &W| w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).conflict_scroll().offset().y);
    assert_eq!(offset(&w), px(0.0));
    w.press("down");
    assert_eq!(offset(&w), px(-40.0));
    w.press("end");
    assert!(offset(&w) < px(-200.0));
    w.press("home");
    assert_eq!(offset(&w), px(0.0));
    // Cancelled, the document is back, and so is its caret.
    w.h.click_selector("docs-conflict-cancel");
    w.settle();
    assert!(w.has_keys(DocsKeys::Document), "the document has it again");

    let mut w = W::clicked(cx, |_| {});
    w.hub.lock().unwrap().entries.remove("README.md");
    w.open_from_search("read");
    assert!(w.drawn("docs-main"));
    w.press(RIGHT);
    assert!(w.on_content());
}

/// The set-up screen: Return, the arrows and Esc work from the pane.
#[gpui::test]
fn the_setup_screen_takes_the_keyboard(cx: &mut TestAppContext) {
    use crate::views::workflows_state::tests::Home;
    use shelbi_app::docs_onboarding::DocsSetupStep;
    use shelbi_core::DocsSource;
    let _home = Home::with_project("docs-setup-keys", "alpha");
    let mut w = W::clicked(cx, |hub| hub.status = Some(shelbi_app::docs::DocsStatus::not_set_up()));
    w.settle();
    assert!(w.drawn("docs-setup-intro") && w.has_keys(DocsKeys::Tree) && w.dark());
    w.press(RIGHT);
    assert!(w.on_content());
    let setup = w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).onboarding()).expect("the first run");
    let on_field = |w: &mut W, source: DocsSource| {
        let field = w.read(|_, cx| {
            let v = setup.read(cx);
            assert_eq!(v.state().source(), source);
            gpui::Focusable::focus_handle(v.input(source).unwrap().read(cx), cx)
        });
        w.update(|_, window, _| field.is_focused(window))
    };
    w.press("enter");
    assert!(w.drawn("docs-setup-choose"), "Return is Get started");
    assert!(on_field(&mut w, DocsSource::Branch) && !w.dark());
    // Out to the column and back to the field.
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Tree) && w.dark());
    w.press(RIGHT);
    assert!(on_field(&mut w, DocsSource::Branch));
    // ↑ ↓ choose, through the choice without a field.
    w.press("down");
    assert!(on_field(&mut w, DocsSource::Folder));
    w.press("down");
    assert_eq!(w.read(|_, cx| setup.read(cx).state().source()), DocsSource::State);
    assert!(w.on_content());
    w.press("up");
    assert!(on_field(&mut w, DocsSource::Folder));
    // Esc in a field goes to the intro, whose keys still work.
    w.press("escape");
    assert_eq!(w.read(|_, cx| setup.read(cx).state().step()), DocsSetupStep::Intro);
    assert!(w.on_content(), "not left on the field that went");
    w.press("enter");
    assert!(on_field(&mut w, DocsSource::Folder));
}

/// A name being edited in the tree is in the column: Ctrl+L finishes it, as
/// a click in the document does, and goes to the document.
#[gpui::test]
fn ctrl_l_from_a_rename_goes_to_the_document(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    w.open_from_search("read");
    w.press("f2");
    let renaming = |w: &W| w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).renaming().is_some());
    assert!(renaming(&w) && w.dark());
    w.press(RIGHT);
    assert!(w.has_keys(DocsKeys::Document) && !w.dark());
    assert!(!renaming(&w));
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Search));
}

/// Ctrl+J and Ctrl+K in Search are the field's.
#[gpui::test]
fn ctrl_j_and_k_stay_searchs(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    w.h.cx.simulate_input("read");
    for key in ["ctrl-j", "ctrl-k"] {
        w.press(key);
        assert!(w.has_keys(DocsKeys::Search) && w.dark(), "{key}");
    }
}

#[gpui::test]
fn remapped_focus_keys_work_the_same(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    let (keymaps, _) = shelbi_state::keymap::validate_keymaps_yaml("defaults:\n  global:\n    focus_main: f7\n    focus_sidebar: f6\n", None);
    w.update(|w, _, _| w.keymaps = keymaps);
    w.press("f7");
    assert!(w.on_content());
    w.press("f6");
    assert!(w.has_keys(DocsKeys::Search));
    w.press(RIGHT);
    assert!(w.has_keys(DocsKeys::Search), "the old key no longer moves it");
}

/// Left in the document, the project's Documentation built again still
/// knows which part of the column Ctrl+H goes to.
#[gpui::test]
fn the_part_of_the_column_is_remembered_with_the_project(cx: &mut TestAppContext) {
    let mut w = W::clicked(cx, |_| {});
    w.open_from_search("read");
    w.press(RIGHT);
    let (_, state) = w.read(|w, cx| w.view_state_to_save(cx)).expect("a view state");
    assert_eq!((state.docs_keys, state.docs_column_keys), (DocsKeys::Document, DocsKeys::Search));
    w.update(|w, window, cx| {
        w.perform(HostCall::ShowView(View::Issues), window, cx);
        w.docs = None;
        w.adopt_view_state(state);
        w.show_again(View::Docs, window, cx);
    });
    w.settle();
    w.settle();
    assert!(w.has_keys(DocsKeys::Document));
    w.press(LEFT);
    assert!(w.has_keys(DocsKeys::Search));
}
