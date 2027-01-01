//! The Documentation's open document (`docs-desktop-document`): opened from the tree it
//! is the in-place editor; typing saves through the hub once it pauses (at
//! once on ⌘S); the hub's changes reload a clean document and hold for the
//! changed-elsewhere bar on a dirty one; the toolbar says who changed it
//! last and its ⋯ copies the path and lists the history.

use std::time::Duration;

use gpui::TestAppContext;
use shelbi_app::docs::{Author, DocsCommit, DocsRequest, SaveKind};
use shelbi_app::docs_document::SAVE_AFTER;
use shelbi_app::docs_sub::{DocsMove, DocsWake};

use super::doc::{DocAction, BODY_LINE_HEIGHT};
use crate::elements::terminal::metrics::DEFAULT_FONT_SIZE;
use crate::elements::terminal::settings::TerminalSettings;
use crate::theme::style::Type;
use super::tests::{FakeHub, T};

const DOC: &str = "Plans/awareness-v2.md";

impl T {
    /// Open `DOC` from the tree, as a click on its row does.
    fn open_doc(&mut self) {
        self.update(|v, window, cx| v.open_doc(DOC, window, cx));
        self.asked();
    }

    fn text(&mut self) -> String {
        let editor = self.read(|v| v.doc_editor()).expect("the editor shows");
        editor.read_with(&self.cx, |e, _| e.text().to_string())
    }

    /// Put the keys in the editor, the caret at the end, and type `text`.
    fn type_at_end(&mut self, text: &str) {
        let editor = self.read(|v| v.doc_editor()).expect("the editor shows");
        self.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(true, window, cx)));
        self.frame();
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    /// Draw a frame (the input method follows the keys at the next one).
    fn frame(&mut self) {
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
        self.cx.run_until_parked();
    }

    /// Let the save debounce run out.
    fn pause(&mut self) {
        self.cx.executor().advance_clock(SAVE_AFTER + Duration::from_millis(50));
        self.cx.run_until_parked();
    }

    fn writes(&mut self) -> Vec<(String, String)> {
        self.asked()
            .into_iter()
            .filter_map(|r| match r {
                DocsRequest::Write { path, content, by, .. } => {
                    assert_eq!(by, Author::Person);
                    Some((path, content))
                }
                _ => None,
            })
            .collect()
    }

    fn hub_text(&self, path: &str) -> String {
        self.hub.lock().unwrap().entries[path].2.clone()
    }

    /// Someone else rewrites `DOC` on the hub, which announces it.
    fn change_elsewhere(&mut self, text: &str, source: &str) {
        self.hub.lock().unwrap().entries.get_mut(DOC).unwrap().2 = text.to_string();
        let wake = DocsWake::Changed {
            paths: vec![DOC.into()],
            source: source.into(),
            moves: Vec::new(),
        };
        self.update(|v, window, cx| v.woke(vec![wake], window, cx));
    }
}

fn commit(by: Option<Author>, author: &str, date: &str, subject: &str) -> DocsCommit {
    DocsCommit {
        sha: "0123456789abcdef".into(),
        author: author.into(),
        date: date.into(),
        subject: subject.into(),
        paths: vec![DOC.into()],
        by,
    }
}

#[gpui::test]
fn a_document_opens_in_the_editor_and_typing_saves_through_the_hub(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    assert!(t.drawn("docs-doc-body"));
    assert!(t.drawn("docs-breadcrumb"));
    assert_eq!(t.text(), "# Awareness v2\n\nBody of Plans/awareness-v2.md.\n");

    t.type_at_end(" More.");
    assert!(t.writes().is_empty(), "nothing saves while the typing goes on");
    t.pause();
    let want = "# Awareness v2\n\nBody of Plans/awareness-v2.md. More.\n";
    assert_eq!(t.writes(), [(DOC.to_string(), want.to_string())]);
    assert_eq!(t.hub_text(DOC), want);
    let now = chrono::Utc::now();
    assert_eq!(t.read(|v| v.updated_line(now)).as_deref(), Some("Updated by you · just now"));

    // ⌘S (Ctrl+S on Linux) saves at once.
    t.type_at_end("!");
    t.keys(&crate::keys::test_keys::text_spec("cmd-s"));
    assert_eq!(t.writes(), [(DOC.to_string(), want.replace(".\n", ".!\n"))]);
    t.pause();
    assert!(t.writes().is_empty(), "nothing new to save");
}

#[gpui::test]
fn a_new_title_relabels_the_tree(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    let editor = t.read(|v| v.doc_editor()).unwrap();
    t.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(false, window, cx)));
    t.frame();
    // The caret at the start is the title's first letter (the `# ` isn't
    // shown).
    t.cx.simulate_input("Live ");
    t.pause();
    assert!(t.titles().contains(&"Live Awareness v2".to_string()), "{:?}", t.titles());
}

/// Typing a title renames nothing until it's finished; then the file has the
/// title's name, and the same editor goes on saving to it.
#[gpui::test]
fn a_finished_title_renames_the_file_under_the_open_editor(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    let editor = t.read(|v| v.doc_editor()).unwrap();
    t.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(false, window, cx)));
    t.frame();
    t.cx.simulate_input("Live ");
    t.pause();
    assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some(DOC), "still being typed");
    let saves: Vec<SaveKind> = t.asked().into_iter().filter_map(|r| match r {
        DocsRequest::Write { save, .. } => Some(save),
        _ => None,
    }).collect();
    assert_eq!(saves, [SaveKind::Typing]);

    // ⌘S: it's finished, though there's no new text to save.
    const NOW: &str = "Plans/live-awareness-v2.md";
    t.keys(&crate::keys::test_keys::text_spec("cmd-s"));
    assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some(NOW));
    assert!(t.drawn(&format!("docs-row-{NOW}")));
    assert!(!t.hub.lock().unwrap().entries.contains_key(DOC));

    t.type_at_end(" More.");
    t.pause();
    assert_eq!(t.read(|v| v.doc_editor()).unwrap().entity_id(), editor.entity_id(), "the editor stays");
    assert_eq!(t.hub_text(NOW), "# Live Awareness v2\n\nBody of Plans/awareness-v2.md. More.\n");
    assert!(!t.hub.lock().unwrap().entries.contains_key(DOC));
    assert!(!t.read(|v| v.changed_elsewhere()));
}

/// The hub renames the document (its typed title settled, or an agent gave it
/// another) while there's text it doesn't have yet.
#[gpui::test]
fn a_rename_elsewhere_keeps_what_is_being_typed(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    let editor = t.read(|v| v.doc_editor()).unwrap();
    t.type_at_end("Draft.");
    let now = t.hub.lock().unwrap().name_after(DOC, "Agents");
    let wake = DocsWake::Changed {
        paths: vec![DOC.into(), now.clone()],
        source: "agent".into(),
        moves: vec![DocsMove { from: DOC.into(), to: now.clone() }],
    };
    t.update(|v, window, cx| v.woke(vec![wake], window, cx));
    assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some(now.as_str()));
    assert_eq!(t.read(|v| v.doc_editor()).unwrap().entity_id(), editor.entity_id());
    assert!(t.text().ends_with("Draft.\n"));
    t.pause();
    assert!(t.hub_text(&now).ends_with("Draft.\n"));
    assert!(!t.hub.lock().unwrap().entries.contains_key(DOC));
}

/// The hub's announcement never came (its stream was down), or the path is an
/// old one from a link: the hub is asked, and the document is shown.
#[gpui::test]
fn an_old_path_leads_to_the_document(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    let now = t.hub.lock().unwrap().name_after(DOC, "Agents");
    t.update(|v, window, cx| v.woke(vec![DocsWake::Reconnected], window, cx));
    assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some(now.as_str()));

    t.update(|v, window, cx| v.open_at("README.md", window, cx));
    t.update(|v, window, cx| v.open_at(DOC, window, cx));
    assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some(now.as_str()));
    assert_eq!(t.selected().as_deref(), Some(now.as_str()));

    // One that's gone closes.
    t.hub.lock().unwrap().entries.remove(&now);
    t.update(|v, window, cx| v.woke(vec![DocsWake::Reconnected], window, cx));
    assert_eq!(t.read(|v| v.open_path().map(str::to_string)), None);
}

#[gpui::test]
fn opening_another_document_saves_the_one_left(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    t.type_at_end("Draft.");
    t.update(|v, window, cx| v.open_doc("README.md", window, cx));
    let writes = t.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, DOC);
    assert!(writes[0].1.ends_with("Draft.\n"));
    assert_eq!(t.text(), "# Read me\n\nBody of README.md.\n");
}

#[gpui::test]
fn a_clean_document_reloads_in_place_when_it_changes_elsewhere(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    t.change_elsewhere("# Awareness v2\n\nRewritten by an agent.\n", "agent");
    assert_eq!(t.text(), "# Awareness v2\n\nRewritten by an agent.\n");
    assert!(!t.read(|v| v.changed_elsewhere()));
    assert!(!t.drawn("docs-changed-elsewhere"));
    let now = chrono::Utc::now();
    assert_eq!(t.read(|v| v.updated_line(now)).as_deref(), Some("Updated by an agent · just now"));
    t.pause();
    assert!(t.writes().is_empty(), "a reload isn't an edit");
}

#[gpui::test]
fn our_own_saves_echo_leaves_the_editor_alone(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    t.type_at_end("One.");
    t.pause();
    t.type_at_end(" Two.");
    // The hub announces the first save while the second is typed.
    let wake = DocsWake::Changed {
        paths: vec![DOC.into()],
        source: "local".into(),
        moves: Vec::new(),
    };
    t.update(|v, window, cx| v.woke(vec![wake], window, cx));
    assert!(t.text().ends_with("One. Two.\n"));
    assert!(!t.read(|v| v.changed_elsewhere()));
}

#[gpui::test]
fn a_dirty_document_shows_the_changed_elsewhere_bar(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    t.type_at_end("Mine.");
    t.change_elsewhere("# Awareness v2\n\nTheirs.\n", "pull");
    assert!(t.read(|v| v.changed_elsewhere()));
    assert!(t.drawn("docs-changed-elsewhere"));
    assert!(t.text().ends_with("Mine.\n"), "ours stays until the bar is answered");
    t.pause();
    assert!(t.writes().is_empty(), "nothing saves over theirs while the bar asks");

    t.click("docs-reload");
    assert_eq!(t.text(), "# Awareness v2\n\nTheirs.\n");
    assert!(!t.drawn("docs-changed-elsewhere"));
    t.pause();
    assert!(t.writes().is_empty());
}

#[gpui::test]
fn keep_mine_saves_over_the_change_elsewhere(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    t.type_at_end("Mine.");
    t.change_elsewhere("# Awareness v2\n\nTheirs.\n", "agent");
    t.click("docs-keep-mine");
    let writes = t.writes();
    assert_eq!(writes.len(), 1);
    assert!(writes[0].1.ends_with("Mine.\n"));
    assert!(t.hub_text(DOC).ends_with("Mine.\n"));
    assert!(!t.drawn("docs-changed-elsewhere"));
}

#[gpui::test]
fn a_refused_save_says_so_and_keeps_the_text(cx: &mut TestAppContext) {
    let mut hub = FakeHub::sample();
    hub.refuse_writes = Some("held for a conflict".into());
    let mut t = T::open(cx, hub);
    t.open_doc();
    t.type_at_end("Mine.");
    t.pause();
    assert!(t.drawn("docs-doc-updated"));
    assert!(t.text().ends_with("Mine.\n"));
    assert!(!t.hub_text(DOC).ends_with("Mine.\n"));
}

#[gpui::test]
fn the_header_names_the_last_change_and_its_menu_copies_the_path_and_lists_the_history(cx: &mut TestAppContext) {
    let mut hub = FakeHub::sample();
    hub.commits.insert(
        DOC.into(),
        vec![
            commit(Some(Author::Agent), "John", "2026-11-27T12:00:00Z", "Update awareness-v2.md"),
            commit(None, "Jane Doe", "2026-11-26T12:00:00Z", "Add awareness-v2.md"),
        ],
    );
    let mut t = T::open(cx, hub);
    t.open_doc();
    t.cx.run_until_parked();
    let at = chrono::DateTime::parse_from_rfc3339("2026-11-27T12:05:00Z").unwrap().with_timezone(&chrono::Utc);
    assert_eq!(t.read(|v| v.updated_line(at)).as_deref(), Some("Updated by an agent · 5m ago"));
    assert!(t.drawn("docs-doc-updated"));

    let rows = t.update(|v, _, cx| v.doc_items(cx));
    let ids: Vec<&str> = rows.iter().map(|r| r.id()).collect();
    assert_eq!(
        ids,
        ["docs-doc-menu-open-in-editor", "docs-doc-menu-copy-path", "docs-doc-menu-show-history", "docs-doc-menu-print"]
    );
    t.cx.update(|window, cx| rows[1].choose(window, cx));
    assert_eq!(t.cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some(DOC));
    assert_eq!(t.read(|v| v.history().cloned()), None);

    t.cx.update(|window, cx| rows[2].choose(window, cx));
    t.cx.run_until_parked();
    let Some(Some(Ok(commits))) = t.read(|v| v.history().cloned()) else {
        panic!("the history is read");
    };
    assert_eq!(commits.len(), 2);
    assert!(t.drawn("docs-history"));
    assert!(t.asked().iter().any(|r| matches!(r, DocsRequest::Log { limit, .. } if *limit > 1)));
}

/// Docs in Shelbi's folder have no commits and no sync: the menu has no Show
/// History, the hub isn't asked for a log, and there's no sync line.
#[gpui::test]
fn docs_outside_git_show_no_history_and_no_sync(cx: &mut TestAppContext) {
    let mut hub = FakeHub::sample();
    if let Some(status) = hub.status.as_mut() {
        status.source = "state".into();
    }
    let mut t = T::open(cx, hub);
    t.open_doc();
    t.cx.run_until_parked();
    let rows = t.update(|v, _, cx| v.doc_items(cx));
    let ids: Vec<&str> = rows.iter().map(|r| r.id()).collect();
    assert_eq!(ids, ["docs-doc-menu-open-in-editor", "docs-doc-menu-copy-path", "docs-doc-menu-print"]);
    assert!(!t.drawn("docs-footer") && !t.drawn("docs-sync-status"));
    assert!(!t.asked().iter().any(|r| matches!(r, DocsRequest::Log { .. })), "{:?}", t.asked());
}

#[gpui::test]
fn a_remote_docs_has_no_open_in_editor(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.update(|v, _, _| v.local = false);
    assert!(t.read(|v| v.doc_action_refusal(DocAction::OpenInEditor)).is_some());
    assert!(t.read(|v| v.doc_action_refusal(DocAction::CopyPath)).is_none());
    let refused: Vec<bool> = t.update(|v, _, cx| v.doc_items(cx)).iter().map(|r| r.is_refused()).collect();
    assert_eq!(refused, [true, false, false, false]);
}

#[gpui::test]
fn open_at_waits_for_the_tree_and_refuses_a_missing_path(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.update(|v, window, cx| v.open_at("Plans/Archive/old.md", window, cx));
    assert_eq!(t.selected().as_deref(), Some("Plans/Archive/old.md"), "its folder opens");
    assert_eq!(t.text(), "# Old plan\n\nBody of Plans/Archive/old.md.\n");
    t.update(|v, window, cx| v.open_at("Plans/nope.md", window, cx));
    assert_eq!(t.read(|v| v.notice().map(str::to_string)).as_deref(), Some("There's no Plans/nope.md in these docs."));
    assert_eq!(t.read(|v| v.open_path().map(str::to_string)).as_deref(), Some("Plans/Archive/old.md"));
}

#[gpui::test]
fn esc_in_the_document_hands_the_keys_to_the_tree(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc();
    t.type_at_end("x");
    t.keys("escape");
    // (Focus changes are delivered with the next frame.)
    t.frame();
    let view = t.view.clone();
    assert!(t.cx.update(|window, cx| view.read(cx).focus.is_focused(window)));
    // Leaving the editor saved it.
    assert_eq!(t.writes().len(), 1);
}


impl T {
    fn scale(&mut self) -> f32 {
        let editor = self.read(|v| v.doc_editor()).expect("the editor shows");
        editor.read_with(&self.cx, |e, _| e.scale())
    }

    fn body_height(&mut self) -> f32 {
        self.frame();
        let b = self.cx.debug_bounds("pane-body-editor").expect("the editor is drawn");
        f32::from(b.size.height)
    }

    fn set_terminal_size(&mut self, size: f32) {
        self.cx.update(|_, cx| {
            TerminalSettings::set(TerminalSettings { font_size: size, ..TerminalSettings::current(cx) }, cx)
        });
        self.cx.run_until_parked();
    }
}

#[gpui::test]
fn the_document_reads_at_the_terminal_font_size_and_follows_it(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.set_terminal_size(18.0);
    t.open_doc();
    // The body is the terminal's size; everything else scales from it.
    assert_eq!(t.scale(), 18.0 / Type::Base.size());
    // Its body text sits on lines 1.4 times its size.
    let editor = t.read(|v| v.doc_editor()).expect("the editor shows");
    assert_eq!(editor.read_with(&t.cx, |e, _| e.body_line_height()), Some(BODY_LINE_HEIGHT));
    let at_18 = t.body_height();

    // ⌘+ / Settings move the global: the open document follows at once.
    t.set_terminal_size(28.0);
    assert_eq!(t.scale(), 2.0);
    let at_28 = t.body_height();
    // (Headings keep their sizes: `document_headings_keep_their_sizes_while_the_body_scales`.)
    assert!(at_28 > at_18 * 1.2, "the body grows with it: {at_18} -> {at_28}");

    // ⌘0: back to the default, the UI's own base size.
    t.set_terminal_size(DEFAULT_FONT_SIZE);
    assert_eq!(t.scale(), DEFAULT_FONT_SIZE / Type::Base.size());
    assert!(t.body_height() < at_18);
}

#[gpui::test]
fn the_document_column_is_centered_and_scales_with_the_body(cx: &mut TestAppContext) {
    use gpui::{px, size};
    let mut t = T::open(cx, FakeHub::sample());
    t.set_terminal_size(DEFAULT_FONT_SIZE);
    t.open_doc();
    let bounds = |t: &mut T| {
        t.frame();
        let body = t.cx.debug_bounds("docs-doc-body").expect("the body is drawn");
        let column = t.cx.debug_bounds("docs-doc-column").expect("the column is drawn");
        let left = f32::from(column.left() - body.left());
        let right = f32::from(body.right() - column.right());
        (f32::from(body.size.width), f32::from(column.size.width), left, right)
    };

    // Wide: the column at its widest, equal room either side.
    t.cx.simulate_resize(size(px(2000.0), px(900.0)));
    let (body_w, col_w, left, right) = bounds(&mut t);
    let widest = super::doc::column_width(DEFAULT_FONT_SIZE);
    assert!(body_w > widest + 64.0, "the main area is wider than the column: {body_w}");
    assert!((col_w - widest).abs() < 0.5, "{col_w} vs {widest}");
    assert!((left - right).abs() < 1.0, "centered: {left} | {right}");
    assert!(left > 32.0);

    // A bigger font widens the column by as much as the text grows.
    t.set_terminal_size(DEFAULT_FONT_SIZE * 1.25);
    let (_, col_w, left, right) = bounds(&mut t);
    assert!((col_w - widest * 1.25).abs() < 0.5, "{col_w} vs {}", widest * 1.25);
    assert!((left - right).abs() < 1.0, "still centered: {left} | {right}");

    // Narrow: the column fills the main area inside the side padding.
    t.set_terminal_size(DEFAULT_FONT_SIZE);
    t.cx.simulate_resize(size(px(700.0), px(900.0)));
    let (body_w, col_w, left, right) = bounds(&mut t);
    assert!(body_w < widest, "the main area is narrower than the column: {body_w}");
    assert!((left - 32.0).abs() < 0.5 && (right - 32.0).abs() < 0.5, "{left} | {right}");
    assert!((col_w - (body_w - 64.0)).abs() < 0.5);
}

/// Every screen of the main area sits on the canvas, as the other pages do,
/// with none of the terminals' own background left on it, at a contrast that
/// tells the two apart. (Against Issues and the Orchestrator themselves, in
/// the window: `app_docs_tests.rs`.)
#[gpui::test]
fn every_screen_sits_on_the_canvas(cx: &mut TestAppContext) {
    use crate::app::surface_host::painted;
    use crate::theme::Theme;
    use gpui::{px, WindowAppearance};
    use shelbi_app::docs::DocsStatus;
    use shelbi_app::theme::ThemePreference;

    const TEXT: &str = "# Title\n\nSome `code` and words.\n\n```sh\nls -la\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n> Quoted\n\n- [ ] Do it\n";
    let theme = Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark).with_contrast(50);
    let old = theme.terminal_canvas();
    assert!(!painted::same(theme.canvas, old), "50% contrast tells the canvas from the terminals' own");
    // Every fill on a grid over the main area: the canvas at its foot, the
    // old color nowhere.
    let check = |t: &mut T, screen: &str, shown: &str| {
        t.cx.update(|window, cx| {
            cx.set_global(theme);
            window.refresh();
        });
        t.frame();
        assert!(t.drawn(shown), "{screen}: {shown} is drawn");
        let area = t.bounds("docs-main").expect("the main area");
        t.cx.update(|window, _| {
            let foot = gpui::point(area.left() + px(5.0), area.bottom() - px(5.0));
            let fill = painted::fill(window, foot).expect("painted");
            assert!(painted::same(fill, theme.canvas), "{screen}: on {fill:?}");
            let steps = |from: gpui::Pixels, to: gpui::Pixels| {
                (0..).map(move |i| from + px(2.0 + 9.0 * i as f32)).take_while(move |at| *at < to)
            };
            for y in steps(area.top(), area.bottom()) {
                for x in steps(area.left(), area.right()) {
                    let coats = painted::coats(window, gpui::point(x, y));
                    assert!(!coats.iter().any(|c| painted::same(*c, old)), "{screen}: a patch of the old color at {x:?}, {y:?}");
                }
            }
        });
    };

    let mut t = T::open(cx, FakeHub::sample());
    check(&mut t, "nothing open", "docs-main-empty");
    t.open_doc_with(TEXT);
    check(&mut t, "a document", "docs-doc-body");
    t.select_all();
    t.click_drawn("fmt-heading");
    check(&mut t, "the editor's toolbar and its menu", "fmt-heading-menu");
    t.update(|v, _, cx| {
        v.status = None;
        cx.notify();
    });
    check(&mut t, "loading", "docs-main-loading");
    t.update(|v, _, cx| {
        v.status = Some(Err("no hub".into()));
        cx.notify();
    });
    check(&mut t, "unreachable", "docs-main-error");

    let mut hub = FakeHub::sample();
    hub.hold(DOC, "# Awareness v2\n\nOurs.\n", "# Awareness v2\n\nTheirs.\n");
    let mut t = T::open(cx, hub);
    t.click("docs-conflict-notice-resolve");
    check(&mut t, "the conflict view", "docs-conflict");

    let mut hub = FakeHub::sample();
    hub.status = Some(DocsStatus::not_set_up());
    let mut t = T::open(cx, hub);
    check(&mut t, "setup's intro", "docs-setup-intro");
    t.click("docs-setup-get-started");
    check(&mut t, "setup's question", "docs-setup-choose");
}

/// Every heading level, then body text.
const LEVELS: &str = "# One\n\nBody.\n\n## Two\n\nBody.\n\n### Three\n\nBody.\n\n#### Four\n\nBody.\n\n##### Five\n\nBody.\n\n###### Six\n\nBody.\n";

impl T {
    /// Open `DOC` holding `text`.
    fn open_doc_with(&mut self, text: &str) {
        // `DOC` keeps its name, whatever title a test types.
        self.hub.lock().unwrap().keeps_names = true;
        self.hub.lock().unwrap().entries.get_mut(DOC).unwrap().2 = text.to_string();
        self.open_doc();
        assert_eq!(self.text(), text);
    }

    fn editor(&mut self) -> gpui::Entity<crate::views::doc_editor::DocEditor> {
        self.read(|v| v.doc_editor()).expect("the editor shows")
    }

    /// Each row's (top, line height) as painted.
    fn rows(&mut self) -> Vec<(f32, f32)> {
        self.frame();
        let editor = self.editor();
        editor.read_with(&self.cx, |e, _| (0..e.model.doc().rows.len()).map_while(|r| e.row_metrics(r)).collect())
    }

    /// Put the keys in the editor with all of its text selected.
    fn select_all(&mut self) {
        let editor = self.editor();
        self.cx.update(|window, cx| {
            editor.update(cx, |e, cx| {
                e.focus_at(true, window, cx);
                e.model.select_all();
                cx.notify();
            })
        });
        self.frame();
    }

    /// Click `selector` in a fresh frame (the toolbar and menu are drawn
    /// deferred, by the editor's last paint).
    fn click_drawn(&mut self, selector: &str) {
        self.frame();
        self.click(selector);
        self.frame();
    }

    fn heading_menu_open(&mut self) -> bool {
        let editor = self.editor();
        editor.read_with(&self.cx, |e, _| e.heading_menu_open())
    }
}

/// The document sets its six heading levels in ContextStore's sizes, each
/// level's line apart from the next, and they stay put while the body size
/// changes; the body's lines follow it. The opening heading has no room
/// above it, and each heading more room above it than under it.
#[gpui::test]
fn document_headings_keep_their_sizes_while_the_body_scales(cx: &mut TestAppContext) {
    use crate::theme::style::Headings;
    let mut t = T::open(cx, FakeHub::sample());
    t.set_terminal_size(14.0);
    t.open_doc_with(LEVELS);
    let editor = t.editor();
    assert_eq!(editor.read_with(&t.cx, |e, _| e.headings()), Headings::Document);
    let at_14 = t.rows();
    // Rows: a heading, then its body, six times.
    assert_eq!(at_14.len(), 12);
    let heading_lines = |rows: &[(f32, f32)]| rows.iter().step_by(2).map(|r| r.1).collect::<Vec<_>>();
    let want: Vec<f32> = (1..=6).map(|l| Headings::Document.style(l).line_height).collect();
    assert_eq!(heading_lines(&at_14), want);
    assert_eq!(at_14[0].0, 0.0, "the opening H1 has no room above it");
    for i in (2..12).step_by(2) {
        let (above, below) = (at_14[i].0 - (at_14[i - 1].0 + at_14[i - 1].1), at_14[i + 1].0 - (at_14[i].0 + at_14[i].1));
        assert!(above > below, "h{}: {above} above, {below} under", i / 2 + 1);
    }

    t.set_terminal_size(20.0);
    let at_20 = t.rows();
    assert_eq!(heading_lines(&at_20), want, "headings keep their sizes");
    assert!(at_20[1].1 > at_14[1].1, "the body grows: {} -> {}", at_14[1].1, at_20[1].1);
}

/// The toolbar's Heading control is a menu of Text and the six levels:
/// picking one sets the caret's block to it, Text turns a heading back into
/// a paragraph, and Esc closes the menu without leaving the editor.
#[gpui::test]
fn the_toolbars_heading_menu_sets_each_level_and_text(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc_with("Some words\n");
    for level in 1..=6usize {
        t.select_all();
        assert!(!t.heading_menu_open());
        t.click_drawn("fmt-heading");
        assert!(t.heading_menu_open(), "a click opens it");
        assert!(t.cx.debug_bounds("fmt-heading-menu").is_some(), "the menu is drawn");
        let pick: &'static str = ["", "fmt-heading-1", "fmt-heading-2", "fmt-heading-3", "fmt-heading-4", "fmt-heading-5", "fmt-heading-6"][level];
        t.click_drawn(pick);
        assert_eq!(t.text(), format!("{} Some words\n", "#".repeat(level)));
        assert!(!t.heading_menu_open(), "a pick closes it");
    }
    t.select_all();
    t.click_drawn("fmt-heading");
    t.click_drawn("fmt-heading-text");
    assert_eq!(t.text(), "Some words\n");

    // Esc closes the menu, the keys staying in the editor.
    t.select_all();
    t.click_drawn("fmt-heading");
    assert!(t.heading_menu_open());
    let editor = t.editor();
    let has_keys = |t: &mut T| t.cx.update(|window, cx| gpui::Focusable::focus_handle(editor.read(cx), cx).is_focused(window));
    assert!(has_keys(&mut t), "the editor has the keys");
    t.keys("escape");
    assert!(!t.heading_menu_open());
    t.frame();
    assert!(t.cx.debug_bounds("fmt-heading-menu").is_none());
    assert!(has_keys(&mut t), "Esc only closed the menu");
}

/// ⌥⌘1–6 set the six levels, ⌥⌘0 Text (Ctrl+Alt on Linux): each chord the
/// toolbar's Heading menu shows, typed as this platform's keystroke, sets
/// the menu row's block.
#[gpui::test]
fn alt_cmd_digits_set_every_heading_level(cx: &mut TestAppContext) {
    use crate::views::doc_editor::HEADING_CHOICES;
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc_with("Some words\n");
    t.type_at_end("");
    // Text last, so it turns Heading 6 back into a paragraph.
    for &(_, label, level, chord) in HEADING_CHOICES.iter().cycle().skip(1).take(HEADING_CHOICES.len()) {
        let digit = level.unwrap_or(0);
        let shown = crate::keys::text_label(chord);
        assert_eq!(shown, if crate::keys::MAC { format!("⌥⌘{digit}") } else { format!("Ctrl+Alt+{digit}") }, "{label}");
        t.keys(&crate::keys::test_keys::text_spec(chord));
        let marks = "#".repeat(usize::from(digit));
        let want = if marks.is_empty() { "Some words\n".to_string() } else { format!("{marks} Some words\n") };
        assert_eq!(t.text(), want, "{label} ({shown})");
    }
}


// ---- ContextStore's triggers and chords (`docs-contextstore-shortcuts`) ----

impl T {
    /// Open `DOC` afresh holding `text` (another document first, so it
    /// reads again).
    fn fresh(&mut self, text: &str) {
        self.update(|v, window, cx| v.open_doc("README.md", window, cx));
        self.asked();
        self.open_doc_with(text);
    }

    /// Put the keys in the editor with the caret at the start (`end`: the
    /// end) of its text.
    fn caret_at(&mut self, end: bool) {
        let editor = self.editor();
        self.cx.update(|window, cx| editor.update(cx, |e, cx| e.focus_at(end, window, cx)));
        self.frame();
    }

    /// `chord`, written as the app binds it (`alt-super-x` for ⌥⌘X), typed
    /// as this platform's keystroke: ⌘ on macOS, plain Ctrl on Linux
    /// (Ctrl+Alt+X), as the editor reads a text chord there.
    fn chord(&mut self, chord: &str) {
        self.keys(&crate::keys::test_keys::text_spec(chord));
    }

    /// Type `text` a key at a time: letters, digits, `#` and the space as
    /// keystrokes, the rest (`[`, `` ` ``, `•`, ...) as the input method
    /// sends them.
    fn type_keys(&mut self, text: &str) {
        for c in text.chars() {
            match c {
                ' ' => self.keys("space"),
                c if c.is_ascii_alphanumeric() || c == '#' => self.keys(&c.to_string()),
                c => {
                    self.cx.simulate_input(&c.to_string());
                    self.cx.run_until_parked();
                }
            }
        }
    }

    fn shown_rows(&mut self) -> Vec<String> {
        let editor = self.editor();
        editor.read_with(&self.cx, |e, _| e.model.doc().rows.iter().map(|r| r.display.clone()).collect())
    }

    /// The selection's text as it shows (its hidden syntax left out).
    fn picked(&mut self) -> String {
        let editor = self.editor();
        editor.read_with(&self.cx, |e, _| e.model.text()[e.model.selection()].trim_start_matches('*').to_string())
    }

    fn find_status(&mut self) -> Option<String> {
        let editor = self.editor();
        editor.read_with(&self.cx, |e, _| e.find_status())
    }
}

/// `#` to `######` and a space make Heading 1 to 6, by the count: on a new
/// line, at the start of a line of text, and at the start of the document's
/// `# Title` (which takes the new level).
#[gpui::test]
fn typed_hashes_make_that_level_of_heading(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    for n in 1..=6usize {
        let h = "#".repeat(n);
        t.fresh("# Title\n");
        t.caret_at(true);
        t.keys("enter");
        t.type_keys(&format!("{h} Hi"));
        assert_eq!(t.text(), format!("# Title\n\n{h} Hi\n"), "a new line, {n}");
        assert_eq!(t.shown_rows(), ["Title", "Hi"]);

        t.fresh("Some words\n");
        t.caret_at(false);
        t.type_keys(&format!("{h} "));
        assert_eq!(t.text(), format!("{h} Some words\n"), "before text, {n}");

        t.fresh("# Title\n");
        t.caret_at(false);
        t.type_keys(&format!("{h} "));
        assert_eq!(t.text(), format!("{h} Title\n"), "the title line, {n}");
    }
    // A new document's title emptied, then a heading typed over it.
    t.fresh("# Title\n");
    t.select_all();
    t.keys("backspace");
    t.type_keys("## Plan");
    assert_eq!(t.text(), "## Plan\n");
}

/// Every typed trigger in ContextStore's table, typed on a new line, writes
/// the Markdown it stands for.
#[gpui::test]
fn every_typed_trigger_converts_as_it_is_typed(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    let cases: &[(&str, &str)] = &[
        ("> q", "> q"),
        ("- a", "- a"),
        ("+ a", "+ a"),
        ("* a", "* a"),
        ("• a", "- a"),
        ("1. a", "1. a"),
        ("7. a", "7. a"),
        ("[ ] a", "- [ ] a"),
        ("[x] a", "- [x] a"),
        ("[] a", "- [ ] a"),
        ("- [] a", "- [ ] a"),
        ("```rust x", "```rust\nx\n```"),
        ("---x", "---\n\nx"),
        ("___ x", "___\n\nx"),
        ("*** x", "***\n\nx"),
        ("|2x3| x", "| x |  |\n| --- | --- |\n|  |  |\n|  |  |"),
        ("*it* z", "*it* z"),
        ("_it_ z", "_it_ z"),
        ("**bo** z", "**bo** z"),
        ("__bo__ z", "__bo__ z"),
        ("`co` z", "`co` z"),
        ("~st~ z", "~st~ z"),
        ("~~st~~ z", "~~st~~ z"),
        ("![alt](a.png)", "![alt](a.png)"),
    ];
    for (typed, want) in cases {
        t.fresh("Intro\n");
        t.caret_at(true);
        t.keys("enter");
        t.type_keys(typed);
        let text = t.text();
        let body = text.strip_prefix("Intro\n\n").expect("the intro stays").trim_end_matches('\n');
        assert_eq!(body, *want, "typed {typed:?}");
    }
    // The rows read formatted: a heading, a task, a rule and a table.
    t.fresh("Intro\n");
    t.caret_at(true);
    t.keys("enter");
    t.type_keys("[ ] todo");
    let editor = t.editor();
    let task = editor.read_with(&t.cx, |e, _| e.model.doc().rows[1].task());
    assert_eq!(task, Some(false));
    // ```` ``` ```` and Return make the block too.
    t.fresh("Intro\n");
    t.caret_at(true);
    t.keys("enter");
    t.type_keys("```py");
    t.keys("enter");
    t.type_keys("x");
    assert_eq!(t.text(), "Intro\n\n```py\nx\n```\n");
}

/// ⌘Z takes back a trigger's conversion in one step and leaves what was
/// typed; ⇧⌘Z and ⌘Y put it back.
#[gpui::test]
fn undo_takes_back_a_trigger_leaving_the_typed_characters(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.fresh("Intro\n");
    t.caret_at(true);
    t.keys("enter");
    t.type_keys("## ");
    assert_eq!(t.text(), "Intro\n\n## \n");
    t.chord("super-z");
    assert_eq!(t.shown_rows(), ["Intro", "## "], "the hashes read as typed");
    t.chord("shift-super-z");
    assert_eq!(t.text(), "Intro\n\n## \n");
    t.chord("super-z");
    t.chord("super-y");
    assert_eq!(t.text(), "Intro\n\n## \n", "⌘Y redoes");
    t.fresh("Intro\n");
    t.caret_at(true);
    t.keys("enter");
    t.type_keys("[ ] ");
    assert_eq!(t.text(), "Intro\n\n- [ ] \n");
    t.chord("super-z");
    assert_eq!(t.shown_rows(), ["Intro", "[ ] "], "the box reads as typed");
}

/// ContextStore's chords, and Shelbi's own ones kept beside them, each typed
/// as this platform's keystroke (Ctrl for ⌘ on Linux).
#[gpui::test]
fn every_chord_formats_the_selection(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    let cases: &[(&str, &str)] = &[
        ("super-b", "**Some words**\n"),
        ("super-i", "*Some words*\n"),
        ("super-e", "`Some words`\n"),
        ("alt-super-x", "~~Some words~~\n"),
        ("shift-super-x", "~~Some words~~\n"),
        ("shift-super-b", "> Some words\n"),
        ("alt-super-c", "```\nSome words\n```\n"),
        ("alt-super-7", "1. Some words\n"),
        ("alt-super-8", "- Some words\n"),
        ("shift-super-7", "1. Some words\n"),
        ("shift-super-8", "- Some words\n"),
        ("shift-super-9", "- [ ] Some words\n"),
        ("alt-super-3", "### Some words\n"),
    ];
    for (chord, want) in cases {
        t.fresh("Some words\n");
        t.select_all();
        t.chord(chord);
        assert_eq!(t.text(), *want, "{chord}");
    }
    // ⌥⌘0 makes text of a heading.
    t.fresh("## Some words\n");
    t.select_all();
    t.chord("alt-super-0");
    assert_eq!(t.text(), "Some words\n");
    // ⌘K opens the link prompt.
    t.fresh("Some words\n");
    t.select_all();
    t.chord("super-k");
    t.frame();
    assert!(t.cx.debug_bounds("doc-link-prompt").is_some());
    // ⇧Return breaks the line inside the block.
    t.fresh("Some words\n");
    t.caret_at(true);
    t.keys("shift-enter");
    t.type_keys("x");
    assert_eq!(t.text(), "Some words\\\nx\n");
}

/// Tab and ⌘] nest a list item, ⇧Tab and ⌘[ bring it back; in a table they
/// step through the cells, and Return or ⌘Return leaves the table.
#[gpui::test]
fn tab_and_brackets_nest_items_and_step_through_cells(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    for (inn, out) in [("tab", "shift-tab"), ("super-]", "super-[")] {
        t.fresh("- a\n- b\n");
        t.caret_at(true);
        t.chord(inn);
        assert_eq!(t.text(), "- a\n  - b\n", "{inn}");
        t.chord(out);
        assert_eq!(t.text(), "- a\n- b\n", "{out}");
    }
    const TABLE: &str = "| a | b |\n| - | - |\n| c | d |\n";
    for (next, prev) in [("tab", "shift-tab"), ("super-]", "super-[")] {
        t.fresh(TABLE);
        t.caret_at(false);
        t.chord(next);
        assert_eq!(t.picked(), "b", "{next}");
        t.chord(next);
        assert_eq!(t.picked(), "c");
        t.chord(prev);
        assert_eq!(t.picked(), "b", "{prev}");
        assert_eq!(t.text(), TABLE, "moving changes nothing");
    }
    for leave in ["enter", "super-enter"] {
        t.fresh(TABLE);
        t.caret_at(false);
        t.chord(leave);
        t.type_keys("after");
        assert_eq!(t.text(), format!("{TABLE}\nafter\n"), "{leave}");
    }
}

/// The doc editor keeps ⌘[ and ⌘] and its ⌘ arrows, which the split panes'
/// chords share (`sp-desktop-panes`); the pane chords on arrows (⌥⌘ to
/// focus a pane, ⌃⌘ to resize one, ⇧⌥⌘ to swap) go on to the window and
/// leave the caret where it was.
#[gpui::test]
fn the_doc_editor_keeps_its_bracket_chords(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.fresh("- a\n- b\n");
    t.caret_at(true);
    t.chord("super-]");
    assert_eq!(t.text(), "- a\n  - b\n", "⌘] nests the item");
    t.chord("super-[");
    assert_eq!(t.text(), "- a\n- b\n", "⌘[ brings it back");
    // ⌘← is still the line's start (Home on Linux, where ⌘← is spelled
    // Ctrl+Shift+←, a word move).
    t.fresh("one two\n");
    t.caret_at(true);
    if crate::keys::MAC {
        t.chord("super-left");
    } else {
        t.keys("home");
    }
    t.type_keys("x");
    assert_eq!(t.text(), "xone two\n");
    let mut window_chords = vec!["alt-super-left", "alt-super-up", "shift-alt-super-left"];
    if crate::keys::MAC {
        window_chords.push("ctrl-super-left");
    }
    for chord in window_chords {
        t.fresh("one two\n");
        t.caret_at(true);
        t.chord(chord);
        t.type_keys("x");
        assert_eq!(t.text(), "one twox\n", "{chord} leaves the caret alone");
    }
}

/// Return in a list makes the next item, in a task list the next task, and
/// on an empty item ends the list; Backspace at a list's first item lifts
/// it out.
#[gpui::test]
fn return_and_backspace_in_lists(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.fresh("- [ ] one\n");
    t.caret_at(true);
    t.keys("enter");
    t.type_keys("two");
    assert_eq!(t.text(), "- [ ] one\n- [ ] two\n");
    t.keys("enter");
    t.keys("enter");
    t.type_keys("out");
    assert_eq!(t.shown_rows(), ["one", "two", "out"]);
    assert!(t.text().ends_with("\n\nout\n"), "{:?}", t.text());
    t.fresh("- a\n- b\n");
    t.caret_at(false);
    t.keys("backspace");
    assert_eq!(t.text(), "a\n\n- b\n");
}

/// Backspace at the start of a heading steps it down a level, and an H1
/// becomes text.
#[gpui::test]
fn backspace_steps_a_heading_down(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.fresh("### Head\n");
    t.caret_at(false);
    for want in ["## Head\n", "# Head\n", "Head\n"] {
        t.keys("backspace");
        assert_eq!(t.text(), want);
    }
}

/// ⌘F opens a find field: the matches step by Return and ⇧Return, each
/// selected in the text, and Esc hands the keys back with it selected.
#[gpui::test]
fn cmd_f_finds_in_the_document(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    t.fresh("One plan, two **Plans**, no PLAN.\n");
    t.caret_at(false);
    t.chord("super-f");
    t.frame();
    assert!(t.cx.debug_bounds("doc-find").is_some(), "the find field shows");
    t.cx.simulate_input("plan");
    t.cx.run_until_parked();
    assert_eq!(t.find_status().as_deref(), Some("1 of 3"));
    assert_eq!(t.picked(), "plan");
    t.keys("enter");
    assert_eq!((t.find_status().unwrap(), t.picked()), ("2 of 3".to_string(), "Plan".to_string()));
    t.keys("enter");
    assert_eq!(t.picked(), "PLAN");
    t.keys("shift-enter");
    assert_eq!(t.picked(), "Plan");
    t.keys("escape");
    assert_eq!(t.find_status(), None, "Esc closes it");
    let editor = t.editor();
    let has_keys = t.cx.update(|window, cx| gpui::Focusable::focus_handle(editor.read(cx), cx).is_focused(window));
    assert!(has_keys, "the keys are back in the text");
    assert_eq!(t.picked(), "Plan");
    assert_eq!(t.text(), "One plan, two **Plans**, no PLAN.\n", "finding changes nothing");
}

/// A table edited in its grid saves as Markdown, and reads back as the same
/// table: pipes, formatting, alignment, and the text round it.
#[gpui::test]
fn an_edited_table_saves_and_reopens_as_it_was_edited(cx: &mut TestAppContext) {
    let src = "# Sizes\n\nIntro.\n\n| Name | Size |\n| :-- | --: |\n| **a** \\| b | 1 |\n\n| Other |\n|-|\n| x |\n";
    let mut t = T::open(cx, FakeHub::sample());
    t.open_doc_with(src);
    let grid = |t: &mut T| {
        t.frame();
        let editor = t.editor();
        editor.read_with(&t.cx, |e, _| e.grid_cells())
    };
    let was = grid(&mut t);
    assert_eq!(was, [vec!["Name", "Size"], vec!["a | b", "1"], vec!["Other"], vec!["x"]]);

    let editor = t.editor();
    let (cell, _) = editor.read_with(&t.cx, |e, _| e.cell_box(4, 1)).expect("the 1 cell");
    t.cx.simulate_click(cell.center(), gpui::Modifiers::none());
    t.frame();
    t.keys("end");
    t.cx.simulate_input("|`2`");
    t.click_drawn("table-row-below");
    t.cx.simulate_input("new");
    t.click_drawn("table-column-right");
    t.pause();
    let want = "# Sizes\n\nIntro.\n\n| Name | Size |  |\n| :-- | --: | --- |\n| **a** \\| b | 1\\|`2` |  |\n|  | new |  |\n\n| Other |\n|-|\n| x |\n";
    assert_eq!(t.hub_text(DOC), want);

    // Opened again.
    t.update(|v, window, cx| v.open_doc("Plans/docs.md", window, cx));
    t.asked();
    t.open_doc();
    assert_eq!(t.text(), want);
    assert_eq!(
        grid(&mut t),
        [vec!["Name", "Size", ""], vec!["a | b", "1|2", ""], vec!["", "new", ""], vec!["Other"], vec!["x"]]
    );
}

impl T {
    /// Open `DOC` holding `text`, find `query` in it, and draw.
    fn find(&mut self, text: &str, query: &str) {
        self.fresh(text);
        self.caret_at(false);
        self.chord("super-f");
        self.frame();
        self.cx.simulate_input(query);
        self.frame();
        self.frame();
    }

    /// Each highlight find draws: its match's index and its bounds.
    fn found(&mut self) -> Vec<(usize, gpui::Bounds<gpui::Pixels>)> {
        self.frame();
        self.frame();
        let editor = self.editor();
        editor.read_with(&self.cx, |e, _| e.found_boxes())
    }
}

/// Every match is highlighted where it's drawn: in a paragraph, a table's
/// grid, code, and bold text in a list. One on a fence, which is hidden,
/// shows the fence when find gets to it.
#[gpui::test]
fn find_highlights_each_match_where_it_is_drawn(cx: &mut TestAppContext) {
    use gpui::px;
    let mut t = T::open(cx, FakeHub::sample());
    let text = "Alpha key\n\n| Name | Key |\n| --- | ---: |\n| one | the key |\n\n```key\nkey = 1\n```\n\n- a **key** item\n";
    t.find(text, "key");
    assert_eq!(t.find_status().as_deref(), Some("1 of 6"));
    let found = t.found();
    assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [0, 1, 2, 4, 5], "all but the hidden fence's");
    assert!(found.iter().all(|f| f.1.size.width > px(5.0) && f.1.size.height > px(5.0)), "{found:?}");
    assert!(found.windows(2).all(|w| w[0].1.top() < w[1].1.top()), "down the page: {found:?}");
    let right = |i: usize| found[i].1.right();
    assert!((right(1) - right(2)).abs() < px(0.5), "right-aligned cells end together: {found:?}");
    for _ in 0..3 {
        t.keys("enter");
    }
    assert_eq!(t.find_status().as_deref(), Some("4 of 6"));
    assert_eq!(t.found().iter().map(|f| f.0).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5]);
    assert_eq!(t.text(), text);
}

/// A match past the side of a table wider than the page scrolls the table to
/// it, and one far down the document clears the find field over the top.
#[gpui::test]
fn find_reveals_a_match_in_a_wide_table_and_under_the_field(cx: &mut TestAppContext) {
    let mut t = T::open(cx, FakeHub::sample());
    let row = |last: &str| format!("|{} {last} |\n", " considerable |".repeat(30));
    let table = format!("{}|{}\n{}", row("last"), " --- |".repeat(31), row("needle"));
    let filler = "Some words.\n\n".repeat(80);
    t.find(&format!("needle\n\n{filler}needle\n\n{filler}{table}"), "needle");
    assert_eq!(t.find_status().as_deref(), Some("1 of 3"));
    let page = t.bounds("docs-doc-body").unwrap();
    let at = |t: &mut T, i: usize| {
        let found = t.found();
        let b = found.iter().find(|f| f.0 == i).expect("drawn").1;
        assert!(page.contains(&b.origin) && page.contains(&b.bottom_right()), "{i}: {b:?} in {page:?}");
        b
    };
    at(&mut t, 0);
    t.keys("enter");
    at(&mut t, 1);
    t.keys("enter");
    at(&mut t, 2);
    // Back up: the match comes in from the top, under the field.
    t.keys("shift-enter");
    let field = t.bounds("doc-find").unwrap();
    let b = at(&mut t, 1);
    assert!(b.top() >= field.bottom(), "{b:?} under {field:?}");
}

/// Find in a table wider than the page: a match in one of its middle columns
/// is scrolled to and no further, stays the one find is on when the text
/// changes elsewhere, and is selected in its cell, on the grid, after Esc.
#[gpui::test]
fn find_steps_to_a_match_in_a_table_cell(cx: &mut TestAppContext) {
    use gpui::px;
    let mut t = T::open(cx, FakeHub::sample());
    let row = |mid: &str| {
        let side = " considerable |".repeat(15);
        format!("|{side} {mid} |{side}\n")
    };
    let text = format!("needle\n\n{}|{}\n{}", row("middle"), " --- |".repeat(31), row("**needle**"));
    t.find(&text, "needle");
    assert_eq!(t.find_status().as_deref(), Some("1 of 2"));
    t.keys("enter");
    assert_eq!(t.find_status().as_deref(), Some("2 of 2"));
    let found = t.found();
    let editor = t.editor();
    let (table, _, scrolled) = editor.read_with(&t.cx, |e, _| e.table_boxes())[0];
    let b = found.iter().find(|f| f.0 == 1).expect("drawn").1;
    assert!(scrolled > px(0.0), "the table scrolled to it");
    assert!(table.left() <= b.left() && b.right() <= table.right(), "{b:?} in {table:?}");

    t.change_elsewhere(&format!("{text}\nA needle more.\n"), "agent");
    t.frame();
    assert_eq!(t.find_status().as_deref(), Some("2 of 3"));

    t.keys("escape");
    t.frame();
    assert_eq!(t.picked(), "needle");
    let cell = editor.read_with(&t.cx, |e, _| e.model.cell()).expect("its cell is edited");
    assert_eq!(cell.col, 15);
    assert_eq!(editor.read_with(&t.cx, |e, _| e.grid_cells())[1][15], "needle", "still a grid");
}
