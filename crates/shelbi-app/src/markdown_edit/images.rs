//! Images drawn in place (`docs-inline-images`): which rows a view draws
//! with their images, and what each such row draws, in order.
//!
//! An image's source (`![alt](src)`) is text like any other in the model
//! ([`super::blocks::Row::images`] says where each one is), so typing,
//! undo and saving never see a picture. A view that draws images draws a row
//! holding any as its [`Piece`]s, the images in place of their source and
//! the text around them as text, while the selection is elsewhere
//! ([`Doc::image_rows`]); a caret put in the row, or a selection over it,
//! shows the row's source to be edited, as a table's grid and a code block's
//! fences do. Images one after another (with only spaces or line breaks
//! between them) sit side by side, wrapping; text between images breaks the
//! row into lines of its own.

use std::ops::Range;

use super::blocks::{Doc, Row};

/// A stretch of an image row, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Text: a display range of the row, trimmed of the space around the
    /// images beside it.
    Text(Range<usize>),
    /// Images one after another: indices into [`Row::images`].
    Images(Range<usize>),
}

impl Row {
    /// What the row draws when it draws its images: its text and images in
    /// order (no pieces for a row without images).
    pub fn pieces(&self) -> Vec<Piece> {
        let mut out: Vec<Piece> = Vec::new();
        let mut at = 0;
        for (i, image) in self.images.iter().enumerate() {
            let start = self.display_of(image.source.start).max(at);
            let end = self.display_of(image.source.end).max(start);
            let between = trimmed(&self.display, at..start);
            match (between, out.last_mut()) {
                (None, Some(Piece::Images(run))) => run.end = i + 1,
                (between, _) => {
                    out.extend(between.map(Piece::Text));
                    out.push(Piece::Images(i..i + 1));
                }
            }
            at = end;
        }
        if !out.is_empty() {
            out.extend(trimmed(&self.display, at..self.display.len()).map(Piece::Text));
        }
        out
    }
}

/// `range` of `text` without the whitespace at its ends, or `None` when
/// that leaves nothing.
fn trimmed(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let s = text.get(range.clone())?;
    let lead = s.len() - s.trim_start().len();
    let trail = s.len() - s.trim_end().len();
    (lead < s.len()).then(|| range.start + lead..range.end - trail)
}

impl Doc {
    /// Which rows a view that draws images draws with them: every text row
    /// (a paragraph, heading, list item or quote) holding an image, unless
    /// `selection` (`None` for a view without the keys) touches it. One entry
    /// per row.
    pub fn image_rows(&self, selection: Option<Range<usize>>) -> Vec<bool> {
        self.rows
            .iter()
            .map(|r| {
                let touched = selection
                    .as_ref()
                    .is_some_and(|s| s.start <= r.lines.end && r.lines.start <= s.end);
                r.is_text() && !r.images.is_empty() && !touched
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(src: &str) -> Vec<String> {
        let doc = Doc::parse(src);
        let row = doc.rows.iter().find(|r| !r.images.is_empty()).unwrap();
        row.pieces()
            .into_iter()
            .map(|p| match p {
                Piece::Text(r) => format!("text {:?}", &row.display[r]),
                Piece::Images(r) => {
                    let urls: Vec<&str> = row.images[r].iter().map(|i| i.url.as_str()).collect();
                    format!("images {}", urls.join(" "))
                }
            })
            .collect()
    }

    #[test]
    fn a_row_finds_its_images_in_source_offsets() {
        let src = "Intro.\n\n- see ![A *b*](a.png) and\n  ![](b.png)\n";
        let doc = Doc::parse(src);
        let item = &doc.rows[1];
        assert_eq!(item.images.len(), 2);
        assert_eq!(&src[item.images[0].source.clone()], "![A *b*](a.png)");
        assert_eq!(item.images[0].alt, "A *b*");
        assert_eq!(&src[item.images[1].source.clone()], "![](b.png)");
        assert!(doc.rows[0].images.is_empty());
        // Code keeps its images as text.
        assert!(Doc::parse("```\n![a](a.png)\n```\n").rows.iter().all(|r| r.images.is_empty()));
    }

    #[test]
    fn images_side_by_side_are_one_run_and_text_splits_them() {
        assert_eq!(pieces("![a](a.png)\n"), ["images a.png"]);
        assert_eq!(pieces("![a](a.png) ![b](b.png)\n![c](c.png)\n"), ["images a.png b.png c.png"]);
        assert_eq!(
            pieces("Before ![a](a.png) middle ![b](b.png) ![c](c.png) after.\n"),
            ["text \"Before\"", "images a.png", "text \"middle\"", "images b.png c.png", "text \"after.\""]
        );
        assert_eq!(pieces("**Bold** ![a](a.png)\n"), ["text \"Bold\"", "images a.png"]);
        assert_eq!(pieces("[![badge](b.svg)](https://x.dev)\n"), ["images b.svg"]);
        assert!(Doc::parse("No images.\n").rows[0].pieces().is_empty());
    }

    #[test]
    fn a_row_draws_its_images_unless_the_selection_touches_it() {
        let src = "# Title\n\n![a](a.png)\n\nText.\n\n| ![t](t.png) |\n| --- |\n";
        let doc = Doc::parse(src);
        let image = src.find("![a]").unwrap();
        let rows: Vec<bool> = doc.image_rows(None);
        let at = doc.row_of(image);
        assert!(rows[at]);
        // Only the image's row; a table's cell keeps its source.
        assert_eq!(rows.iter().filter(|r| **r).count(), 1);
        // The caret at either edge of the row, or a selection over it.
        assert!(!doc.image_rows(Some(image..image))[at]);
        let end = image + "![a](a.png)".len();
        assert!(!doc.image_rows(Some(end..end))[at]);
        assert!(!doc.image_rows(Some(0..src.len()))[at]);
        let text = src.find("Text").unwrap();
        assert!(doc.image_rows(Some(text..text))[at]);
        assert!(doc.image_rows(Some(0..2))[at]);
    }
}
