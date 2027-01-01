//! The layouts an editor keeps between frames (`long-docs-slow`). A caret's
//! blink, a scroll step or the pointer over the text draws the last one
//! again; anything a layout is made of ([`Inputs`]) makes a new one, which
//! keeps the shaping of every row that reads as it did ([`Was`]).

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Pixels, Window};
use shelbi_app::diff::highlight::SyntaxSpan;
use shelbi_app::markdown_edit::Doc;

use super::layout::{layout, Code, DocLayout, Field, Picture, Sizing, Was};
use crate::theme::Theme;

/// Everything a layout is made of but its width. The theme isn't: no color
/// is kept in one.
#[derive(Clone)]
pub struct Inputs {
    /// The editor's own, so the same one is the same document: an edit
    /// makes another.
    pub doc: Arc<Doc>,
    pub field: Field,
    /// The composition, in source offsets.
    pub marked: Option<Range<usize>>,
    pub sizing: Sizing,
    pub hidden: Rc<Vec<bool>>,
    pub spans: Rc<Vec<Vec<SyntaxSpan>>>,
    pub grid: Rc<Vec<bool>>,
    pub images: Rc<Vec<bool>>,
    pub pictures: Rc<HashMap<String, Picture>>,
    pub scroll: HashMap<usize, Pixels>,
}

impl Inputs {
    /// Whether they lay out as `other` does.
    fn same(&self, other: &Inputs) -> bool {
        fn same<T: PartialEq>(a: &Rc<T>, b: &Rc<T>) -> bool {
            Rc::ptr_eq(a, b) || a == b
        }
        Arc::ptr_eq(&self.doc, &other.doc)
            && Rc::ptr_eq(&self.spans, &other.spans)
            && self.field == other.field
            && self.marked == other.marked
            && self.sizing == other.sizing
            && self.scroll == other.scroll
            && same(&self.hidden, &other.hidden)
            && same(&self.grid, &other.grid)
            && same(&self.images, &other.images)
            && same(&self.pictures, &other.pictures)
    }
}

/// How many widths a layout is kept at. gpui asks for the editor's height
/// many times a frame, at the width it gets and at others it tries (36 times
/// at four widths in a document's pane). Room to spare: one width more than
/// this holds, asked for in turn, would find none of them.
const WIDTHS: usize = 8;

/// A document's layouts, by width, the last one used at the end.
struct Laid {
    inputs: Inputs,
    at: Vec<(Pixels, Rc<DocLayout>)>,
}

impl Laid {
    /// Its layout at `width`, or the last one used.
    fn nearest(&self, width: Pixels) -> Option<Was<'_>> {
        let (_, layout) = self.at.iter().find(|(w, _)| *w == width).or(self.at.last())?;
        Some(Was { doc: &self.inputs.doc, layout, spans: &self.inputs.spans })
    }
}

/// The layouts last made.
#[derive(Default)]
pub struct Keep {
    now: Option<Laid>,
    /// The ones before the last change, for the widths not asked for since.
    before: Option<Laid>,
}

impl Keep {
    /// Lay out `inputs` from here on, with the layouts there are if they're
    /// of the same.
    pub fn show(&mut self, inputs: Inputs) {
        if self.now.as_ref().is_none_or(|now| !now.inputs.same(&inputs)) {
            self.before = self.now.replace(Laid { inputs, at: Vec::new() });
        }
    }

    /// The layout at `width` of what was last shown (which something was).
    pub fn at(&mut self, width: Pixels, theme: &Theme, window: &mut Window) -> Rc<DocLayout> {
        let now = self.now.as_mut().expect("inputs are shown before a layout is asked for");
        if let Some(i) = now.at.iter().position(|(w, _)| *w == width) {
            let had = now.at.remove(i);
            now.at.push(had);
            return now.at[now.at.len() - 1].1.clone();
        }
        let inputs = &now.inputs;
        let code = Code {
            hidden: &inputs.hidden,
            spans: &inputs.spans,
            grid: &inputs.grid,
            scroll: Some(&inputs.scroll),
            images: &inputs.images,
            pictures: Some(&inputs.pictures),
        };
        // What changed was shaped for another width, and the rest for this
        // one before the change.
        let was: Vec<Was<'_>> = [now.nearest(width), self.before.as_ref().and_then(|b| b.nearest(width))].into_iter().flatten().collect();
        let laid = layout(&inputs.doc, inputs.field, width, inputs.marked.clone(), code, inputs.sizing, &was, theme, window);
        let laid = Rc::new(laid);
        if now.at.len() == WIDTHS {
            now.at.remove(0);
        }
        now.at.push((width, laid.clone()));
        laid
    }
}

#[cfg(test)]
impl Keep {
    /// What the last layout used is of, and its width.
    pub fn last(&self) -> Option<(&Inputs, Pixels)> {
        let now = self.now.as_ref()?;
        Some((&now.inputs, now.at.last()?.0))
    }
}
