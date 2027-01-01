//! The Documentation in the window (`docs-desktop-tree`): its nav row sits after
//! Issues with the open book; showing it pushes its tree into the leading
//! column in the sidebar's place (the push Settings and the task panels
//! use) with the document area beside it, and ‹ or Esc in the tree pops back
//! to the view it was opened over, the sidebar's keys again. Its open
//! folders and document are remembered with the project's view state.
//!
//! The window is the smoke test's headless one ([`Harness`]) with an
//! injected clock; the Documentation asks a fake hub ([`DocsPorts`]).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::TestAppContext;

use super::smoke::Harness;
use super::*;
use crate::views::column_swap::SLIDE;
use crate::views::sidebar_reveal::REVEAL;
use crate::views::docs::tests::{ask_of, FakeHub};
use crate::views::docs::DocsPorts;
use crate::views::workspace::tests::fake_deps as fake_workspace_deps;

/// The focus keys between the column and the content pane (`docs-ctrl-l`).
#[path = "app_docs_focus_tests.rs"]
mod focus_keys;

/// Find in the open document (`docs-find-in-page`).
#[path = "app_docs_find_tests.rs"]
mod find_keys;

/// Print (`print-documents`), over the Documentation's fixture.
#[path = "app_print_tests.rs"]
mod print;

struct W {
    h: Harness,
    now: Rc<Cell<Instant>>,
    hub: Arc<Mutex<FakeHub>>,
}

impl W {
    fn open(cx: &mut TestAppContext) -> W {
        cx.update(|cx| cx.set_global(TerminalSettings::default()));
        let hub = Arc::new(Mutex::new(FakeHub::sample()));
        let ports = DocsPorts {
            ask: ask_of(&hub),
            store: shelbi_app::settings::store::Disk::store("alpha"),
        };
        cx.update(|cx| cx.set_global(ports));
        let mut h = Harness::open(cx);
        let now = Rc::new(Cell::new(Instant::now()));
        let n = now.clone();
        h.window.update(&mut h.cx, |w, _| {
            w.clock = Rc::new(move || n.get());
            w.reduce_motion = Rc::new(|| false);
            w.client.set_view(View::Issues);
            // The nav with Documentation on (Settings ▸ Navigation; it is off
            // by default, and the smoke fixture's predates the row).
            w.model.nav = shelbi_app::view::nav_items(&[
                shelbi_core::NavView::Orchestrator,
                shelbi_core::NavView::Issues,
                shelbi_core::NavView::Docs,
                shelbi_core::NavView::Changelog,
            ]);
        });
        h.focus_window();
        // Only an active window is told of its focus changing.
        h.cx.update(|window, _| window.activate_window());
        h.cx.run_until_parked();
        h.take_calls();
        W { h, now, hub }
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut ShelbiWindow, &mut Window, &mut Context<ShelbiWindow>) -> R) -> R {
        let window = self.h.window.clone();
        let r = self.h.cx.update(|win, cx| window.update(cx, |w, cx| f(w, win, cx)));
        self.h.cx.run_until_parked();
        r
    }

    fn read<R>(&self, f: impl FnOnce(&ShelbiWindow, &App) -> R) -> R {
        self.h.window.read_with(&self.h.cx, f)
    }

    fn settle(&mut self) {
        self.h.draw();
        self.now.set(self.now.get() + SLIDE.max(REVEAL) + Duration::from_millis(1));
        self.h.draw();
        if self.update(|w, _, _| w.land_card()) {
            self.h.draw();
        }
    }

    /// Show the Documentation as its nav row does (the tap records commands, so the
    /// view is shown directly).
    fn show_docs(&mut self) {
        self.update(|w, window, cx| w.perform(HostCall::ShowView(View::Docs), window, cx));
        self.settle();
    }

    fn drawn(&mut self, selector: &'static str) -> bool {
        self.h.cx.debug_bounds(selector).is_some()
    }

    /// Whether the keyboard is in the Documentation's `part`, and it knows.
    fn has_keys(&mut self, part: DocsKeys) -> bool {
        self.update(|w, window, cx| docs_has_keys(w, part, window, cx))
    }

    /// Give the tree the keyboard, as a press on a row does.
    fn focus_tree(&mut self) {
        self.update(|w, window, cx| w.docs.clone().unwrap().update(cx, |v, cx| v.focus_tree(window, cx)));
    }

    /// Open the README and put the cursor in it.
    fn write_in_the_readme(&mut self) {
        self.update(|w, window, cx| {
            w.docs.clone().unwrap().update(cx, |v, cx| v.open_doc("README.md", window, cx));
        });
        self.settle();
        self.update(|w, window, cx| {
            let editor = w.docs.as_ref().unwrap().read(cx).doc_editor().expect("the editor shows");
            editor.update(cx, |e, cx| e.focus_at(true, window, cx));
        });
        self.settle();
        assert!(self.has_keys(DocsKeys::Document));
    }
}

/// Whether the keyboard is in `part` of `w`'s Documentation, and it knows.
pub(super) fn docs_has_keys(w: &ShelbiWindow, part: DocsKeys, window: &Window, cx: &App) -> bool {
    let docs = w.docs.as_ref().expect("the docs").read(cx);
    let handle = match part {
        DocsKeys::Search => docs.search_focus(cx),
        DocsKeys::Tree => docs.focus_handle().clone(),
        DocsKeys::Document => match docs.doc_editor() {
            Some(editor) => gpui::Focusable::focus_handle(editor.read(cx), cx),
            None => return false,
        },
    };
    handle.is_focused(window) && docs.keys() == part
}

/// Clicking Documentation, ⌘D and the palette's Documentation each start in
/// Search: on the first open, while it's still reading its tree, on later
/// ones, and on one already showing.
#[gpui::test]
fn opening_the_docs_starts_in_search(cx: &mut TestAppContext) {
    let chord = if crate::keys::MAC { "cmd-d" } else { "ctrl-shift-d" };
    for how in ["click", "chord", "palette"] {
        let mut w = W::open(cx);
        w.update(|w, _, _| w.tap = None);
        w.settle();
        let open = |w: &mut W| match how {
            "click" => w.h.click_selector("sidebar-nav-Documentation"),
            "chord" => w.h.key(chord),
            _ => {
                w.h.key("ctrl-space");
                w.h.draw();
                let label = w.h.palette_label("view:docs");
                w.h.cx.simulate_input(&label);
                w.h.draw();
                let (selected, at) = w.h.palette_position("view:docs");
                for _ in selected..at {
                    w.h.key("down");
                }
                w.h.key("enter");
            }
        };
        open(&mut w);
        assert_eq!(w.read(|w, _| w.client.view().clone()), View::Docs, "{how}");
        // On its way in, and landed.
        w.h.draw();
        assert!(w.has_keys(DocsKeys::Search), "{how}: pushing in");
        w.settle();
        assert!(w.has_keys(DocsKeys::Search), "{how}: first open");
        w.h.cx.simulate_input("aware");
        w.settle();
        assert!(w.drawn("docs-row-Plans/awareness-v2.md") && !w.drawn("docs-row-README.md"), "{how}");
        w.h.key("escape");
        w.h.key("escape");
        w.settle();
        assert_eq!(w.read(|w, _| w.client.view().clone()), View::Issues, "{how}: back");
        w.h.focus_window();
        open(&mut w);
        w.settle();
        assert!(w.has_keys(DocsKeys::Search), "{how}: again");
        if how != "click" {
            w.write_in_the_readme();
            open(&mut w);
            w.settle();
            assert!(w.has_keys(DocsKeys::Search), "{how}: while it shows");
        }
    }
}

/// The docs still being read hold the keyboard at the tree, then Search has
/// it, unless something else took it meanwhile.
#[gpui::test]
fn search_takes_the_keyboard_once_the_docs_are_read(cx: &mut TestAppContext) {
    for palette in [false, true] {
        let mut w = W::open(cx);
        w.settle();
        w.update(|w, window, cx| {
            w.perform(HostCall::ShowView(View::Docs), window, cx);
            let docs = w.docs.clone().unwrap();
            // Before any answer: nothing has run since.
            assert!(docs.read(cx).focus_handle().is_focused(window));
            if palette {
                w.open_palette(window, cx);
            }
        });
        w.settle();
        if palette {
            assert!(!w.has_keys(DocsKeys::Search), "the palette keeps it");
            w.h.key("escape");
            w.settle();
        }
        assert!(w.has_keys(DocsKeys::Search), "palette: {palette}");
    }
}

/// The palette, Settings and a dialog give the keyboard back to the part of
/// the Documentation that had it.
#[gpui::test]
fn what_opens_over_the_docs_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.update(|w, _, _| w.tap = None);
    w.show_docs();
    for part in [DocsKeys::Search, DocsKeys::Tree, DocsKeys::Document] {
        match part {
            DocsKeys::Search => {}
            DocsKeys::Tree => w.focus_tree(),
            DocsKeys::Document => w.write_in_the_readme(),
        }
        w.settle();
        assert!(w.has_keys(part), "{part:?}");
        w.h.key("ctrl-space");
        w.settle();
        assert!(w.h.overlay_open());
        w.h.key("escape");
        w.settle();
        assert!(!w.h.overlay_open() && w.has_keys(part), "{part:?}: the palette");
        w.update(|w, window, cx| w.open_feedback(window, cx));
        w.settle();
        w.update(|w, window, cx| w.close_feedback(window, cx));
        w.settle();
        assert!(w.has_keys(part), "{part:?}: a dialog");
        w.update(|w, window, cx| w.open_settings(None, window, cx));
        w.settle();
        w.update(|w, window, cx| w.leave_settings(window, cx));
        w.settle();
        assert!(w.has_keys(part), "{part:?}: Settings");
    }
}

#[gpui::test]
fn the_docs_row_sits_after_issues_with_the_open_book(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.settle();
    let issues = w.h.cx.debug_bounds("sidebar-nav-Issues").expect("Issues' row");
    let docs = w.h.cx.debug_bounds("sidebar-nav-Documentation").expect("the Documentation's row");
    let changelog = w.h.cx.debug_bounds("sidebar-nav-Changelog").expect("the Changelog's row");
    assert!(issues.bottom() <= docs.top() && docs.bottom() <= changelog.top());
    assert_eq!(crate::views::sidebar::nav_icon(&View::Docs), crate::assets::icons::BOOK_OPEN);
    // A click on it runs Show Documentation, as the other rows run theirs.
    w.h.click_selector("sidebar-nav-Documentation");
    assert!(w.h.take_calls().contains(&HostCall::ShowView(View::Docs)));
}

#[gpui::test]
fn showing_the_docs_pushes_its_tree_and_back_pops_it(cx: &mut TestAppContext) {
    for leave in ["back", "escape"] {
        let mut w = W::open(cx);
        w.settle();
        let column_w = w.h.cx.debug_bounds("leading-column").expect("the column").size.width;
        w.show_docs();
        assert_eq!(w.read(|w, _| w.column.target()), Occupant::Docs, "{leave}");
        assert!(w.drawn("column-docs") && w.drawn("docs-sidebar"), "{leave}");
        assert!(!w.drawn("sidebar"), "{leave}: the app sidebar is out of the column");
        assert_eq!(w.h.cx.debug_bounds("leading-column").unwrap().size.width, column_w);
        assert!(w.drawn("docs-main") && w.drawn("docs-row-Plans"), "{leave}");
        assert!(w.has_keys(DocsKeys::Search), "{leave}");
        w.h.key("down");
        let selected = w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).tree().selected_path().map(str::to_string));
        assert_eq!(selected.as_deref(), Some("Plans/Archive"), "{leave}");

        if leave == "back" {
            w.h.click_selector("docs-back");
        } else {
            w.h.key("escape");
        }
        w.settle();
        assert_eq!(w.h.take_calls(), vec![HostCall::ShowView(View::Issues)], "{leave}");
        assert!(w.drawn("sidebar") && !w.drawn("column-docs"), "{leave}: the app sidebar is back");
        assert_eq!(w.read(|w, _| w.client.focus()), Focus::Sidebar, "{leave}");
    }
}

#[gpui::test]
fn leaving_the_docs_stops_its_reads_and_its_state_is_remembered(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.show_docs();
    w.update(|w, window, cx| {
        let docs = w.docs.clone().unwrap();
        docs.update(cx, |v, cx| v.reveal("Plans/Archive/old.md", window, cx));
    });
    let (_, state) = w.read(|w, cx| w.view_state_to_save(cx)).expect("a view state");
    assert_eq!(state.view.as_deref(), Some("docs"));
    assert_eq!(state.docs_document.as_deref(), Some("Plans/Archive/old.md"));
    assert!(state.docs_expanded.contains(&"Plans/Archive".to_string()), "{:?}", state.docs_expanded);
    w.update(|w, window, cx| w.perform(HostCall::ShowView(View::Issues), window, cx));
    assert!(!w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).is_shown()));

    // A Documentation built from a saved state opens where it was left.
    w.update(|w, _, _| {
        w.docs = None;
        w.docs_saved = DocsLeft {
            expanded: vec!["Plans".into(), "Plans/Archive".into()],
            document: Some("Plans/Archive/old.md".into()),
            ..DocsLeft::default()
        };
    });
    w.show_docs();
    let open = w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).open_path().map(str::to_string));
    assert_eq!(open.as_deref(), Some("Plans/Archive/old.md"));
    assert!(w.drawn("docs-breadcrumb"));
    assert!(w.hub.lock().unwrap().entries.contains_key("Plans/Archive/old.md"));
}

/// A table of contents shown by hand comes back with a page built again (a
/// tab closed and opened) while the app runs. None of it is in the saved view
/// state, so after a relaunch the document decides again.
#[gpui::test]
fn a_shown_table_of_contents_ends_with_the_app(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.show_docs();
    w.write_in_the_readme();
    let saved = |w: &W| serde_json::to_value(w.read(|w, cx| w.view_state_to_save(cx)).expect("a view state").1).unwrap();
    let before = saved(&w);
    assert!(!w.drawn("docs-contents"), "it has no headings");
    w.h.click_selector("docs-contents-toggle");
    w.settle();
    assert!(w.drawn("docs-contents"));
    assert_eq!(saved(&w), before, "nothing of it is saved");
    assert!(w.has_keys(DocsKeys::Document), "and the document keeps the keyboard");

    for relaunched in [false, true] {
        w.update(|w, window, cx| {
            if relaunched {
                cx.remove_global::<crate::views::docs::contents::Shown>();
            }
            w.perform(HostCall::ShowView(View::Issues), window, cx);
            w.docs = None;
            w.docs_saved = DocsLeft { document: Some("README.md".into()), ..DocsLeft::default() };
        });
        w.show_docs();
        w.settle();
        assert!(w.drawn("docs-contents-toggle"));
        assert_eq!(w.drawn("docs-contents"), !relaunched, "relaunched: {relaunched}");
    }
}

#[gpui::test]
fn the_first_run_asks_where_the_docs_live_then_sets_them_up(cx: &mut TestAppContext) {
    use crate::views::workflows_state::tests::Home;
    let _home = Home::with_project("docs-setup", "alpha");
    let mut w = W::open(cx);
    {
        let mut hub = w.hub.lock().unwrap();
        hub.status = Some(shelbi_app::docs::DocsStatus::not_set_up());
    }
    w.show_docs();
    for _ in 0..3 {
        w.h.cx.run_until_parked();
        w.settle();
    }
    // The intro, then the question: nothing set up on the way.
    assert!(w.drawn("docs-setup-intro"));
    assert!(w.has_keys(DocsKeys::Tree), "there is no Search to start in");
    w.h.click_selector("docs-setup-get-started");
    w.settle();
    assert!(w.drawn("docs-setup-choose") && w.drawn("docs-setup-branch") && w.drawn("docs-setup-folder"));
    assert!(w.drawn("docs-setup-state"));
    assert!(shelbi_state::load_project("alpha").unwrap().docs.is_none());
    assert!(!w.hub.lock().unwrap().asked.contains(&shelbi_app::docs::DocsRequest::Init));

    // A bad branch shows its error and holds the button.
    let onboarding = w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).onboarding()).expect("the first run");
    let branch = w.read(|_, cx| onboarding.read(cx).input(shelbi_core::DocsSource::Branch).unwrap().clone());
    w.update(|_, window, cx| branch.update(cx, |s, cx| s.set_value("bad name".to_string(), window, cx)));
    // A value set in code sends no Change: type a character to send one.
    w.h.click_selector("docs-setup-branch-field");
    w.h.cx.simulate_keystrokes("x");
    w.settle();
    assert!(w.drawn("docs-setup-branch-field-error"));
    assert!(!w.read(|_, cx| onboarding.read(cx).state().can_set_up()));
    w.update(|_, window, cx| branch.update(cx, |s, cx| s.set_value("team/doc".to_string(), window, cx)));
    w.h.cx.simulate_keystrokes("s");
    w.settle();
    assert!(!w.drawn("docs-setup-branch-field-error"));

    // The hub sets it up as Init's answer says.
    {
        let hub = w.hub.clone();
        let ask: shelbi_app::settings::docs::Ask = Arc::new(move |req: shelbi_app::docs::DocsRequest| {
            let mut h = hub.lock().unwrap();
            if matches!(req, shelbi_app::docs::DocsRequest::Init) {
                let mut s = FakeHub::sample().status.unwrap();
                s.set_up = true;
                h.status = Some(s);
            }
            h.answer_for_test(req)
        });
        w.update(|w, _, cx| {
            w.docs.as_ref().unwrap().update(cx, |v, cx| v.set_ask_for_test(ask, cx));
        });
    }
    w.h.click_selector("docs-setup-button");
    for _ in 0..4 {
        w.h.cx.run_until_parked();
        w.settle();
    }
    let block = shelbi_state::load_project("alpha").unwrap().docs.expect("the docs: block");
    assert_eq!(
        (block.source, block.branch.as_deref()),
        (shelbi_core::DocsSource::Branch, Some("team/docs"))
    );
    assert!(w.hub.lock().unwrap().asked.contains(&shelbi_app::docs::DocsRequest::Init));
    assert!(!w.drawn("docs-setup"), "the tree takes over once it's set up");
    assert!(w.drawn("docs-row-Plans"));
    let open = w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).open_path().map(str::to_string));
    assert_eq!(open.as_deref(), Some("README.md"), "the README opens");
}

#[gpui::test]
fn a_docs_link_runs_open_doc(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.settle();
    w.update(|_, window, cx| {
        crate::links::open("docs:Plans/awareness-v2.md", window, cx);
    });
    assert_eq!(w.h.take_calls(), [HostCall::OpenDoc("Plans/awareness-v2.md".into())]);
    // A task body written before the rename links with `wiki:`: the same.
    w.update(|_, window, cx| {
        crate::links::open("wiki:Plans/awareness-v2.md", window, cx);
    });
    assert_eq!(w.h.take_calls(), [HostCall::OpenDoc("Plans/awareness-v2.md".into())]);
}

/// The modifier a click opens a link with (⌘ on a Mac, Ctrl elsewhere).
fn link_click() -> gpui::Modifiers {
    if crate::keys::MAC {
        gpui::Modifiers::command()
    } else {
        gpui::Modifiers::control()
    }
}

/// A document of relative links, opened in the Documentation's editor.
const AUTH: &str = "# Auth\n\nSee [Setup](../Guides/setup.md), [Notes](notes.md), [My plan](My%20plan.md), [Escape](../../etc/passwd) and [Site](https://example.com/a).\n";

#[gpui::test]
fn a_relative_link_in_a_document_opens_its_target_in_the_docs(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.hub.lock().unwrap().entries.insert("Plans/auth.md".into(), (false, "Auth".into(), AUTH.into()));
    w.show_docs();
    w.update(|w, window, cx| {
        w.docs.clone().unwrap().update(cx, |v, cx| v.open_doc("Plans/auth.md", window, cx));
    });
    w.settle();
    w.h.take_calls();
    let editor = w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).doc_editor()).expect("the editor shows");
    let at = |w: &mut W, text: &str| {
        w.h.draw();
        let src = AUTH.find(&format!("[{text}]")).unwrap() + 2;
        editor.read_with(&w.h.cx, |e, _| e.point_of(src)).expect("painted")
    };
    let click = |w: &mut W, text: &str, mods: gpui::Modifiers| {
        let p = at(w, text);
        w.h.cx.simulate_click(p, mods);
        w.h.cx.run_until_parked();
        w.h.take_calls()
    };

    // A plain click edits: it puts the caret in the link, opening nothing.
    assert_eq!(click(&mut w, "Setup", gpui::Modifiers::none()), []);
    // With the link modifier: up a folder, the same folder, an escaped name.
    assert_eq!(click(&mut w, "Setup", link_click()), [HostCall::OpenDoc("Guides/setup.md".into())]);
    assert_eq!(click(&mut w, "Notes", link_click()), [HostCall::OpenDoc("Plans/notes.md".into())]);
    assert_eq!(click(&mut w, "My plan", link_click()), [HostCall::OpenDoc("Plans/My plan.md".into())]);

    // Out of the docs: nothing opens, here or in the system; a toast says so.
    assert_eq!(click(&mut w, "Escape", link_click()), []);
    assert_eq!(w.h.cx.opened_url(), None, "no file beside the docs is opened");
    assert_eq!(
        w.read(|w, cx| w.toast_showing(cx)),
        Some(shelbi_app::toast::Toast::link_outside_docs("../../etc/passwd"))
    );

    // A web link still opens in the browser.
    assert_eq!(click(&mut w, "Site", link_click()), []);
    assert_eq!(w.h.cx.opened_url().as_deref(), Some("https://example.com/a"));
}

#[gpui::test]
fn a_relative_link_to_no_document_says_its_missing(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.show_docs();
    // The Documentation reads it from the hub, which has no such document.
    w.update(|w, window, cx| w.perform(HostCall::OpenDoc("Guides/setup.md".into()), window, cx));
    for _ in 0..3 {
        w.h.cx.run_until_parked();
        w.settle();
    }
    let (open, notice) = w.read(|w, cx| {
        let v = w.docs.as_ref().unwrap().read(cx);
        (v.open_path().map(str::to_string), v.notice().map(str::to_string))
    });
    assert_ne!(open.as_deref(), Some("Guides/setup.md"));
    assert_eq!(notice.as_deref(), Some("There's no Guides/setup.md in these docs."));
    assert!(w.drawn("docs-notice"));
}

#[gpui::test]
fn open_doc_shows_the_docs_at_the_document(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.settle();
    // From another view: the Documentation view is built, then its tree read, and the
    // document opens once it is.
    w.update(|w, window, cx| w.perform(HostCall::OpenDoc("Plans/Archive/old.md".into()), window, cx));
    for _ in 0..3 {
        w.h.cx.run_until_parked();
        w.settle();
    }
    assert_eq!(w.read(|w, _| w.client.view().clone()), View::Docs);
    let (open, selected) = w.read(|w, cx| {
        let v = w.docs.as_ref().unwrap().read(cx);
        (v.open_path().map(str::to_string), v.tree().selected_path().map(str::to_string))
    });
    assert_eq!(open.as_deref(), Some("Plans/Archive/old.md"));
    assert_eq!(selected.as_deref(), Some("Plans/Archive/old.md"), "its folder opens to show it");
    assert!(w.drawn("docs-doc-body"));
    // Again while it shows: straight there.
    w.update(|w, window, cx| w.perform(HostCall::OpenDoc("README.md".into()), window, cx));
    w.settle();
    let open = w.read(|w, cx| w.docs.as_ref().unwrap().read(cx).open_path().map(str::to_string));
    assert_eq!(open.as_deref(), Some("README.md"));
}

#[gpui::test]
fn the_palette_finds_docs_documents_by_title_and_text(cx: &mut TestAppContext) {
    use shelbi_app::overlay::palette_search::SearchFilter;
    let mut w = W::open(cx);
    w.settle();
    w.h.focus_window();
    w.h.key("ctrl-space");
    w.h.draw();
    // A title.
    w.h.key("o p e n c o d e");
    w.h.draw();
    let docs = w.h.palette(|p| p.chips().iter().find(|c| c.filter == SearchFilter::Docs).map(|c| c.count));
    assert_eq!(docs, Some(1));
    assert!(w.drawn("palette-heading-Documentation"));
    assert!(w.drawn("palette-docs-Plans/opencode-integration.md"));
    w.h.click_selector("palette-docs-Plans/opencode-integration.md");
    assert!(!w.h.overlay_open());
    assert_eq!(w.h.take_calls(), [HostCall::OpenDoc("Plans/opencode-integration.md".into())]);

    // The text: a line no title holds.
    w.hub.lock().unwrap().entries.get_mut("README.md").unwrap().2 = "# Read me\n\nThe merge flow, step by step.\n".into();
    w.h.key("ctrl-space");
    w.h.draw();
    w.h.key("s t e p space b y");
    w.h.draw();
    let detail = w.h.palette(|p| {
        p.rows()
            .iter()
            .find_map(|r| match r.item() {
                Some(shelbi_app::overlay::palette_search::ResultItem::Docs(h)) => Some((h.path.clone(), h.detail.clone())),
                _ => None,
            })
    });
    assert_eq!(detail, Some(("README.md".to_string(), "Documentation · The merge flow, step by step.".to_string())));
}

/// The docs' tree is the nav: dark while it has the keys, its search field
/// included; the document beside it dark otherwise (`focus-background`).
#[gpui::test]
fn the_tree_is_dark_while_it_has_the_keys(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.update(|w, window, cx| w.perform(HostCall::ShowView(View::Docs), window, cx));
    w.settle();
    w.focus_tree();
    w.settle();
    assert!(w.read(|w, _| w.nav_is_dark()), "the tree");
    // The docs' own find key, not an app chord (those are Ctrl+Shift on Linux).
    w.h.key(if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" });
    w.settle();
    w.settle();
    let in_filter = w.update(|w, window, cx| {
        let docs = w.docs.clone().expect("the docs");
        let tree = docs.read(cx).focus_handle().clone();
        !tree.is_focused(window) && tree.contains_focused(window, cx)
    });
    assert!(in_filter, "⌘F types in the tree's search");
    assert!(w.read(|w, _| w.nav_is_dark()), "its search field");
    w.h.focus_window();
    w.settle();
    assert!(!w.read(|w, _| w.nav_is_dark()), "the keys left the tree");
}

/// The shown project's tab renamed with the tree focused: the tree stays dark
/// and has the keyboard again after (`rename-shell-tabs`), by a double click
/// and by the tab's menu.
#[gpui::test]
fn renaming_the_tab_leaves_the_tree_dark_and_focused(cx: &mut TestAppContext) {
    let mut w = W::open(cx);
    w.show_docs();
    w.update(|w, window, _| {
        w.reduce_motion = Rc::new(|| true);
        window.activate_window();
    });
    let id = w.read(|w, _| w.shown_id());
    for menu in [false, true] {
        for close in ["enter", "escape"] {
            w.focus_tree();
            w.settle();
            let tree = w.update(|w, window, cx| {
                // As the bar's events say it.
                if menu {
                    w.sidebar_event(sidebar::SidebarEvent::OpenTabMenu(id.clone(), NamePlace::Tab), window, cx);
                }
                w.docs.as_ref().unwrap().read(cx).focus_handle().clone()
            });
            w.settle();
            w.update(|w, window, cx| w.sidebar_event(sidebar::SidebarEvent::RenameTab(id.clone(), NamePlace::Tab), window, cx));
            // The second frame would take a field it doesn't know for the main area's.
            w.settle();
            w.settle();
            assert!(w.read(|w, _| w.renaming() && w.nav_is_dark()), "by its menu: {menu}, editing");
            w.h.key(close);
            w.settle();
            assert!(!w.read(|w, _| w.renaming()));
            assert!(w.update(|_, window, _| tree.is_focused(window)), "by its menu: {menu}, {close}: the tree has the keys");
            assert!(w.read(|w, _| w.nav_is_dark()), "by its menu: {menu}, {close}");
        }
    }
}

/// ⌘ tapped twice while typing in a document opens the machine switcher's
/// menu, and again gives the document the keyboard back (`double-tap-cmd`).
#[gpui::test]
fn a_double_tap_of_command_works_from_a_document(cx: &mut TestAppContext) {
    super::places::hold_tap_clock(cx);
    let mut w = W::open(cx);
    w.h.hold_a_remote();
    w.update(|w, window, cx| {
        w.tap = None;
        w.observe_places(window, cx);
        w.perform(HostCall::OpenDoc("README.md".into()), window, cx);
    });
    for _ in 0..3 {
        w.h.cx.run_until_parked();
        w.settle();
    }
    w.update(|w, window, cx| {
        let editor = w.docs.as_ref().unwrap().read(cx).doc_editor().expect("the editor shows");
        editor.update(cx, |e, cx| e.focus_at(true, window, cx));
    });
    w.settle();
    let document = w.update(|_, window, cx| window.focused(cx)).expect("the document has the keyboard");
    assert!(!w.update(|w, window, _| w.focus_handle.is_focused(window)));
    let double = |w: &mut W| {
        for held in [gpui::Modifiers::command(), gpui::Modifiers::none()].repeat(2) {
            w.h.cx.simulate_modifiers_change(held);
        }
        w.settle();
    };
    double(&mut w);
    assert_eq!(w.read(|w, _| w.switcher.is_open()), crate::keys::MAC);
    double(&mut w);
    assert!(!w.read(|w, _| w.switcher.is_open()));
    assert!(w.update(|_, window, _| document.is_focused(window)), "the document has it back");
}

// --- The page's background (`docs-background`) ---

/// The Documentation sits on the background Issues and the Orchestrator sit
/// on: in light and dark, at every contrast, with the focus in the main area
/// or beside it, and in a translucent window. Only the contrast tells the
/// canvas from the terminals' own background, which the page once painted.
#[gpui::test]
fn the_docs_sit_on_the_other_pages_background(cx: &mut TestAppContext) {
    use shelbi_app::theme::resolve::ClientTheme;
    use shelbi_app::theme::{ThemeChoice, ThemePreference};
    use surface_host::painted;

    // Roadster Light's canvas is white at any contrast; Latte's moves.
    let latte = ThemeChoice::parse("catppuccin-latte").expect("a palette");
    let settings = [
        (ClientTheme::roadster(ThemePreference::Dark), gpui::WindowAppearance::Dark),
        (ClientTheme::roadster(ThemePreference::Light), gpui::WindowAppearance::Light),
        (
            ClientTheme::roadster(ThemePreference::Light).with_slot(shelbi_app::theme::Appearance::Light, latte),
            gpui::WindowAppearance::Light,
        ),
    ];
    let mut themes = Vec::new();
    for (setting, system) in settings {
        for contrast in [0, 50, 100] {
            for opacity in [1.0, 0.8] {
                themes.push(Theme::resolve_in(None, setting, contrast, system).with_opacity(opacity));
            }
        }
    }
    let told_apart = |t: &&Theme| !painted::same(t.canvas, t.terminal_canvas());
    assert_eq!(themes.iter().filter(told_apart).count(), 8, "Dark's and Latte's, at 50 and 100%");

    let mut w = W::open(cx);
    // The Orchestrator's chat, its session faked.
    let (sessions, _, _) = fake_workspace_deps();
    w.update(|w, _, _| w.chat_deps = Some(sessions.sessions.clone()));
    w.show_docs();
    w.write_in_the_readme();
    // What each page paints at one spot of the main area, clear of what it
    // draws there, on each theme: every coat, lowest first.
    let mut coats = |view: View, on_nav: bool| -> Vec<Vec<gpui::Hsla>> {
        w.update(|w, window, cx| w.perform(HostCall::ShowView(view.clone()), window, cx));
        w.settle();
        w.update(|w, window, cx| match on_nav {
            true => w.focus_sidebar(window, cx),
            // The docs' tree is in the column: the document is what the main
            // area has.
            false if view == View::Docs => {
                let editor = w.docs.as_ref().unwrap().read(cx).doc_editor().expect("the README is open");
                editor.update(cx, |e, cx| e.focus_at(true, window, cx));
            }
            false => w.focus_main(window, cx),
        });
        w.settle();
        assert_eq!(w.read(|w, _| w.nav_is_dark()), on_nav, "{view:?}");
        let column = w.h.cx.debug_bounds("leading-column").expect("the column shows");
        // Past the column and the gap beside it, over the card's corner.
        let at = gpui::point(column.right() + px(16.0), column.bottom() - px(24.0));
        themes
            .iter()
            .map(|theme| {
                w.h.cx.update(|_, cx| crate::theme::install(*theme, cx));
                w.h.draw();
                w.h.cx.update(|window, _| painted::coats(window, at))
            })
            .collect()
    };
    for on_nav in [false, true] {
        let docs = coats(View::Docs, on_nav);
        for (theme, docs) in themes.iter().zip(&docs).filter(|(t, _)| !t.translucent()) {
            let want = if on_nav { theme.sidebar } else { theme.canvas };
            assert!(painted::same(*docs.last().expect("painted"), want), "{docs:?}, not {want:?}");
        }
        for page in [View::Issues, View::Session("orch".into())] {
            for ((theme, docs), other) in themes.iter().zip(&docs).zip(coats(page.clone(), on_nav)) {
                let at = format!("{page:?} at {}%, opacity {}, the nav focused: {on_nav}", theme.contrast(), theme.opacity());
                // Glass shows every coat; an opaque window the last.
                let shown = |coats: &[gpui::Hsla]| coats[if theme.translucent() { 0 } else { coats.len() - 1 }..].to_vec();
                let (docs, other) = (shown(docs), shown(&other));
                let same = docs.len() == other.len() && docs.iter().zip(&other).all(|(a, b)| painted::same(*a, *b));
                assert!(same, "{at}: {docs:?}, not {other:?}");
            }
        }
    }
}
