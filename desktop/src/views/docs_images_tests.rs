//! A document's images (`docs-inline-images`): drawn in place at their own
//! size and no wider than the column, read from the docs space (beside the
//! document, else at the space's root), a missing one or one a remote
//! window can't read as its alt text in a small box, and a click on one
//! showing its row's source to edit.

use std::path::{Path, PathBuf};

use gpui::{Bounds, Modifiers, Pixels, TestAppContext};

use super::tests::{FakeHub, T};

const DOC: &str = "Plans/shots.md";

const BODY: &str = "# Shots\n\nIntro.\n\n![Wide](assets/wide.png)\n\n![Chip](chip.png) ![Chip](chip.png)\n\n![Gone](gone.png) and text\n";

/// A docs space on disk holding the images `BODY` names (but `gone.png`):
/// `Plans/assets/wide.png` (2400 by 300) beside the document, `chip.png` (80
/// by 40) at the root.
fn space(line: u32) -> PathBuf {
    let root = std::env::temp_dir().join(format!("shbdi-{}-{line}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("Plans/assets")).unwrap();
    image::RgbaImage::from_pixel(2400, 300, image::Rgba([40, 80, 120, 255]))
        .save(root.join("Plans/assets/wide.png"))
        .unwrap();
    image::RgbaImage::from_pixel(80, 40, image::Rgba([120, 80, 40, 255]))
        .save(root.join("chip.png"))
        .unwrap();
    root
}

fn hub_at(root: &Path) -> FakeHub {
    let mut hub = FakeHub::sample();
    hub.status.as_mut().unwrap().root = root.display().to_string();
    hub.entries.insert(DOC.into(), (false, "Shots".into(), BODY.into()));
    hub
}

impl T {
    /// Open `DOC` and let its images load (decoded off the UI thread).
    fn open_shots(&mut self) {
        self.update(|v, window, cx| v.open_doc(DOC, window, cx));
        self.asked();
        for _ in 0..3 {
            self.draw();
        }
    }

    fn figures(&mut self, row: usize) -> Vec<(String, Bounds<Pixels>)> {
        let editor = self.read(|v| v.doc_editor()).expect("the editor shows");
        editor.read_with(&self.cx, |e, _| e.figures(row))
    }

    fn kinds(&mut self, row: usize) -> Vec<String> {
        self.figures(row).into_iter().map(|(k, _)| k).collect()
    }

    fn body(&mut self) -> String {
        let editor = self.read(|v| v.doc_editor()).expect("the editor shows");
        editor.read_with(&self.cx, |e, _| e.text().to_string())
    }
}

#[gpui::test]
fn a_documents_images_draw_in_place_at_their_size_within_the_column(cx: &mut TestAppContext) {
    let root = space(line!());
    let mut t = T::open(cx, hub_at(&root));
    t.open_shots();
    let editor = t.read(|v| v.doc_editor()).unwrap();
    let width = editor.read_with(&t.cx, |e, _| e.painted_width()).unwrap();

    // The heading and the intro are text.
    assert!(t.figures(0).is_empty() && t.figures(1).is_empty());
    // The wide one, beside the document, fills the column at its ratio.
    let wide = t.figures(2);
    assert_eq!(wide.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["image"]);
    let b = wide[0].1;
    assert!((b.size.width.as_f32() - width).abs() < 0.5, "{b:?} in {width}");
    assert!((b.size.height.as_f32() - width / 8.0).abs() < 0.5, "{b:?}");
    // The chips, from the space's root, at their own size, side by side.
    let chips = t.figures(3);
    assert_eq!(chips.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["image", "image"]);
    for (_, c) in &chips {
        assert_eq!((c.size.width.as_f32(), c.size.height.as_f32()), (80.0, 40.0));
    }
    assert_eq!(chips[0].1.top(), chips[1].1.top());
    assert!(chips[1].1.left() > chips[0].1.right());
    // A missing one is its alt text, then the text after it.
    assert_eq!(t.kinds(4), ["placeholder: Gone \u{b7} Image missing", "text"]);

    // Without an image base (the task pane's editor) they're source.
    editor.update(&mut t.cx, |e, cx| e.set_image_base(None, cx));
    t.draw();
    assert!((2..=4).all(|row| t.figures(row).is_empty()));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_click_on_an_image_shows_its_source_to_edit(cx: &mut TestAppContext) {
    let root = space(line!());
    let mut t = T::open(cx, hub_at(&root));
    t.open_shots();
    let image = t.figures(2)[0].1;
    let start = BODY.find("![Wide]").unwrap();

    // Its left half puts the caret before it, and the row shows its source.
    let left = gpui::point(image.left() + gpui::px(10.0), image.center().y);
    t.cx.simulate_click(left, Modifiers::none());
    t.draw();
    let editor = t.read(|v| v.doc_editor()).unwrap();
    assert_eq!(editor.read_with(&t.cx, |e, _| e.model.selection()), start..start);
    assert!(t.figures(2).is_empty(), "the row is its source while the caret is in it");
    assert!(!t.figures(3).is_empty(), "the rest still draw");
    t.cx.simulate_input("x");
    t.cx.run_until_parked();
    assert!(t.body().contains("\nx![Wide](assets/wide.png)\n"));

    // A click past the middle of another image puts the caret after it.
    let chip = t.figures(3)[1].1;
    let right = gpui::point(chip.right() - gpui::px(5.0), chip.center().y);
    t.cx.simulate_click(right, Modifiers::none());
    t.draw();
    let second = BODY.rfind("![Chip](chip.png)").unwrap() + "![Chip](chip.png)".len() + 1;
    assert_eq!(editor.read_with(&t.cx, |e, _| e.model.selection()), second..second);
    // The edited row draws again, the caret out of it: the typed text,
    // then the image.
    assert_eq!(t.kinds(2), ["text", "image"]);
    assert!(t.figures(3).is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_remote_docs_shows_its_local_images_as_their_alt_text(cx: &mut TestAppContext) {
    let root = space(line!());
    let mut t = T::open(cx, hub_at(&root));
    t.update(|v, _, _| v.local = false);
    t.open_shots();
    assert_eq!(t.kinds(2), ["placeholder: Wide \u{b7} Image not available here"]);
    let _ = std::fs::remove_dir_all(&root);
}
