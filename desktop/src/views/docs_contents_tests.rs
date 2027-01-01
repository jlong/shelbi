//! The open document's table of contents (`docs-table-of-contents`): shown by
//! how many headings are under the title until the header's button says
//! otherwise, per project and document and only while the app runs; its
//! entries follow the text and go to their headings.

use std::sync::{Arc, Mutex};

use gpui::{Entity, TestAppContext};
use shelbi_app::docs_sub::{DocsMove, DocsWake};
use shelbi_app::source::ProjectKey;

use super::tests::{ask_of, FakeHub, T};
use super::{contents, DocsView};
use crate::views::doc_editor::DocEditor;

const LONG: &str = "Plans/awareness-v2.md";
const SHORT: &str = "README.md";
const TOGGLE: &str = "docs-contents-toggle";
const PANEL: &str = "docs-contents";

/// A title over `count` headings, each with a few paragraphs.
fn document(count: usize) -> String {
    let mut text = "# The title\n\nWords.\n".to_string();
    for n in 1..=count {
        let hashes = if n % 3 == 0 { "###" } else { "##" };
        text += &format!("\n{hashes} Part {n}\n");
        for _ in 0..6 {
            text += "\nA paragraph of the part.\n";
        }
    }
    text
}

/// `LONG` with eight headings under its title, and `SHORT` with seven.
fn hub() -> FakeHub {
    let mut hub = FakeHub::sample();
    hub.keeps_names = true;
    hub.entries.get_mut(LONG).unwrap().2 = document(8);
    hub.entries.get_mut(SHORT).unwrap().2 = document(7);
    hub
}

impl T {
    fn show_doc(&mut self, path: &str) {
        self.update(|v, window, cx| v.open_doc(path, window, cx));
        self.draw();
    }

    fn panel(&mut self) -> bool {
        self.draw();
        assert!(self.drawn(TOGGLE), "the button is always there");
        self.drawn(PANEL)
    }

    fn toggle(&mut self) {
        self.draw();
        self.click(TOGGLE);
        self.draw();
    }

    fn the_editor(&mut self) -> Entity<DocEditor> {
        self.read(|v| v.doc_editor()).expect("the editor shows")
    }

    /// How far under the top of the view the caret's line is.
    fn caret_under_top(&mut self) -> f32 {
        self.draw();
        let editor = self.the_editor();
        let caret = editor.read_with(&self.cx, |e, _| e.point_of(e.model.head())).expect("painted");
        (caret.y - self.bounds("docs-doc-body").unwrap().top()).as_f32()
    }
}

#[gpui::test]
fn eight_headings_show_the_contents_and_seven_hide_them(cx: &mut TestAppContext) {
    let mut t = T::open(cx, hub());
    t.show_doc(LONG);
    assert!(t.panel(), "eight, the title aside");
    assert!(t.drawn("docs-contents-entry-7") && !t.drawn("docs-contents-entry-8"));
    t.show_doc(SHORT);
    assert!(!t.panel(), "seven and a title");
}

/// With no choice made, the count is the document's as it is now.
#[gpui::test]
fn the_default_follows_the_typing(cx: &mut TestAppContext) {
    let mut t = T::open(cx, hub());
    t.show_doc(SHORT);
    assert!(!t.panel());
    let editor = t.the_editor();
    t.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(true, window, cx)));
    t.draw();
    t.keys("enter enter");
    t.cx.simulate_input("## Eight");
    assert!(t.panel());
    // Once hidden, more headings don't bring it back.
    t.toggle();
    t.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(true, window, cx)));
    t.draw();
    t.keys("enter enter");
    t.cx.simulate_input("## Nine");
    assert!(!t.panel());
}

#[gpui::test]
fn each_document_keeps_what_was_chosen_for_it(cx: &mut TestAppContext) {
    let mut t = T::open(cx, hub());
    t.show_doc(LONG);
    t.toggle();
    assert!(!t.panel());
    t.show_doc(SHORT);
    assert!(!t.panel());
    t.toggle();
    assert!(t.panel());
    t.show_doc("Plans/opencode-integration.md");
    assert!(!t.panel(), "one nobody touched");
    t.show_doc(LONG);
    assert!(!t.panel(), "still off");
    t.show_doc(SHORT);
    assert!(t.panel(), "still on");
    // Off again by hand is a choice too.
    t.toggle();
    t.show_doc(LONG);
    t.show_doc(SHORT);
    assert!(!t.panel());
}

/// A rename in the tree, one the hub tells of, and a delete that is undone.
#[gpui::test]
fn a_choice_goes_with_its_document(cx: &mut TestAppContext) {
    let mut t = T::open(cx, hub());
    t.show_doc(SHORT);
    t.toggle();
    t.show_doc(LONG);
    let now = t.hub.lock().unwrap().name_after(SHORT, "Start here");
    let wake = DocsWake::Changed {
        paths: vec![now.clone()],
        source: "agent".into(),
        moves: vec![DocsMove { from: SHORT.into(), to: now.clone() }],
    };
    t.update(|v, window, cx| v.woke(vec![wake.clone(), wake], window, cx));
    t.show_doc(&now);
    assert!(t.panel());

    t.update(|v, window, cx| v.delete(&now, window, cx));
    t.update(|v, window, cx| v.undo_delete(window, cx));
    t.show_doc(&now);
    assert!(t.panel(), "undone");

    // Deleted for good, and another made in its place.
    t.update(|v, window, cx| v.delete(&now, window, cx));
    t.hub.lock().unwrap().entries.insert(now.clone(), (false, "New".into(), document(2)));
    t.update(|v, window, cx| v.reload(window, cx));
    t.show_doc(&now);
    assert!(!t.panel(), "another document");
}

/// The same path in another project is another document, on one machine or
/// two; another window of the same project shows the same.
#[gpui::test]
fn a_choice_is_one_projects(cx: &mut TestAppContext) {
    let mut t = T::open(cx, hub());
    t.update(|v, _, _| v.project = ProjectKey::local("alpha"));
    t.show_doc(SHORT);
    t.toggle();
    let hub = Arc::new(Mutex::new(hub()));
    for (project, shown) in [
        (ProjectKey::local("beta"), false),
        (ProjectKey::remote("devbox", "alpha"), false),
        (ProjectKey::local("alpha"), true),
    ] {
        let (ask, store) = (ask_of(&hub), shelbi_app::settings::store::Disk::store("alpha"));
        let other = t.cx.update(|window, cx| {
            gpui::AppContext::new(cx, |cx| {
                let mut v = DocsView::with_ask(ask, store, true, window, cx);
                v.project = project.clone();
                v.show(window, cx);
                v
            })
        });
        t.cx.run_until_parked();
        t.cx.update(|window, cx| other.update(cx, |v, cx| v.open_doc(SHORT, window, cx)));
        t.cx.run_until_parked();
        let drawn = t.cx.update(|_, cx| {
            other.update(cx, |v, cx| {
                let theme = crate::theme::Theme::of(cx);
                v.render_contents(SHORT, &theme, cx).is_some()
            })
        });
        assert_eq!(drawn, shown, "{project:?}");
    }
}

#[gpui::test]
fn entries_nest_by_level_and_go_to_their_headings(cx: &mut TestAppContext) {
    let mut t = T::open(cx, hub());
    t.show_doc(LONG);
    assert!(t.panel());
    let left = |t: &mut T, ix: usize| t.bounds(&format!("docs-contents-label-{ix}")).unwrap().left().as_f32();
    let (first, second, third) = (left(&mut t, 0), left(&mut t, 1), left(&mut t, 2));
    assert_eq!((second - first, third - first), (0.0, contents::INDENT));
    let tops: Vec<f32> = (0..8).map(|ix| t.top(&format!("docs-contents-entry-{ix}"))).collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "in order: {tops:?}");

    let text = document(8);
    for n in [5, 2] {
        t.click(&format!("docs-contents-entry-{}", n - 1));
        let under = t.caret_under_top();
        assert!((20.0..60.0).contains(&under), "Part {n} is at the top: {under}");
        let editor = t.the_editor();
        let head = editor.read_with(&t.cx, |e, _| e.model.head());
        assert_eq!(head, text.find(&format!("Part {n}\n")).unwrap());
        t.cx.update(|window, cx| {
            assert!(gpui::Focusable::focus_handle(editor.read(cx), cx).is_focused(window), "ready to type there");
        });
    }
    // The last has no page under it to come to the top: it's in view.
    t.click("docs-contents-entry-7");
    let height = t.height("docs-doc-body");
    assert!((0.0..height).contains(&t.caret_under_top()));
    assert!(t.writes_nothing());
}

impl T {
    fn writes_nothing(&mut self) -> bool {
        !self.asked().iter().any(|r| matches!(r, shelbi_app::docs::DocsRequest::Write { .. }))
    }
}

/// Places many screens away come into view: a heading from the list, and
/// find's match, each drawn where the caret or the selection says it is
/// though its rows weren't painted before.
#[gpui::test]
fn places_far_off_screen_come_into_view(cx: &mut TestAppContext) {
    let mut h = hub();
    let text = document(200).replace("## Part 190\n\nA paragraph", "## Part 190\n\nA needle");
    h.entries.get_mut(LONG).unwrap().2 = text.clone();
    let mut t = T::open(cx, h);
    t.show_doc(LONG);
    let editor = t.the_editor();
    // A heading far down, and back.
    for n in [150, 3] {
        let source = text.find(&format!("Part {n}\n")).unwrap();
        t.cx.update(|window, cx| editor.update(cx, |e, cx| e.go_to(source, window, cx)));
        t.draw();
        let under = t.caret_under_top();
        assert!((20.0..60.0).contains(&under), "Part {n} is at the top: {under}");
    }
    t.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(false, window, cx)));
    t.draw();
    t.keys(&crate::keys::test_keys::text_spec("super-f"));
    t.draw();
    t.cx.simulate_input("needle");
    t.draw();
    t.draw();
    assert_eq!(editor.read_with(&t.cx, |e, _| e.find_status()).as_deref(), Some("1 of 1"));
    let at = text.find("needle").unwrap();
    let body = t.bounds("docs-doc-body").unwrap();
    let found = editor.read_with(&t.cx, |e, _| e.point_of(at)).expect("painted");
    assert!(body.contains(&found), "the match is in view: {found:?} in {body:?}");
    assert!(t.writes_nothing());
}

/// With find open, an entry's heading comes to the top under the find field,
/// from above and from below, and not to where find's match is.
#[gpui::test]
fn an_entry_goes_under_an_open_find_field(cx: &mut TestAppContext) {
    let mut t = T::open(cx, hub());
    t.show_doc(LONG);
    let editor = t.the_editor();
    t.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(false, window, cx)));
    t.draw();
    t.keys(&crate::keys::test_keys::text_spec("super-f"));
    t.draw();
    t.cx.simulate_input("Words");
    t.draw();
    let status = |t: &T| editor.read_with(&t.cx, |e, _| e.find_status());
    assert_eq!(status(&t).as_deref(), Some("1 of 1"));

    // At the top of the document the field is beside its first line.
    let (field, body) = (t.top("doc-find"), t.top("docs-doc-body"));
    assert_eq!(field - body, 32.0);

    let text = document(8);
    for n in [5, 2] {
        t.click(&format!("docs-contents-entry-{}", n - 1));
        let caret = t.caret_under_top();
        let field = (t.bounds("doc-find").expect("still open").bottom() - t.bounds("docs-doc-body").unwrap().top()).as_f32();
        assert!((field..field + 60.0).contains(&caret), "Part {n} is right under the field: {caret}, {field}");
        assert_eq!(editor.read_with(&t.cx, |e, _| e.model.head()), text.find(&format!("Part {n}\n")).unwrap());
        assert_eq!(status(&t).as_deref(), Some("1 of 1"));
    }
    assert!(t.writes_nothing());
}

/// Two headings that say the same are two places.
#[gpui::test]
fn the_second_of_two_equal_headings_is_its_own_entry(cx: &mut TestAppContext) {
    let text = format!("{}\n## Same\n\n## Same\n", document(6));
    let mut h = hub();
    h.entries.get_mut(LONG).unwrap().2 = text.clone();
    let mut t = T::open(cx, h);
    t.show_doc(LONG);
    t.draw();
    t.click("docs-contents-entry-7");
    let editor = t.the_editor();
    assert_eq!(editor.read_with(&t.cx, |e, _| e.model.head()), text.rfind("Same").unwrap());
}

/// The button leaves the keyboard where it is, and a document with nothing to
/// list says so.
#[gpui::test]
fn the_button_keeps_the_keyboard_where_it_is(cx: &mut TestAppContext) {
    let mut h = hub();
    h.entries.get_mut(SHORT).unwrap().2 = "# Only a title\n\nWords.\n".into();
    let mut t = T::open(cx, h);
    t.show_doc(SHORT);
    let tree = t.read(|v| v.focus_handle().clone());
    t.toggle();
    assert!(t.drawn("docs-contents-empty"));
    t.cx.update(|window, _| assert!(tree.is_focused(window), "the tree has it"));
    let editor = t.the_editor();
    t.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(true, window, cx)));
    t.toggle();
    assert!(!t.drawn(PANEL));
    t.cx.update(|window, cx| {
        assert!(gpui::Focusable::focus_handle(editor.read(cx), cx).is_focused(window), "the document has it");
    });
}

/// A long list scrolls by itself, and a narrow pane keeps room for the text.
#[gpui::test]
fn the_panel_fits_the_pane(cx: &mut TestAppContext) {
    use gpui::{px, size};
    let mut h = hub();
    h.entries.get_mut(LONG).unwrap().2 = document(60);
    let mut t = T::open(cx, h);
    t.show_doc(LONG);
    for width in [1400.0, 620.0] {
        t.cx.simulate_resize(size(px(width), px(500.0)));
        t.draw();
        let (main, panel) = (t.bounds("docs-main").unwrap(), t.bounds(PANEL).unwrap());
        let body = t.bounds("docs-doc-body").unwrap();
        assert_eq!((panel.right(), panel.bottom()), (main.right(), main.bottom()), "{width}");
        assert_eq!(body.right(), panel.left(), "{width}");
        assert!(panel.size.width.as_f32() <= contents::WIDTH && panel.size.width < body.size.width, "{width}: {panel:?}");
        // It scrolls: the last entry is past its bottom, and a wheel over it
        // brings that in.
        let at = panel.center();
        assert!(panel.right().as_f32() <= width, "{width}: it's in the window: {panel:?}");
        assert!(!t.drawn("docs-contents-entry-59"), "{width}: it's past the bottom");
        t.cx.simulate_event(gpui::ScrollWheelEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-5000.0))),
            ..Default::default()
        });
        t.draw();
        let last = t.bounds("docs-contents-entry-59").unwrap_or_else(|| panic!("{width}: the last entry shows in {panel:?}"));
        assert!(last.top() > panel.top() && last.bottom() <= panel.bottom(), "{width}: {last:?} in {panel:?}");
        assert!(!t.drawn("docs-contents-entry-0"), "{width}: the first is past the top");
        t.cx.simulate_event(gpui::ScrollWheelEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(5000.0))),
            ..Default::default()
        });
        t.draw();
    }
}
