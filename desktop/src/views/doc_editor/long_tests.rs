//! A long document costs what shows of it and what changed in it
//! (`long-docs-slow`), by count: texts shaped, rows painted and layouts made
//! ([`work`]). And what a layout keeps from the one before comes out as one
//! made from nothing does.

use gpui::{
    div, point, prelude::*, px, size, Context, Entity, EntityInputHandler, Modifiers, ScrollDelta, ScrollHandle, ScrollWheelEvent,
    TestAppContext, VisualTestContext, Window,
};
use shelbi_app::docs_document::ImageBase;

use super::keep::Keep;
use super::layout::{DocLayout, Field, Figure, RowLayout, Visual};
use super::work::{self, Work};
use super::{sample, DocEditor};

/// An editor in a scroll, as a document's pane holds it.
struct Host(Entity<DocEditor>, ScrollHandle);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().id("host").size_full().overflow_y_scroll().track_scroll(&self.1).child(self.0.clone())
    }
}

struct T {
    cx: VisualTestContext,
    editor: Entity<DocEditor>,
    scroll: ScrollHandle,
}

impl T {
    fn open(cx: &mut TestAppContext, text: &str) -> T {
        T::open_with(cx, text, None)
    }

    fn open_with(cx: &mut TestAppContext, text: &str, images: Option<ImageBase>) -> T {
        crate::views::about::tests::init(cx);
        let scroll = ScrollHandle::new();
        let s = scroll.clone();
        let mut slot = None;
        let window = cx.add_window(|window, cx| {
            let editor = cx.new(|cx| {
                let mut e = DocEditor::new(text, Field::Body, "Write", "Document", Some(s.clone()), window, cx);
                e.set_image_base(images, cx);
                e
            });
            slot = Some(editor.clone());
            Host(editor, s)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(size(px(900.0), px(800.0)));
        // The editor follows its caret only in the active window.
        cx.update(|window, _| window.activate_window());
        let mut t = T { cx, editor: slot.unwrap(), scroll };
        t.update(|e, window, cx| e.focus_at(false, window, cx));
        t.settle();
        t
    }

    fn update<R>(&mut self, f: impl FnOnce(&mut DocEditor, &mut Window, &mut Context<DocEditor>) -> R) -> R {
        let editor = self.editor.clone();
        self.cx.update(|window, cx| editor.update(cx, |e, cx| f(e, window, cx)))
    }

    fn read<R>(&mut self, f: impl FnOnce(&DocEditor) -> R) -> R {
        self.editor.read_with(&self.cx, |e, _| f(e))
    }

    fn frame(&mut self) {
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.frame();
        }
        work::take();
    }

    /// What the next frame does, after `f`.
    fn work(&mut self, f: impl FnOnce(&mut DocEditor, &mut Window, &mut Context<DocEditor>)) -> Work {
        work::take();
        self.update(f);
        self.frame();
        work::take()
    }

    fn type_text(&mut self, text: &str) -> Work {
        self.work(|e, window, cx| e.replace_text_in_range(None, text, window, cx))
    }

    fn caret_at(&mut self, src: usize) {
        self.update(|e, window, cx| e.go_to(src, window, cx));
        self.settle();
    }

    fn wheel(&mut self, dy: f32) -> Work {
        work::take();
        self.cx.simulate_event(ScrollWheelEvent {
            position: point(px(300.0), px(400.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        self.frame();
        work::take()
    }

    fn text(&mut self) -> String {
        self.read(|e| e.text().to_string())
    }

    /// The layout painted is the one made from nothing.
    #[track_caller]
    fn as_if_new(&mut self, what: &str) {
        self.frame();
        let (kept, new) = self.update(|e, window, cx| {
            let theme = e.theme(cx);
            let p = e.painted.as_ref().expect("painted");
            let keep = e.keep.borrow();
            let (inputs, width) = keep.last().expect("a layout is kept");
            assert!(std::sync::Arc::ptr_eq(&inputs.doc, &e.model.shared_doc()), "{what}: the layout is of the text");
            let mut new = Keep::default();
            new.show(inputs.clone());
            (p.layout.clone(), new.at(width, &theme, window))
        });
        assert_eq!(kept.height, new.height, "{what}: the height");
        assert_eq!((&kept.blocks, &kept.bars, &kept.rules), (&new.blocks, &new.bars, &new.rules), "{what}: the chrome");
        assert_eq!(kept.rows.len(), new.rows.len(), "{what}: the rows");
        for (i, (a, b)) in kept.rows.iter().zip(&new.rows).enumerate() {
            assert_eq!(describe(a), describe(b), "{what}: row {i}");
        }
        for (a, b) in kept.tables.iter().zip(&new.tables) {
            assert_eq!((a.bounds, a.grid, &a.rules, a.thumb), (b.bounds, b.grid, &b.rules, b.thumb), "{what}: a table");
        }
    }
}

/// All a row's layout says, its glyphs' places with it.
fn describe(r: &RowLayout) -> String {
    let lines = |lines: &[super::layout::Line]| {
        lines
            .iter()
            .map(|l| {
                let glyphs: Vec<String> = l
                    .parts()
                    .iter()
                    .map(|p| p.runs.iter().flat_map(|r| &r.glyphs).map(|g| format!("{}@{:.2} ", g.index, g.position.x.as_f32())).collect())
                    .collect();
                format!("{}+{} {glyphs:?}", l.start, l.len())
            })
            .collect::<Vec<_>>()
    };
    let cells: Vec<_> = r.cells.iter().map(|c| (c.cell, c.text, c.line_height, lines(&c.lines))).collect();
    let figures: Vec<_> = r
        .figures
        .iter()
        .map(|f| {
            let what = match f {
                Figure::Text { lines: l, .. } => format!("{:?}", lines(l)),
                Figure::Image { .. } => "image".into(),
                Figure::Placeholder { label, .. } => label.text.to_string(),
            };
            (f.bounds(), what)
        })
        .collect();
    format!(
        "{:?}",
        (r.top, r.height, r.left, r.line_height, &r.gutter, r.hidden, r.table, lines(&r.lines), cells, figures)
    )
}

/// Where section `n` of a sample starts its paragraph, and the offsets of
/// other places in it.
fn place(text: &str, n: usize, what: &str) -> usize {
    let section = text.find(&format!("## Section {n}\n")).expect("the section");
    section + text[section..].find(what).expect("the place")
}

/// A blink, a scroll step and the pointer moving draw the layout there is:
/// nothing is shaped and nothing laid out.
#[gpui::test]
fn a_blink_and_a_scroll_step_shape_nothing(cx: &mut TestAppContext) {
    let mut t = T::open(cx, &sample::document(2000));
    let blink = t.work(|e, _, cx| {
        e.caret_on = !e.caret_on;
        cx.notify();
    });
    assert_eq!((blink.shaped, blink.laid_out), (0, 0), "a blink: {blink:?}");
    assert!(blink.painted > 0);
    let before = t.scroll.offset();
    for step in 0..40 {
        let did = t.wheel(-90.0);
        assert_eq!((did.shaped, did.laid_out), (0, 0), "scroll step {step}: {did:?}");
    }
    assert!(t.scroll.offset().y < before.y - px(1000.0), "it scrolled: {:?}", t.scroll.offset());
    // The same with the keys elsewhere, in the colors that go with that: the
    // fences hide, and no text is shaped again for its color.
    t.update(|_, window, cx| window.blur(cx));
    t.settle();
    let did = t.wheel(90.0);
    assert_eq!((did.shaped, did.laid_out), (0, 0), "unfocused: {did:?}");
}

/// A theme that changes paints every row in its colors without shaping one.
#[gpui::test]
fn a_new_theme_shapes_nothing(cx: &mut TestAppContext) {
    let mut t = T::open(cx, &sample::document(400));
    t.cx.update(|_, cx| {
        let light = crate::theme::Theme::resolve(shelbi_state::ThemePreference::Light, gpui::WindowAppearance::Light);
        crate::theme::install(light, cx);
    });
    let did = t.work(|_, _, cx| cx.notify());
    assert_eq!((did.shaped, did.laid_out), (0, 0), "{did:?}");
}

/// The rows painted, and the checkboxes that take the pointer, are the
/// window's worth: the same in a document twenty times as long, wherever
/// it's scrolled to.
#[gpui::test]
fn rows_painted_go_by_the_window_not_the_document(cx: &mut TestAppContext) {
    let mut at = Vec::new();
    for lines in [250, 5000] {
        let text = sample::document(lines);
        let mut t = T::open(&mut cx.clone(), &text);
        for n in [1, sample::sections(lines) / 2, sample::sections(lines)] {
            t.caret_at(place(&text, n, "starts with"));
            let did = t.work(|_, _, cx| cx.notify());
            assert!(did.painted > 10 && did.painted < 80, "{lines} lines, section {n}: {did:?}");
            assert!(did.checks <= 8, "{lines} lines, section {n}: {did:?}");
            if n > 1 && n < sample::sections(lines) {
                at.push((did.painted, did.checks));
            }
        }
    }
    assert_eq!(at[0], at[1], "the same place in a short document and a long one");
}

/// A letter typed shapes the text it went into, at the top, the middle and
/// the end, in a paragraph, a list, a code block and a table's cell.
#[gpui::test]
fn a_keystroke_shapes_what_it_changed(cx: &mut TestAppContext) {
    let text = sample::document(2000);
    let mut t = T::open(cx, &text);
    let last = sample::sections(2000);
    for n in [1, last / 2, last] {
        for (what, most) in [
            (" starts with", 1),
            ("point about", 1),
            (" Details of", 1),
            ("quote that", 1),
            ("total > 100", 1),
            // The cell as its column measures it, and as it wraps in it.
            ("Short", 2),
        ] {
            let at = place(&t.text(), n, what);
            t.caret_at(at);
            let did = t.type_text("x");
            assert!((1..=most).contains(&did.shaped), "{what:?} in section {n}: {did:?}");
            assert_eq!(did.laid_out, 1, "{what:?} in section {n}: {did:?}");
        }
    }
    // A line more, and one fewer: the rows under it only move.
    t.caret_at(place(&text, last / 2, " starts with"));
    let split = t.work(|e, _, cx| e.edit(cx, |m| {
        m.enter();
    }));
    assert!((1..=2).contains(&split.shaped), "Enter: {split:?}");
    let joined = t.work(|e, _, cx| e.edit(cx, |m| m.backspace(false)));
    assert!((1..=2).contains(&joined.shaped), "Backspace: {joined:?}");
}

/// Composing in an input method shapes the row it's in, each time.
#[gpui::test]
fn a_composition_shapes_its_row(cx: &mut TestAppContext) {
    let text = sample::document(1000);
    let mut t = T::open(cx, &text);
    t.caret_at(place(&text, 12, " starts with"));
    for part in ["に", "にほ", "にほん"] {
        let did = t.work(|e, window, cx| e.replace_and_mark_text_in_range(None, part, None, window, cx));
        assert_eq!(did.shaped, 1, "{part}: {did:?}");
        t.as_if_new(part);
    }
    let did = t.type_text("日本");
    assert_eq!(did.shaped, 1, "committed: {did:?}");
    t.as_if_new("committed");
}

/// Whatever is done to it, a document lays out as it would have with nothing
/// kept.
#[gpui::test]
fn a_kept_layout_is_the_one_made_new(cx: &mut TestAppContext) {
    let text = sample::document(240);
    let mut t = T::open(cx, &text);
    t.as_if_new("opened");
    for what in [" starts with", "point about", "Nested", "do for 3", "Second of", "quote that", "alpha 3", "Reads the", "total > 100", "fn section", "Picture 3"] {
        let at = place(&t.text(), 3, what);
        t.caret_at(at);
        t.as_if_new(&format!("the caret at {what:?}"));
        for typed in ["x", " several words that take the line past where it wrapped", "`code` and **bold**", "é日本🙂"] {
            t.type_text(typed);
            t.as_if_new(&format!("{typed:?} at {what:?}"));
        }
        t.update(|e, _, cx| e.edit(cx, |m| {
            m.enter();
        }));
        t.as_if_new(&format!("Enter at {what:?}"));
        t.update(|e, _, cx| e.edit(cx, |m| m.backspace(false)));
        t.as_if_new(&format!("Backspace at {what:?}"));
        for _ in 0..3 {
            t.update(|e, _, cx| e.edit(cx, |m| {
                m.undo();
            }));
            t.as_if_new(&format!("undone at {what:?}"));
        }
    }
    // A wider and a narrower window, and a bigger text.
    for w in [1200.0, 500.0, 330.0, 900.0] {
        t.cx.simulate_resize(size(px(w), px(800.0)));
        t.as_if_new(&format!("{w} wide"));
    }
    t.update(|e, _, cx| e.set_body_size(18.0, cx));
    t.as_if_new("a bigger body");
    // Another's change, in two places, with the caret where it was.
    let now = t.text();
    let theirs = now.replace("## Section 2\n", "## Section two\n\nA new paragraph.\n").replace("- Nested under it, number 5\n", "");
    assert_ne!(theirs, now);
    t.update(|e, _, cx| e.set_from_outside(&theirs, cx));
    t.as_if_new("changed elsewhere");
    t.update(|e, _, cx| e.set_from_outside("Short.\n", cx));
    t.as_if_new("all but gone");
    t.update(|e, _, cx| e.set_from_outside(&theirs, cx));
    t.as_if_new("and back");
}

/// Every visual line, top to bottom.
fn all(l: &DocLayout) -> Vec<Visual> {
    (0..l.rows.len()).flat_map(|r| l.visuals(r)).collect()
}

/// The line under a point, and the lines above and below one, are the ones
/// a walk through the whole document finds.
#[gpui::test]
fn lines_are_found_where_a_walk_finds_them(cx: &mut TestAppContext) {
    let mut t = T::open(cx, &sample::document(160));
    let l = t.read(|e| e.painted.as_ref().unwrap().layout.clone());
    let all = all(&l);
    assert!(all.len() > 100);
    let mut y = -40.0;
    while y < l.height.as_f32() + 40.0 {
        let away = |v: &Visual| {
            let (top, end) = (v.top.as_f32(), (v.top + v.height).as_f32());
            if top <= y && y < end { -1.0 } else if y < top { top - y } else { y - end }
        };
        let want = all.iter().min_by(|a, b| away(a).total_cmp(&away(b))).unwrap();
        assert_eq!(l.visual_at_y(px(y)), *want, "at {y}");
        y += 3.5;
    }
    for (i, v) in all.iter().enumerate() {
        for by in [-15i32, -1, 1, 15] {
            let want = usize::try_from(i as i32 + by).ok().and_then(|to| all.get(to)).copied();
            assert_eq!(l.step(v, by), want, "{by} from line {i}");
        }
    }
}

/// What a frame paints of a selection or of find's matches is the whole
/// document's, cut to the rows that show.
#[gpui::test]
fn what_shows_of_a_selection_and_of_finds_matches_is_all_of_it(cx: &mut TestAppContext) {
    let text = sample::document(400);
    let mut t = T::open(cx, &text);
    t.caret_at(place(&text, 5, " starts with"));
    t.read(|e| {
        let (doc, l) = (e.model.doc(), &e.painted.as_ref().unwrap().layout);
        let rows = l.rows_in(px(2000.0)..px(2800.0));
        assert!(rows.len() > 5 && rows.len() < 60, "{rows:?}");
        let (top, end) = (l.rows[rows.start].top, l.rows[rows.end - 1].top + l.rows[rows.end - 1].height);
        let inside = |b: &gpui::Bounds<gpui::Pixels>| b.top() >= top && b.bottom() <= end;
        // All of it, and one starting and ending off screen.
        for sel in [0..text.len(), 40..text.len() - 40] {
            let whole = l.selection(doc, sel.clone(), 0..l.rows.len());
            let want: Vec<_> = whole.into_iter().filter(inside).collect();
            assert!(!want.is_empty());
            assert_eq!(l.selection(doc, sel, rows.clone()), want);
        }
        let matches = e.model.find_all("of");
        assert!(matches.len() > 50);
        let want: Vec<_> = l.found(doc, &matches).into_iter().filter(|f| inside(&f.bounds)).collect();
        assert!(!want.is_empty());
        assert_eq!(l.found_in(doc, &matches, rows), want);
        assert_eq!(l.found_in(doc, &matches, 0..l.rows.len()), l.found(doc, &matches));
    });
}

/// A drag held past the window's bottom runs on through rows that weren't
/// on screen, and one back past its top takes it back.
#[gpui::test]
fn a_drag_past_the_edge_selects_rows_off_screen(cx: &mut TestAppContext) {
    let text = sample::document(1000);
    let mut t = T::open(cx, &text);
    let from = place(&text, 1, " starts with");
    let at = t.read(|e| e.point_of(from)).unwrap();
    t.cx.simulate_mouse_down(at, gpui::MouseButton::Left, Modifiers::none());
    let mut ends = Vec::new();
    for i in 0..30 {
        let to = point(px(300.0 + (i % 2) as f32), px(820.0));
        t.cx.simulate_mouse_move(to, gpui::MouseButton::Left, Modifiers::none());
        t.frame();
        t.frame();
        ends.push(t.read(|e| e.model.head()));
    }
    assert!(ends.windows(2).all(|w| w[0] <= w[1]), "{ends:?}");
    assert!(*ends.last().unwrap() > place(&text, 2, "## Section"), "past the first screen: {ends:?}");
    assert!(t.scroll.offset().y < px(-100.0));
    assert_eq!(t.read(|e| e.model.anchor()), from);
    t.cx.simulate_mouse_up(point(px(300.0), px(820.0)), gpui::MouseButton::Left, Modifiers::none());
}

/// A checkbox far down ticks where it's drawn once it's scrolled to.
#[gpui::test]
fn a_checkbox_far_down_ticks(cx: &mut TestAppContext) {
    let text = sample::document(3000);
    let mut t = T::open(cx, &text);
    let at = place(&text, 60, "Something to do");
    t.caret_at(at);
    let row = t.read(|e| e.model.doc().row_of(at));
    let check = t.read(|e| e.check_point(row)).unwrap();
    t.cx.simulate_click(check, Modifiers::none());
    assert!(t.text().contains("- [x] Something to do for 60\n"), "ticked");
    t.as_if_new("ticked");
}

/// A picture that lands late far above what shows moves the rows under it,
/// and shapes none of them.
#[gpui::test]
fn a_late_picture_moves_the_rows_under_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = std::env::temp_dir().join(format!("shblong-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let text = sample::document(1000);
    let base = ImageBase { root: Some(root.clone()), doc: "long.md".into(), far: None };
    let mut t = T::open_with(cx, &text, Some(base));
    let at = place(&text, 20, " starts with");
    t.caret_at(at);
    let row = t.read(|e| e.model.doc().row_of(at));
    let top = t.read(|e| e.row_metrics(row)).unwrap().0;
    image::RgbaImage::from_pixel(200, 120, image::Rgba([90, 90, 160, 255])).save(root.join(sample::image(2))).unwrap();
    let mut shaped = 0;
    for _ in 0..200 {
        let did = t.work(|_, _, cx| cx.notify());
        shaped += did.shaped;
        t.cx.run_until_parked();
        if t.read(|e| e.row_metrics(row)).unwrap().0 > top + 80.0 {
            // (While it loads, its placeholder says so.)
            assert!(shaped <= 1, "{shaped} texts shaped");
            t.as_if_new("the picture landed");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the picture never landed");
}
