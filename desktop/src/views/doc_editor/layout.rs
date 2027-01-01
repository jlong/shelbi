//! Where a [`Doc`]'s rows land: each row's shaped lines, gutter and block
//! chrome at a width, and the geometry the editor asks of them (where a
//! caret goes, what a point hits, the visual line above or below).
//!
//! Offsets here are display offsets of a row unless named `src`; positions
//! are relative to the editor element's origin.
//!
//! A fenced code block's lines take their syntax colors ([`Code::spans`],
//! the diff view's classes and colors, `theme::diff::syntax_color`), and its
//! fence rows are left out while the caret is elsewhere ([`Code::hidden`]):
//! a hidden row takes no room and no visual line, so the caret and the
//! pointer can't land in it, and the block's padding wraps what's shown.
//!
//! A table drawn as a grid ([`Code::grid`]) lays its lines out as rows of
//! cells ([`TableLayout`], [`CellLayout`]): each column as wide as its
//! content wants while the table fits, its cells wrapping inside their
//! column when it doesn't, and the grid scrolling sideways inside its own box
//! when even its narrowest columns are wider than the editor. A grid row is
//! one visual line as tall as the row, so a click or a vertical move lands in
//! it and the source offset it picks is in the cell under the point
//! ([`DocLayout::source_at`], [`DocLayout::cell_near`]). The caret in a cell
//! goes by the cell's own lines ([`CellLayout::visuals`]).
//!
//! A row drawn with its images ([`Code::images`], `docs-inline-images`) lays
//! its [`Piece`]s out down the text's width ([`Figure`]): each image at its
//! own size, never wider than the text, images one after another side by
//! side and wrapping, the text between them as text, and an image with
//! nothing to draw (missing, unreadable, still loading, or on another
//! machine) as a small box holding its alt text. Like a grid row it is one
//! visual line as tall as all of it, and a click picks the source offset by
//! the piece under the point: an image's start or end, by the half it falls
//! in.
//!
//! A long document costs what changed and what shows (`long-docs-slow`). A
//! layout is made from the one before it ([`Was`]): a row, a cell or a piece
//! of an image row whose text, runs and room are what they were keeps its
//! shaping ([`Text`], shared), and only its place is worked out again. The
//! shaping keeps no colors (they're laid on as it's painted,
//! [`super::element`]), so a theme that changes, or a focus that moves,
//! shapes nothing. What looks a place up ([`DocLayout::rows_in`],
//! [`DocLayout::visual_at_y`], [`DocLayout::caret`]) goes to the rows it
//! needs, by their tops, rather than through every visual line.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::ops::{Deref, Range, RangeInclusive};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    font, point, px, size, Bounds, DecorationRun, Font, FontStyle, FontWeight, Hsla, LineLayout, Pixels, Point, RenderImage,
    ShapedRun, SharedString, StrikethroughStyle, TextAlign, TextRun, UnderlineStyle, Window, WrapBoundary, WrappedLineLayout,
};
use shelbi_app::diff::highlight::{SyntaxClass, SyntaxSpan};
use shelbi_app::markdown_edit::{column_widths, Align, CellAt, Doc, Gap, Marker, Piece, Row, RowKind, Style, TablePart};

use crate::elements::terminal::metrics::PRIMARY_FAMILY;
use crate::theme::diff::syntax_color;
use crate::theme::style::{Headings, Type, HEADING_AFTER_RULE, UI_FAMILY};
use crate::theme::Theme;

/// A list's indent per level, and the gutter its marker (bullet, number,
/// checkbox) sits in: the frame's 14pt check and 8pt before the text.
pub const INDENT: f32 = 22.0;
/// A code block's inset around its text.
const CODE_PAD: f32 = 8.0;
const CODE_INSET: f32 = 12.0;
/// A quote's bar and the room after it.
const QUOTE_INSET: f32 = 14.0;
/// The check's edge.
pub const CHECK: f32 = 14.0;
/// A table cell's padding.
const CELL_PAD_X: f32 = 10.0;
const CELL_PAD_Y: f32 = 6.0;
/// The narrowest a table column gets, and the widest its longest word can
/// hold it open (a longer word breaks).
const MIN_COLUMN: f32 = 40.0;
const MAX_WORD: f32 = 220.0;
/// The room under a table that scrolls sideways, for its scroll bar.
const SCROLL_ROOM: f32 = 8.0;
/// A grid's corners.
pub const TABLE_RADIUS: f32 = 6.0;
/// The room between an image row's pieces, and between images side by side.
const FIGURE_GAP: f32 = 8.0;
/// An image's corners.
pub const IMAGE_RADIUS: f32 = 4.0;
/// An image placeholder's padding.
pub const PLACEHOLDER_PAD_X: f32 = 8.0;
const PLACEHOLDER_PAD_Y: f32 = 4.0;

/// Which field the editor is: the title's one line, or the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Title,
    Body,
}

/// A row's marker in its gutter.
#[derive(Debug, Clone)]
pub enum Gutter {
    Bullet,
    Number(String),
    Check(bool),
}

/// How a doc's code and tables show: one entry per row in each (empty for
/// none).
#[derive(Debug, Clone, Copy, Default)]
pub struct Code<'a> {
    /// Rows left out (a block's fences, a grid's delimiter line, the caret
    /// elsewhere).
    pub hidden: &'a [bool],
    /// Each row's syntax spans, in display offsets.
    pub spans: &'a [Vec<SyntaxSpan>],
    /// Rows drawn as a table's grid rather than as their source.
    pub grid: &'a [bool],
    /// Each table's sideways scroll, by its block.
    pub scroll: Option<&'a HashMap<usize, Pixels>>,
    /// Rows drawn with their images rather than as their source.
    pub images: &'a [bool],
    /// What each image (by its destination, as written) has to draw.
    pub pictures: Option<&'a HashMap<String, Picture>>,
}

/// What an image has to draw, as the editor found it.
#[derive(Clone)]
pub enum Picture {
    /// Decoded.
    Ready(Arc<RenderImage>),
    /// Still loading: its placeholder, until it lands.
    Loading,
    /// Nothing to draw (yet), and why ("Image missing").
    Failed(SharedString),
}

impl PartialEq for Picture {
    /// Whether they draw the same: the same decoded image, or the same
    /// placeholder.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Picture::Ready(a), Picture::Ready(b)) => Arc::ptr_eq(a, b),
            (Picture::Loading, Picture::Loading) => true,
            (Picture::Failed(a), Picture::Failed(b)) => a == b,
            _ => false,
        }
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Picture::Ready(data) => write!(f, "Ready({:?})", data.size(0)),
            Picture::Loading => write!(f, "Loading"),
            Picture::Failed(why) => write!(f, "Failed({why:?})"),
        }
    }
}

/// One `\n`-separated line of a text, shaped: its glyphs, and where it wraps.
pub struct Line {
    /// Where it starts, in the text's display.
    pub start: usize,
    shaped: Arc<WrappedLineLayout>,
    /// Each visual line's own glyphs, for a line that wraps, made when it's
    /// first painted ([`Line::parts`]).
    parts: OnceCell<Vec<LineLayout>>,
}

impl Deref for Line {
    type Target = WrappedLineLayout;

    fn deref(&self) -> &WrappedLineLayout {
        &self.shaped
    }
}

impl Line {
    /// How many visual lines it takes.
    pub fn count(&self) -> usize {
        self.shaped.wrap_boundaries.len() + 1
    }

    /// Its visual lines, each as a line of its own whose glyphs keep their
    /// indexes in the whole one, so the whole line's colors paint each.
    pub fn parts(&self) -> &[LineLayout] {
        let whole = &self.shaped.unwrapped_layout;
        if self.shaped.wrap_boundaries.is_empty() {
            return std::slice::from_ref(whole);
        }
        self.parts.get_or_init(|| {
            let ends = self.shaped.wrap_boundaries.iter().copied();
            let end = WrapBoundary { run_ix: whole.runs.len(), glyph_ix: 0 };
            let mut from = WrapBoundary { run_ix: 0, glyph_ix: 0 };
            ends.chain([end])
                .map(|to| {
                    let part = part(whole, from, to);
                    from = to;
                    part
                })
                .collect()
        })
    }
}

/// The glyphs of `whole` from `from` up to `to`, set from its left edge.
fn part(whole: &LineLayout, from: WrapBoundary, to: WrapBoundary) -> LineLayout {
    let x = |b: WrapBoundary| whole.runs.get(b.run_ix).and_then(|r| r.glyphs.get(b.glyph_ix)).map_or(whole.width, |g| g.position.x);
    let left = x(from);
    let runs = (from.run_ix..=to.run_ix)
        .filter_map(|i| {
            let run = whole.runs.get(i)?;
            let a = if i == from.run_ix { from.glyph_ix } else { 0 };
            let b = if i == to.run_ix { to.glyph_ix } else { run.glyphs.len() };
            let glyphs: Vec<_> = run
                .glyphs
                .get(a..b)?
                .iter()
                .map(|g| {
                    let mut g = g.clone();
                    g.position.x -= left;
                    g
                })
                .collect();
            (!glyphs.is_empty()).then_some(ShapedRun { font_id: run.font_id, glyphs })
        })
        .collect();
    LineLayout {
        font_size: whole.font_size,
        width: x(to) - left,
        ascent: whole.ascent,
        descent: whole.descent,
        runs,
        len: whole.len,
    }
}

/// How a text was set, as far as its shaping goes.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Set {
    family: &'static str,
    size: f32,
    weight: FontWeight,
}

/// A text shaped and wrapped, shared by every layout it's the same in.
#[derive(Default)]
pub struct Text {
    lines: Vec<Line>,
    /// How it was set (`None` for no text: a row left out, or drawn as
    /// something else).
    set: Option<Set>,
    /// The width it was wrapped at (`None`: not wrapped).
    wrap: Option<Pixels>,
    /// The composition underlined in it, in display offsets.
    marked: Option<Range<usize>>,
}

impl Deref for Text {
    type Target = [Line];

    fn deref(&self) -> &[Line] {
        &self.lines
    }
}

impl Text {
    /// Whether shaping the same text in `set`, `marked` underlined, in
    /// `wrap` would come out as this did: always at the width it was wrapped
    /// at, and at any other its lines fit without wrapping.
    fn keeps(&self, set: Set, wrap: Pixels, marked: &Option<Range<usize>>) -> bool {
        self.set == Some(set) && self.marked == *marked && (self.wrap == Some(wrap) || self.fits(wrap))
    }

    /// Whether no line of it wraps, or would in `wrap`.
    fn fits(&self, wrap: Pixels) -> bool {
        self.lines.iter().all(|l| l.wrap_boundaries.is_empty() && l.unwrapped_layout.width <= wrap)
    }

    /// The height of its lines, `line_height` each (one for no text).
    fn height(&self, line_height: Pixels) -> Pixels {
        (line_height * self.lines.iter().map(Line::count).sum::<usize>() as f32).max(line_height)
    }
}

/// Shape `text` in `runs` at `f`'s size, wrapped at `wrap`.
fn shape(text: &str, f: &Face, runs: &[TextRun], wrap: Option<Pixels>, marked: Option<Range<usize>>, window: &mut Window) -> Text {
    super::work::count(|w| w.shaped += 1);
    let shaped = window
        .text_system()
        .shape_text(SharedString::from(text.to_string()), px(f.size), runs, wrap, None)
        .unwrap_or_default();
    let mut start = 0;
    let lines = shaped
        .into_iter()
        .map(|line| {
            let at = start;
            start += line.len() + 1;
            Line { start: at, shaped: Arc::clone(&line), parts: OnceCell::new() }
        })
        .collect();
    Text { lines, set: Some(f.set()), wrap, marked }
}

/// The colors and lines `runs` (setting a whole text) lay on `line` of it.
pub fn inks(runs: &[TextRun], line: &Line) -> Vec<DecorationRun> {
    let end = line.start + line.len();
    let mut out = Vec::new();
    let mut at = 0;
    for run in runs {
        let (a, b) = (at.max(line.start), (at + run.len).min(end));
        if a < b {
            out.push(DecorationRun {
                len: (b - a) as u32,
                color: run.color,
                background_color: run.background_color,
                underline: run.underline,
                strikethrough: run.strikethrough,
            });
        }
        at += run.len;
    }
    out
}

/// One piece of a row drawn with its images.
pub enum Figure {
    /// Text between images: its display range's start in the row, and its
    /// lines (offsets from that start) set from its bounds' origin.
    Text {
        bounds: Bounds<Pixels>,
        start: usize,
        lines: Rc<Text>,
        line_height: Pixels,
    },
    /// Image `index` of the row ([`Row::images`]) at its drawn size.
    Image {
        bounds: Bounds<Pixels>,
        index: usize,
        image: Arc<RenderImage>,
    },
    /// Image `index`'s alt text (and why there's no image) in a box.
    Placeholder {
        bounds: Bounds<Pixels>,
        index: usize,
        label: Label,
        line_height: Pixels,
    },
}

/// A placeholder's line: the alt text ("Image" without one), and why there's
/// no image after it (nothing while it loads).
#[derive(Clone)]
pub struct Label {
    pub text: SharedString,
    /// Where the why starts, when there is one.
    why: Option<usize>,
    line: Arc<LineLayout>,
    set: Set,
}

impl Label {
    fn of(alt: &str, why: Option<&str>) -> (String, Option<usize>) {
        let alt = alt.trim();
        let alt = if alt.is_empty() { "Image" } else { alt };
        match why {
            Some(why) => (format!("{alt} \u{00b7} {why}"), Some(alt.len())),
            None => (alt.to_string(), None),
        }
    }

    fn shape(alt: &str, why: Option<&str>, f: &Face, theme: &Theme, window: &mut Window) -> Label {
        super::work::count(|w| w.shaped += 1);
        let (text, why) = Self::of(alt, why);
        let run = |len: usize, color: Hsla| TextRun {
            len,
            font: Font { weight: f.weight, ..font(f.family) },
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match why {
            Some(at) => vec![run(at, f.color), run(text.len() - at, theme.muted)],
            None => vec![run(text.len(), theme.muted)],
        };
        let text = SharedString::from(text);
        let line = window.text_system().shape_line(text.clone(), px(f.size), &runs, None);
        Label { text, why, line: Arc::clone(&line), set: f.set() }
    }

    pub fn line(&self) -> &LineLayout {
        &self.line
    }

    /// Its colors: the alt text in the row's `color` and the why muted, or
    /// all of it muted while it loads.
    pub fn inks(&self, color: Hsla, theme: &Theme) -> Vec<DecorationRun> {
        let run = |len: usize, color: Hsla| DecorationRun {
            len: len as u32,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        match self.why {
            Some(at) => vec![run(at, color), run(self.text.len() - at, theme.muted)],
            None => vec![run(self.text.len(), theme.muted)],
        }
    }
}

impl Figure {
    pub fn bounds(&self) -> Bounds<Pixels> {
        match self {
            Figure::Text { bounds, .. } | Figure::Image { bounds, .. } | Figure::Placeholder { bounds, .. } => *bounds,
        }
    }
}

impl Code<'_> {
    fn hidden(&self, row: usize) -> bool {
        self.hidden.get(row).copied().unwrap_or(false)
    }

    fn grid(&self, row: usize) -> bool {
        self.grid.get(row).copied().unwrap_or(false)
    }

    fn spans(&self, row: usize) -> &[SyntaxSpan] {
        self.spans.get(row).map_or(&[], Vec::as_slice)
    }

    fn images(&self, row: usize) -> bool {
        self.images.get(row).copied().unwrap_or(false)
    }

    fn picture(&self, url: &str) -> Picture {
        self.pictures
            .and_then(|p| p.get(url))
            .cloned()
            .unwrap_or(Picture::Loading)
    }
}

pub struct RowLayout {
    /// The top of the row's text.
    pub top: Pixels,
    /// How tall all of it is (0 for a row left out).
    pub height: Pixels,
    /// The left edge of its text.
    pub left: Pixels,
    pub line_height: Pixels,
    /// Each `\n`-separated line of the display: where it starts, and its
    /// shaping.
    pub lines: Rc<Text>,
    pub gutter: Option<(Gutter, Bounds<Pixels>)>,
    /// Left out: no lines, no height, no visual line.
    pub hidden: bool,
    /// A grid row's cells (its `lines` are empty, its `line_height` the
    /// row's height).
    pub cells: Vec<CellLayout>,
    /// The table ([`DocLayout::tables`]) a grid row is in.
    pub table: Option<usize>,
    /// A row drawn with its images: its pieces (its `lines` are empty, its
    /// `line_height` the row's height).
    pub figures: Vec<Figure>,
}

/// A table cell drawn in its grid.
pub struct CellLayout {
    /// The cell, padding and all (the table's scroll applied).
    pub cell: Bounds<Pixels>,
    /// Its text's box: the cell less its padding.
    pub text: Bounds<Pixels>,
    /// Each `\n`-separated line of the cell's display: where it starts, and
    /// its shaping (wrapped to the column).
    pub lines: Rc<Text>,
    pub line_height: Pixels,
    pub align: TextAlign,
    /// What its text wants of its column (its widest line) and holds open
    /// (its widest word).
    want: f32,
    least: f32,
}

/// One visual line of a cell's text.
#[derive(Debug, Clone, Copy)]
pub struct CellVisual {
    /// The line of [`CellLayout::lines`] it's in.
    line: usize,
    /// The left edge and the top of its text.
    left: Pixels,
    top: Pixels,
    /// The display offsets (in the cell) it spans.
    pub start: usize,
    pub end: usize,
    /// Whether its line goes on under it.
    pub wraps: bool,
}

impl CellLayout {
    /// The cell's visual lines, top to bottom (one, empty, for no text).
    pub fn visuals(&self) -> Vec<CellVisual> {
        let mut out = Vec::new();
        let mut top = self.text.top();
        for (li, line) in self.lines.iter().enumerate() {
            let (off, l) = (line.start, &line.unwrapped_layout);
            let subs = sub_lines(line);
            let last = subs.len() - 1;
            for (k, (s, e)) in subs.into_iter().enumerate() {
                let shift = shift(self.align, self.text.size.width - (l.x_for_index(e) - l.x_for_index(s)));
                out.push(CellVisual {
                    line: li,
                    left: self.text.left() + shift,
                    top,
                    start: off + s,
                    end: off + e,
                    wraps: k < last,
                });
                top += self.line_height;
            }
        }
        if out.is_empty() {
            out.push(CellVisual {
                line: 0,
                left: self.text.left() + shift(self.align, self.text.size.width),
                top,
                start: 0,
                end: 0,
                wraps: false,
            });
        }
        out
    }

    /// The visual line display offset `d` sits on: the one starting at it
    /// when it falls on a wrap.
    pub fn visual_of(&self, visuals: &[CellVisual], d: usize) -> usize {
        visuals.iter().rposition(|v| v.start <= d).unwrap_or(0)
    }

    /// The caret's box for display offset `d`.
    pub fn caret(&self, d: usize) -> Bounds<Pixels> {
        let visuals = self.visuals();
        let v = visuals[self.visual_of(&visuals, d)];
        let x = self.lines.get(v.line).map_or(px(0.0), |line| {
            let (off, l) = (line.start, &line.unwrapped_layout);
            l.x_for_index(d.clamp(v.start, v.end) - off) - l.x_for_index(v.start - off)
        });
        Bounds {
            origin: point(v.left + x, v.top),
            size: size(px(1.5), self.line_height),
        }
    }

    /// The display offset on visual line `v` closest to `x`, in a cell
    /// showing `display`.
    pub fn offset_at_x(&self, v: &CellVisual, x: Pixels, display: &str) -> usize {
        let Some(line) = self.lines.get(v.line) else {
            return 0;
        };
        let (off, l) = (line.start, &line.unwrapped_layout);
        let i = l.closest_index_for_x(x - v.left + l.x_for_index(v.start - off)) + off;
        let mut i = i.clamp(v.start, v.end).min(display.len());
        // Past the end of a wrapped line: before the space it wrapped at.
        if i == v.end && v.wraps && i > v.start {
            i = shelbi_app::markdown_edit::prev_boundary(display, i);
        }
        while i > 0 && !display.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

/// How far a line leaving `room` free in its box is set in from the left.
fn shift(align: TextAlign, room: Pixels) -> Pixels {
    match align {
        TextAlign::Left => px(0.0),
        TextAlign::Center => room / 2.0,
        TextAlign::Right => room,
    }
}

/// A table drawn as a grid.
pub struct TableLayout {
    pub block: usize,
    /// The document's rows it's drawn for (its delimiter line's too).
    rows: RangeInclusive<usize>,
    /// The box it shows in: the grid's width, or the editor's when the grid
    /// is wider (it scrolls inside it), and the scroll bar's room.
    pub bounds: Bounds<Pixels>,
    /// The grid's outline (the scroll applied).
    pub grid: Bounds<Pixels>,
    /// The rules between its rows and its columns.
    pub rules: Vec<Bounds<Pixels>>,
    /// How far it can scroll (its grid's width past the box's).
    pub max_scroll: Pixels,
    /// The scroll bar's thumb, for a grid wider than its box.
    pub thumb: Option<Bounds<Pixels>>,
}

pub struct DocLayout {
    pub rows: Vec<RowLayout>,
    pub height: Pixels,
    /// Code (and raw source) blocks' backgrounds.
    pub blocks: Vec<Bounds<Pixels>>,
    /// Quote bars.
    pub bars: Vec<Bounds<Pixels>>,
    /// Thematic breaks.
    pub rules: Vec<Bounds<Pixels>>,
    /// Tables drawn as grids.
    pub tables: Vec<TableLayout>,
}

/// How a row's text is set: its font, size, line height and color.
pub struct Face {
    family: &'static str,
    size: f32,
    line_height: f32,
    weight: FontWeight,
    pub color: Hsla,
}

impl Face {
    fn set(&self) -> Set {
        Set { family: self.family, size: self.size, weight: self.weight }
    }
}

/// How the editor sets its text: [`super::DocEditor`]'s scale, body line
/// height and heading scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sizing {
    /// The body's size over [`Type::Base`]'s: every text size (but a
    /// heading's), line height, gap and inset in proportion.
    pub scale: f32,
    /// Body text's line height over its size, if set.
    pub body_line_height: Option<f32>,
    pub headings: Headings,
}

#[cfg(test)]
impl Sizing {
    /// The UI's own sizes, compact headings.
    pub const UI: Sizing = Sizing {
        scale: 1.0,
        body_line_height: None,
        headings: Headings::Compact,
    };
}

/// `row`'s face at `sizing.scale` (the body's size over [`Type::Base`]'s):
/// every size and line height in proportion, the line heights on whole
/// points, except a heading's, which keeps its level's size at any body size
/// ([`Headings::style`]). With `body_line_height`, a body row's line height
/// is instead its size times that ratio
/// ([`super::DocEditor::set_body_line_height`]).
pub fn face(field: Field, row: &Row, theme: &Theme, sizing: Sizing) -> Face {
    let Sizing {
        scale,
        body_line_height,
        headings,
    } = sizing;
    if let (Field::Body, RowKind::Heading(level)) = (field, &row.kind) {
        let h = headings.style(*level);
        return Face {
            family: UI_FAMILY,
            size: h.size,
            line_height: h.line_height,
            weight: h.weight,
            color: if h.secondary { theme.muted } else { theme.text_loud },
        };
    }
    let f = face_at_base(field, row, theme);
    let size = f.size * scale;
    let line_height = match body_line_height.filter(|_| is_body(field, row)) {
        Some(ratio) => size * ratio,
        None => f.line_height * scale,
    };
    Face {
        size,
        line_height: line_height.round(),
        ..f
    }
}

/// Whether `row` is body text: a paragraph, list item or quote (and the
/// blank lines and rules between them), not a heading, code or the title.
fn is_body(field: Field, row: &Row) -> bool {
    field == Field::Body
        && matches!(
            row.kind,
            RowKind::Empty | RowKind::Paragraph | RowKind::Item(_) | RowKind::Quote | RowKind::Rule
        )
}

/// `row`'s face at the UI's base size.
fn face_at_base(field: Field, row: &Row, theme: &Theme) -> Face {
    let ui = |ty: Type, color| Face {
        family: UI_FAMILY,
        size: ty.size(),
        line_height: ty.line_height(),
        weight: ty.weight(),
        color,
    };
    if field == Field::Title {
        return ui(Type::Title, theme.text_loud);
    }
    match &row.kind {
        RowKind::Quote => ui(Type::Base, theme.muted),
        RowKind::Code => Face {
            family: PRIMARY_FAMILY,
            size: 12.0,
            line_height: 18.0,
            weight: FontWeight::NORMAL,
            color: theme.foreground,
        },
        RowKind::Fence { .. } | RowKind::Raw | RowKind::Table(_) => Face {
            family: PRIMARY_FAMILY,
            size: 12.0,
            line_height: 18.0,
            weight: FontWeight::NORMAL,
            color: theme.muted,
        },
        _ => ui(Type::Base, theme.foreground),
    }
}

/// The color a code line's token paints, or `None` for the code's own: the
/// diff view's ([`syntax_color`]), but a comment is the code's text faded
/// rather than the muted role, which falls under 3:1 on a block in the light
/// theme at low contrast.
fn code_color(theme: &Theme, class: SyntaxClass) -> Option<Hsla> {
    match class {
        SyntaxClass::Comment => Some(Hsla {
            a: theme.foreground.a * 0.66,
            ..theme.foreground
        }),
        _ => syntax_color(theme, class),
    }
}

/// The room above a row.
fn gap(g: Gap) -> f32 {
    match g {
        Gap::None => 0.0,
        Gap::Tight => 4.0,
        Gap::List | Gap::Heading => 12.0,
        Gap::Block => 20.0,
    }
}

/// The runs that set `row`'s display in `f`, `marked` (display offsets)
/// underlined for an input method's composition, `syntax` (a code line's
/// highlights) in their classes' colors.
pub fn runs(
    row: &Row,
    f: &Face,
    marked: Option<std::ops::Range<usize>>,
    syntax: &[SyntaxSpan],
    theme: &Theme,
) -> Vec<TextRun> {
    let len = row.display.len();
    let mut cuts = vec![0, len];
    for (r, _) in &row.styles {
        cuts.extend([r.start, r.end]);
    }
    for s in syntax {
        let (a, b) = (s.range.start as usize, s.range.end as usize);
        if b <= len && row.display.is_char_boundary(a) && row.display.is_char_boundary(b) {
            cuts.extend([a, b]);
        }
    }
    if let Some(m) = &marked {
        cuts.extend([m.start.min(len), m.end.min(len)]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let base = Font {
        weight: f.weight,
        ..font(f.family)
    };
    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b {
            continue;
        }
        let s: Style = row.style_at(a);
        let mut fnt = base.clone();
        let mut color = f.color;
        let mut background = None;
        if s.bold {
            fnt.weight = FontWeight::BOLD;
        }
        if s.italic {
            fnt.style = FontStyle::Italic;
        }
        if s.code {
            fnt.family = PRIMARY_FAMILY.into();
            background = Some(theme.background);
        }
        if s.link {
            color = theme.link;
        }
        if s.raw {
            color = theme.muted;
        }
        if let Some(c) = syntax
            .iter()
            .find(|s| (s.range.start as usize) <= a && a < s.range.end as usize)
            .and_then(|s| code_color(theme, s.class))
        {
            color = c;
        }
        let in_marked = marked
            .as_ref()
            .is_some_and(|m| m.start <= a && b <= m.end && m.start < m.end);
        out.push(TextRun {
            len: b - a,
            font: fnt,
            color,
            background_color: background,
            underline: in_marked.then_some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(color),
                wavy: false,
            }),
            strikethrough: s.strike.then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(color),
            }),
        });
    }
    if out.is_empty() {
        out.push(TextRun {
            len: 0,
            font: base,
            color: f.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    out
}

/// The part of composition `marked` (source offsets) that `row` shows, in
/// display offsets.
pub fn marked_in(row: &Row, marked: Option<&Range<usize>>) -> Option<Range<usize>> {
    let m = marked.filter(|m| row.lines.start <= m.start && m.start <= row.lines.end)?;
    Some(row.display_of(m.start)..row.display_of(m.end.min(row.lines.end)))
}

/// [`marked_in`] for a table's cell, which a composition is inside of or
/// not in.
pub fn marked_in_cell(cell: &Row, marked: Option<&Range<usize>>) -> Option<Range<usize>> {
    marked_in(cell, marked.filter(|m| m.end <= cell.lines.end))
}

/// The distinct colors `row` is set in, with `syntax` its highlights.
#[cfg(test)]
pub fn run_colors(row: &Row, field: Field, syntax: &[SyntaxSpan], theme: &Theme) -> Vec<Hsla> {
    let mut out: Vec<Hsla> = Vec::new();
    for run in runs(row, &face(field, row, theme, Sizing::UI), None, syntax, theme) {
        if !out.contains(&run.color) {
            out.push(run.color);
        }
    }
    out
}

/// The room above `row`, the row shown before it `prev` (`None` for the
/// first): `body`, the body's own gap for it, except around a document's
/// headings, which take ContextStore's ([`Headings::style`]): a heading's
/// room above it (its margin and the previous heading's bottom collapsing
/// into the larger, as CSS's do), less after a rule, and the room it wants
/// under it before the next block (at least `block`, the body's gap between
/// blocks). An empty paragraph under a heading keeps the body's gap.
fn room_above(headings: Headings, prev: Option<&RowKind>, row: &RowKind, body: f32, block: f32) -> f32 {
    if headings != Headings::Document {
        return body;
    }
    let h = |level: &u8| headings.style(*level);
    match (prev, row) {
        (None, _) => body,
        (Some(RowKind::Rule), RowKind::Heading(_)) => HEADING_AFTER_RULE,
        (Some(RowKind::Heading(p)), RowKind::Heading(l)) => match (h(p).below, h(l).above) {
            (Some(b), Some(a)) => b.max(a),
            _ => body,
        },
        (Some(_), RowKind::Heading(l)) => h(l).above.map_or(body, |a| a.max(body)),
        (Some(RowKind::Heading(_)), RowKind::Empty) => body,
        (Some(RowKind::Heading(p)), _) => h(p).below.map_or(body, |b| b.max(block)),
        _ => body,
    }
}

/// A layout made before, to keep the shaping of what reads the same.
pub struct Was<'a> {
    pub doc: &'a Doc,
    pub layout: &'a DocLayout,
    pub spans: &'a [Vec<SyntaxSpan>],
}

/// Which of an earlier layout's rows each row was: an edit changes rows in
/// one place, so the ones above it and the ones below keep theirs.
struct Kept<'a> {
    was: &'a Was<'a>,
    /// How many rows from the top, and then from the bottom, read as they
    /// did.
    above: usize,
    below: usize,
    rows: usize,
}

/// Whether `a` and `b` read the same in the same styles.
fn reads_as(a: &Row, b: &Row) -> bool {
    a.display == b.display && a.styles == b.styles
}

impl<'a> Kept<'a> {
    fn new(doc: &Doc, was: &'a Was<'a>) -> Self {
        let (new, old) = (&doc.rows, &was.doc.rows);
        let (above, below) = if std::ptr::eq(doc, was.doc) {
            (new.len(), 0)
        } else {
            let above = new.iter().zip(old).take_while(|(a, b)| reads_as(a, b)).count();
            let rest = new.len().min(old.len()) - above;
            (above, new.iter().rev().zip(old.iter().rev()).take(rest).take_while(|(a, b)| reads_as(a, b)).count())
        };
        Kept { was, above, below, rows: new.len() }
    }

    /// Whether row `ri` is outside what changed.
    fn same(&self, ri: usize) -> bool {
        ri < self.above || ri + self.below >= self.rows
    }

    /// Row `ri` as it was laid out, and as it read then: where the rows
    /// changed, the one that was in its place.
    fn row(&self, ri: usize) -> Option<(&'a Row, &'a RowLayout, usize)> {
        let old = self.was.doc.rows.len();
        let at = if ri + self.below >= self.rows {
            old - (self.rows - ri)
        } else if ri + self.below < old {
            ri
        } else {
            return None;
        };
        Some((self.was.doc.rows.get(at)?, self.was.layout.rows.get(at)?, at))
    }

    /// Row `ri`'s text as it was shaped, if it reads as `row` does now, with
    /// `spans` its highlights.
    fn text(&self, ri: usize, row: &Row, spans: &[SyntaxSpan]) -> Option<&'a Rc<Text>> {
        let (old, laid, at) = self.row(ri)?;
        let had = self.was.spans.get(at).map_or(&[][..], Vec::as_slice);
        ((self.same(ri) || reads_as(old, row)) && had == spans).then_some(&laid.lines)
    }

    /// Cell `col` of row `ri` as it was laid out, if it reads as `cell` does
    /// now.
    fn cell(&self, ri: usize, col: usize, cell: &Row) -> Option<&'a CellLayout> {
        let (old, laid, _) = self.row(ri)?;
        let had = old.table()?.cells.get(col)?;
        (self.same(ri) || reads_as(had, cell)).then(|| laid.cells.get(col)).flatten()
    }

    /// Row `ri`'s figures as they were laid out, if it reads as `row` does
    /// now.
    fn figures(&self, ri: usize, row: &Row) -> &'a [Figure] {
        match self.row(ri) {
            Some((old, laid, _)) if self.same(ri) || reads_as(old, row) => &laid.figures,
            _ => &[],
        }
    }
}

/// Lay `doc` out at `width`, keeping the shaping of what reads as it did in
/// any of `was`. `marked` is the composition, in source offsets; `code` the rows
/// left out and the code lines' highlights; `sizing` the editor's scale
/// (every text size but a heading's, line height, gap and inset in
/// proportion; 1 for the UI's sizes), body line height and heading scale.
/// (`theme` tells runs of different colors apart, which are shaped apart; no
/// color is kept.)
#[allow(clippy::too_many_arguments)]
pub fn layout(
    doc: &Doc,
    field: Field,
    width: Pixels,
    marked: Option<std::ops::Range<usize>>,
    code: Code<'_>,
    sizing: Sizing,
    was: &[Was<'_>],
    theme: &Theme,
    window: &mut Window,
) -> DocLayout {
    let Sizing { scale, headings, .. } = sizing;
    super::work::count(|w| w.laid_out += 1);
    let kept: Vec<Kept<'_>> = was.iter().map(|was| Kept::new(doc, was)).collect();
    let no_text: Rc<Text> = Rc::default();
    let mut rows = Vec::with_capacity(doc.rows.len());
    let mut y = px(0.0);
    let mut blocks: Vec<Bounds<Pixels>> = Vec::new();
    let mut bars = Vec::new();
    let mut rules = Vec::new();
    let mut tables: Vec<TableLayout> = Vec::new();
    // Rows a table's grid already laid out.
    let mut skip = 0;
    // Each level's running number in an ordered list (`None` for bullets).
    let mut numbers: Vec<Option<u64>> = Vec::new();
    // The room a left-out row would have had above it, for the next one
    // shown (an opening fence's gap above its block).
    let mut carried = 0.0f32;
    let mut shown_any = false;
    // The last row shown.
    let mut prev_shown: Option<usize> = None;
    let room = |g: Gap| gap(g) * scale;
    let above = |prev: Option<usize>, row: &Row| {
        room_above(headings, prev.map(|i| &doc.rows[i].kind), &row.kind, room(row.gap), room(Gap::Block))
    };
    // The block of the row shown before or after `ri`, past left-out rows.
    let prev_block = |ri: usize| (0..ri).rev().find(|&i| !code.hidden(i)).and_then(|i| doc.rows[i].block);
    let next_block = |ri: usize| (ri + 1..doc.rows.len()).find(|&i| !code.hidden(i)).and_then(|i| doc.rows[i].block);
    for (ri, row) in doc.rows.iter().enumerate() {
        if ri < skip {
            continue;
        }
        if code.grid(ri) {
            let last = (ri..doc.rows.len())
                .take_while(|&i| code.grid(i) && doc.rows[i].block == row.block)
                .last()
                .unwrap_or(ri);
            if shown_any {
                y += px(above(prev_shown, row).max(carried));
            }
            carried = 0.0;
            shown_any = true;
            prev_shown = Some(last);
            numbers.clear();
            let block = row.block.unwrap_or(0);
            let scroll = code.scroll.and_then(|m| m.get(&block)).copied().unwrap_or(px(0.0));
            let at = Grid {
                top: y,
                width,
                scroll,
                index: tables.len(),
                marked: marked.clone(),
            };
            let (table, laid) = lay_table(doc, ri..=last, at, sizing, &kept, theme, window);
            y = table.bounds.origin.y + table.bounds.size.height;
            tables.push(table);
            rows.extend(laid);
            skip = last + 1;
            continue;
        }
        let f = face(field, row, theme, sizing);
        let lh = px(f.line_height);
        if code.hidden(ri) {
            if shown_any {
                carried = carried.max(room(row.gap));
            }
            rows.push(RowLayout {
                top: y,
                height: px(0.0),
                left: px(CODE_INSET * scale),
                line_height: lh,
                lines: no_text.clone(),
                gutter: None,
                hidden: true,
                cells: Vec::new(),
                table: None,
                figures: Vec::new(),
            });
            continue;
        }
        if shown_any {
            y += px(above(prev_shown, row).max(carried));
        }
        carried = 0.0;
        shown_any = true;
        prev_shown = Some(ri);
        let new_block = row.block.is_some() && prev_block(ri) != row.block;
        let ends_block = row.block.is_some() && next_block(ri) != row.block;
        if new_block {
            y += px(CODE_PAD * scale);
        }
        let level = px(row.level as f32 * INDENT * scale);
        let (left, gutter) = match &row.kind {
            RowKind::Item(item) => {
                numbers.truncate(row.level + 1);
                while numbers.len() <= row.level {
                    numbers.push(None);
                }
                let g = match (&item.marker, item.task) {
                    (_, Some(checked)) => {
                        numbers[row.level] = None;
                        Gutter::Check(checked)
                    }
                    (Marker::Bullet(_), None) => {
                        numbers[row.level] = None;
                        Gutter::Bullet
                    }
                    (Marker::Ordered { number, delim }, None) => {
                        let n = numbers[row.level].map_or(*number, |p| p + 1);
                        numbers[row.level] = Some(n);
                        Gutter::Number(format!("{n}{delim}"))
                    }
                };
                let gb = Bounds {
                    origin: point(level, y),
                    size: size(px(INDENT * scale), lh),
                };
                (level + px(INDENT * scale), Some((g, gb)))
            }
            RowKind::Quote => (px(QUOTE_INSET * scale), None),
            _ if row.block.is_some() => (px(CODE_INSET * scale), None),
            _ => {
                if row.level == 0 && !matches!(row.kind, RowKind::Empty) {
                    numbers.clear();
                } else {
                    numbers.truncate(row.level);
                }
                (level, None)
            }
        };
        let text_w = (width - left - if row.block.is_some() { px(CODE_INSET * scale) } else { px(0.0) }).max(px(20.0));
        let marked_here = marked_in(row, marked.as_ref());
        if code.images(ri) {
            let at = point(left, y);
            let had: Vec<&Figure> = kept.iter().flat_map(|k| k.figures(ri, row)).collect();
            let (figures, height) = lay_figures(row, &f, at, text_w, &code, scale, &had, theme, window);
            if row.kind == RowKind::Quote {
                bars.push(Bounds {
                    origin: point(px(0.0), y),
                    size: size(px(2.0), height),
                });
            }
            rows.push(RowLayout {
                top: y,
                height,
                left,
                line_height: height,
                lines: no_text.clone(),
                gutter,
                hidden: false,
                cells: Vec::new(),
                table: None,
                figures,
            });
            y += height;
            continue;
        }
        let spans = code.spans(ri);
        let lines = match kept.iter().filter_map(|k| k.text(ri, row, spans)).find(|t| t.keeps(f.set(), text_w, &marked_here)) {
            Some(text) => text.clone(),
            None => {
                let runs = runs(row, &f, marked_here.clone(), spans, theme);
                Rc::new(shape(&row.display, &f, &runs, Some(text_w), marked_here, window))
            }
        };
        let height = lines.height(lh);
        if row.kind == RowKind::Rule {
            rules.push(Bounds {
                origin: point(px(0.0), y + lh / 2.0),
                size: size(width, px(1.0)),
            });
        }
        if row.kind == RowKind::Quote {
            bars.push(Bounds {
                origin: point(px(0.0), y),
                size: size(px(2.0), height),
            });
        }
        if row.block.is_some() {
            let top = if new_block { y - px(CODE_PAD * scale) } else { y };
            let bottom = y + height + if ends_block { px(CODE_PAD * scale) } else { px(0.0) };
            match blocks.last_mut().filter(|_| !new_block) {
                Some(b) => b.size.height = bottom - b.origin.y,
                None => blocks.push(Bounds {
                    origin: point(px(0.0), top),
                    size: size(width, bottom - top),
                }),
            }
        }
        rows.push(RowLayout {
            top: y,
            height,
            left,
            line_height: lh,
            lines,
            gutter,
            hidden: false,
            cells: Vec::new(),
            table: None,
            figures: Vec::new(),
        });
        y += height;
        if ends_block {
            y += px(CODE_PAD * scale);
        }
    }
    DocLayout {
        rows,
        height: y,
        blocks,
        bars,
        rules,
        tables,
    }
}

/// `runs` (setting a whole row) cut to `range` of it.
pub fn slice_runs(runs: &[TextRun], range: Range<usize>) -> Vec<TextRun> {
    let mut out = Vec::new();
    let mut at = 0;
    for run in runs {
        let (a, b) = (at.max(range.start), (at + run.len).min(range.end));
        if a < b {
            out.push(TextRun { len: b - a, ..run.clone() });
        }
        at += run.len;
    }
    out
}

/// An image `natural` in size (pixels, drawn as points) no wider than
/// `width`, at its aspect ratio, and never past its own size.
fn image_size(natural: (f32, f32), width: Pixels) -> (Pixels, Pixels) {
    let (w, h) = crate::views::markdown::fit(natural, (width.as_f32().max(1.0), f32::INFINITY));
    (px(w.max(1.0)), px(h.max(1.0)))
}

/// What a row drawn with its images draws ([`Row::pieces`]), set from `at`
/// down `width` in the row's face `f`: its figures, and how tall they are.
#[allow(clippy::too_many_arguments)]
fn lay_figures(
    row: &Row,
    f: &Face,
    at: Point<Pixels>,
    width: Pixels,
    code: &Code<'_>,
    scale: f32,
    was: &[&Figure],
    theme: &Theme,
    window: &mut Window,
) -> (Vec<Figure>, Pixels) {
    let lh = px(f.line_height);
    let gap = px(FIGURE_GAP * scale);
    // The shaping it had of the text from `start`, and of a label.
    let had_text = |start: usize, len: usize| {
        was.iter().find_map(|figure| match figure {
            Figure::Text { start: at, lines, .. } if *at == start => {
                let was = lines.last().map_or(0, |l| l.start + l.len());
                (was == len && lines.keeps(f.set(), width, &None)).then(|| lines.clone())
            }
            _ => None,
        })
    };
    let had_label = |alt: &str, why: Option<&str>| {
        let (text, _) = Label::of(alt, why);
        was.iter().find_map(|figure| match figure {
            Figure::Placeholder { label, .. } if label.set == f.set() && label.text == text => Some(label.clone()),
            _ => None,
        })
    };
    let mut out = Vec::new();
    let mut y = at.y;
    for (pi, piece) in row.pieces().into_iter().enumerate() {
        if pi > 0 {
            y += gap;
        }
        match piece {
            Piece::Text(range) => {
                let lines = had_text(range.start, range.len()).unwrap_or_else(|| {
                    let runs = slice_runs(&runs(row, f, None, &[], theme), range.clone());
                    Rc::new(shape(&row.display[range.clone()], f, &runs, Some(width), None, window))
                });
                let height = lines.height(lh);
                out.push(Figure::Text {
                    bounds: Bounds {
                        origin: point(at.x, y),
                        size: size(width, height),
                    },
                    start: range.start,
                    lines,
                    line_height: lh,
                });
                y += height;
            }
            Piece::Images(run) => {
                // Side by side, a line at a time.
                let (mut x, mut line_h) = (px(0.0), px(0.0));
                for index in run {
                    let image = &row.images[index];
                    let (w, h, drawn) = match code.picture(&image.url) {
                        Picture::Ready(data) => {
                            let s = data.size(0);
                            let (w, h) = image_size((s.width.0 as f32, s.height.0 as f32), width);
                            (w, h, Ok(data))
                        }
                        picture => {
                            let why = match picture {
                                Picture::Failed(why) => Some(why),
                                _ => None,
                            };
                            let label = had_label(&image.alt, why.as_deref())
                                .unwrap_or_else(|| Label::shape(&image.alt, why.as_deref(), f, theme, window));
                            let (pad_x, pad_y) = (px(PLACEHOLDER_PAD_X * scale), px(PLACEHOLDER_PAD_Y * scale));
                            ((label.line.width + pad_x * 2.0).min(width), lh + pad_y * 2.0, Err(label))
                        }
                    };
                    if x > px(0.0) && x + w > width {
                        y += line_h + gap;
                        x = px(0.0);
                        line_h = px(0.0);
                    }
                    let bounds = Bounds {
                        origin: point(at.x + x, y),
                        size: size(w, h),
                    };
                    out.push(match drawn {
                        Ok(image) => Figure::Image { bounds, index, image },
                        Err(label) => Figure::Placeholder {
                            bounds,
                            index,
                            label,
                            line_height: lh,
                        },
                    });
                    x += w + gap;
                    line_h = line_h.max(h);
                }
                y += line_h;
            }
        }
    }
    (out, (y - at.y).max(lh))
}

/// Where a table's grid goes: its top, the editor's width, its scroll, and
/// its index in [`DocLayout::tables`].
struct Grid {
    top: Pixels,
    width: Pixels,
    scroll: Pixels,
    index: usize,
    /// An input method's composition, in source offsets.
    marked: Option<Range<usize>>,
}

/// The words of `text` (runs of non-whitespace), as byte ranges.
fn words(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, text.len()));
    }
    out
}

/// The text's alignment for a column's.
fn text_align(a: Align) -> TextAlign {
    match a {
        Align::Center => TextAlign::Center,
        Align::Right => TextAlign::Right,
        Align::None | Align::Left => TextAlign::Left,
    }
}

/// A table cell's face: the body's (a paragraph's), the header's semibold and
/// loud.
pub fn cell_face(header: bool, cell: &Row, sizing: Sizing, theme: &Theme) -> Face {
    let mut f = face(Field::Body, cell, theme, sizing);
    if header {
        f.weight = Type::BaseSemibold.weight();
        f.color = theme.text_loud;
    }
    f
}

/// Lay a table's rows (`rows`, every one drawn as its grid) out at `at`.
fn lay_table(
    doc: &Doc,
    rows: RangeInclusive<usize>,
    at: Grid,
    sizing: Sizing,
    kept: &[Kept<'_>],
    theme: &Theme,
    window: &mut Window,
) -> (TableLayout, Vec<RowLayout>) {
    let first = &doc.rows[*rows.start()];
    let aligns = first.table().map(|t| t.aligns.clone()).unwrap_or_default();
    let n = aligns.len().max(1);
    let scale = sizing.scale;
    let (pad_x, pad_y) = (CELL_PAD_X * scale, CELL_PAD_Y * scale);
    let rule = px(1.0);
    let lines_of = |i: usize| doc.rows[i].table().filter(|t| t.part != TablePart::Delimiter);

    // What each column wants (its widest line) and holds open (its widest
    // word).
    let mut want = vec![0.0f32; n];
    let mut least = vec![0.0f32; n];
    // Each cell's measure, and the shaping it took, unwrapped.
    let mut measured: Vec<Vec<(f32, f32, Option<Text>)>> = Vec::new();
    for i in rows.clone() {
        let Some(t) = lines_of(i) else {
            measured.push(Vec::new());
            continue;
        };
        let header = t.part == TablePart::Header;
        let cells = t.cells.iter().enumerate().take(n).map(|(j, cell)| {
            let f = cell_face(header, cell, sizing, theme);
            if let Some(had) = kept.iter().filter_map(|k| k.cell(i, j, cell)).find(|c| c.lines.set == Some(f.set())) {
                return (had.want, had.least, None);
            }
            let text = shape(&cell.display, &f, &runs(cell, &f, None, &[], theme), None, None, window);
            let (mut want, mut least) = (0.0f32, 0.0f32);
            for line in text.iter() {
                let l = &line.unwrapped_layout;
                want = want.max(l.width.as_f32());
                for (a, z) in words(&cell.display[line.start..line.start + line.len()]) {
                    let w = (l.x_for_index(z) - l.x_for_index(a)).as_f32();
                    least = least.max(w.min(MAX_WORD * scale));
                }
            }
            (want, least, Some(text))
        });
        let cells: Vec<_> = cells.collect();
        for (j, (w, l, _)) in cells.iter().enumerate() {
            want[j] = want[j].max(*w);
            least[j] = least[j].max(*l);
        }
        measured.push(cells);
    }
    let pad = |w: f32| (w.ceil() + 2.0 * pad_x + 1.0).max(MIN_COLUMN * scale);
    let want: Vec<f32> = want.into_iter().map(pad).collect();
    let least: Vec<f32> = least.into_iter().map(pad).collect();
    let room = at.width.as_f32() - (n + 1) as f32;
    let cols = column_widths(&want, &least, room);
    let grid_w = px(cols.iter().sum::<f32>() + (n + 1) as f32);
    let max_scroll = (grid_w - at.width).max(px(0.0));
    let scroll = at.scroll.max(px(0.0)).min(max_scroll);
    let left = -scroll;
    let mut col_x = Vec::with_capacity(n);
    let mut x = left + rule;
    for w in &cols {
        col_x.push(x);
        x += px(*w) + rule;
    }

    let mut laid = Vec::new();
    let mut rules = Vec::new();
    let mut y = at.top + rule;
    let last_shown = rows.clone().rev().find(|&i| lines_of(i).is_some());
    for i in rows.clone() {
        let Some(t) = lines_of(i) else {
            laid.push(RowLayout {
                top: y,
                height: px(0.0),
                left: px(0.0),
                line_height: px(0.0),
                lines: Rc::default(),
                gutter: None,
                hidden: true,
                cells: Vec::new(),
                table: None,
                figures: Vec::new(),
            });
            continue;
        };
        let header = t.part == TablePart::Header;
        let mut shaped = Vec::with_capacity(n);
        let had = std::mem::take(&mut measured[i - *rows.start()]);
        let mut text_h = px(0.0);
        for ((j, cell), (want, least, unwrapped)) in t.cells.iter().enumerate().take(n).zip(had) {
            let f = cell_face(header, cell, sizing, theme);
            let lh = px(f.line_height);
            let wrap = px((cols[j] - 2.0 * pad_x).max(1.0));
            let marked = marked_in_cell(cell, at.marked.as_ref());
            let was = kept.iter().filter_map(|k| k.cell(i, j, cell)).map(|c| &c.lines).find(|t| t.keeps(f.set(), wrap, &marked));
            let lines = match (was, unwrapped) {
                (Some(text), _) => text.clone(),
                // Its column has room for it as it was measured.
                (None, Some(text)) if text.keeps(f.set(), wrap, &marked) => Rc::new(text),
                _ => {
                    let runs = runs(cell, &f, marked.clone(), &[], theme);
                    Rc::new(shape(&cell.display, &f, &runs, Some(wrap), marked, window))
                }
            };
            text_h = text_h.max(lines.height(lh));
            shaped.push((lines, lh, wrap, want, least));
        }
        let row_h = text_h + px(2.0 * pad_y);
        let cells = shaped
            .into_iter()
            .enumerate()
            .map(|(j, (lines, lh, wrap, want, least))| CellLayout {
                cell: Bounds {
                    origin: point(col_x[j], y),
                    size: size(px(cols[j]), row_h),
                },
                text: Bounds {
                    origin: point(col_x[j] + px(pad_x), y + px(pad_y)),
                    size: size(wrap, text_h),
                },
                lines,
                line_height: lh,
                align: text_align(aligns.get(j).copied().unwrap_or_default()),
                want,
                least,
            })
            .collect();
        laid.push(RowLayout {
            top: y,
            height: row_h,
            left: px(0.0),
            line_height: row_h,
            lines: Rc::default(),
            gutter: None,
            hidden: false,
            cells,
            table: Some(at.index),
            figures: Vec::new(),
        });
        y += row_h;
        if Some(i) != last_shown {
            rules.push(Bounds {
                origin: point(left, y),
                size: size(grid_w, rule),
            });
        }
        y += rule;
    }
    for x in col_x.iter().skip(1) {
        rules.push(Bounds {
            origin: point(*x - rule, at.top),
            size: size(rule, y - at.top),
        });
    }
    let grid = Bounds {
        origin: point(left, at.top),
        size: size(grid_w, y - at.top),
    };
    let box_w = grid_w.min(at.width);
    let mut height = y - at.top;
    let mut thumb = None;
    if max_scroll > px(0.0) {
        let track = at.width.as_f32();
        let w = (track * track / grid_w.as_f32()).max(24.0);
        let x = (track - w) * (scroll / max_scroll);
        thumb = Some(Bounds {
            origin: point(px(x), y + px(3.0 * scale)),
            size: size(px(w), px(3.0)),
        });
        height += px(SCROLL_ROOM * scale);
    }
    let table = TableLayout {
        block: first.block.unwrap_or(0),
        rows,
        bounds: Bounds {
            origin: point(px(0.0), at.top),
            size: size(box_w, height),
        },
        grid,
        rules,
        max_scroll,
        thumb,
    };
    (table, laid)
}

/// A box of one of find's matches ([`DocLayout::found`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    /// The match it's of.
    pub index: usize,
    pub bounds: Bounds<Pixels>,
    /// The table ([`DocLayout::tables`]) whose grid it's in, which clips it.
    pub table: Option<usize>,
}

/// The boxes display offsets `d` cover in `lines` drawn in `at`, one per
/// visual line.
fn text_boxes(
    lines: &[Line],
    at: Bounds<Pixels>,
    line_height: Pixels,
    align: TextAlign,
    d: Range<usize>,
    out: &mut Vec<Bounds<Pixels>>,
) {
    let mut y = at.top();
    for line in lines {
        let (off, l) = (line.start, &line.unwrapped_layout);
        for (s, e) in sub_lines(line) {
            let (a, b) = (d.start.max(off + s), d.end.min(off + e));
            if a < b {
                let from = l.x_for_index(s);
                let shift = shift(align, at.size.width - (l.x_for_index(e) - from));
                let (x0, x1) = (l.x_for_index(a - off) - from, l.x_for_index(b - off) - from);
                out.push(Bounds {
                    origin: point(at.left() + shift + x0, y),
                    size: size(x1 - x0, line_height),
                });
            }
            y += line_height;
        }
    }
}

/// A shaped line's visual (wrapped) lines: each one's start and end index.
pub fn sub_lines(line: &Line) -> Vec<(usize, usize)> {
    let mut starts = vec![0];
    for b in &line.wrap_boundaries {
        starts.push(line.unwrapped_layout.runs[b.run_ix].glyphs[b.glyph_ix].index);
    }
    let mut out = Vec::with_capacity(starts.len());
    for (i, s) in starts.iter().enumerate() {
        let e = starts.get(i + 1).copied().unwrap_or(line.len());
        out.push((*s, e));
    }
    out
}

/// One visual line of the document.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Visual {
    pub row: usize,
    pub line: usize,
    pub sub: usize,
    pub top: Pixels,
    pub height: Pixels,
    /// Display offsets (in the row) it spans.
    pub start: usize,
    pub end: usize,
}

impl DocLayout {
    /// The rows any of which shows between `span.start` and `span.end`.
    pub fn rows_in(&self, span: Range<Pixels>) -> Range<usize> {
        let from = self.rows.partition_point(|r| r.top + r.height < span.start);
        let to = self.rows.partition_point(|r| r.top <= span.end);
        from..to.max(from)
    }

    /// Row `ri`'s visual lines, top to bottom (none for one left out).
    pub fn visuals(&self, ri: usize) -> Vec<Visual> {
        let mut out = Vec::new();
        let Some(r) = self.rows.get(ri).filter(|r| !r.hidden) else {
            return out;
        };
        if r.lines.is_empty() {
            out.push(Visual {
                row: ri,
                line: 0,
                sub: 0,
                top: r.top,
                height: r.line_height,
                start: 0,
                end: 0,
            });
            return out;
        }
        let mut top = r.top;
        for (li, line) in r.lines.iter().enumerate() {
            for (si, (s, e)) in sub_lines(line).into_iter().enumerate() {
                out.push(Visual {
                    row: ri,
                    line: li,
                    sub: si,
                    top,
                    height: r.line_height,
                    start: line.start + s,
                    end: line.start + e,
                });
                top += r.line_height;
            }
        }
        out
    }

    /// The nearest row shown before `ri`, and the nearest at or after it.
    fn shown_before(&self, ri: usize) -> Option<usize> {
        self.rows[..ri.min(self.rows.len())].iter().rposition(|r| !r.hidden)
    }

    fn shown_from(&self, ri: usize) -> Option<usize> {
        self.rows.get(ri..)?.iter().position(|r| !r.hidden).map(|i| ri + i)
    }

    /// The visual line `by` lines under `v` (over it, for less than 0).
    /// `None` past the document's first or last.
    pub fn step(&self, v: &Visual, by: i32) -> Option<Visual> {
        let mut row = v.row;
        let mut visuals = self.visuals(row);
        let at = visuals.iter().position(|o| o.line == v.line && o.sub == v.sub).unwrap_or(0);
        let mut at = at as isize + by as isize;
        loop {
            let n = visuals.len() as isize;
            if at < 0 {
                row = self.shown_before(row)?;
                visuals = self.visuals(row);
                at += visuals.len() as isize;
            } else if at >= n {
                at -= n;
                row = self.shown_from(row + 1)?;
                visuals = self.visuals(row);
            } else {
                return visuals.get(at as usize).copied();
            }
        }
    }

    /// The x of display offset `d` on visual line `v`.
    pub fn x_at(&self, v: &Visual, d: usize) -> Pixels {
        let r = &self.rows[v.row];
        let Some(line) = r.lines.get(v.line) else {
            return r.left;
        };
        let off = line.start;
        let start = v.start - off;
        let i = d.clamp(v.start, v.end) - off;
        r.left + line.unwrapped_layout.x_for_index(i) - line.unwrapped_layout.x_for_index(start)
    }

    /// The visual line display offset `d` of row `row` sits on: the one
    /// starting at it when it falls on a wrap.
    pub fn visual_of(&self, row: usize, d: usize) -> Visual {
        let visuals = self.visuals(row);
        let mut found = None;
        for v in &visuals {
            if v.start <= d && d <= v.end {
                found = Some(*v);
                if d < v.end {
                    break;
                }
            }
        }
        // (A row left out has none: the document's first.)
        let first = || self.visuals(self.shown_from(0)?).first().copied();
        found.or_else(|| visuals.last().copied()).or_else(first).unwrap_or_default()
    }

    /// The caret's box for display offset `d` of row `row`.
    pub fn caret(&self, row: usize, d: usize) -> Bounds<Pixels> {
        let v = self.visual_of(row, d);
        Bounds {
            origin: point(self.x_at(&v, d), v.top),
            size: size(px(1.5), v.height),
        }
    }

    /// The display offset on visual line `v` closest to `x`.
    pub fn offset_at_x(&self, v: &Visual, x: Pixels, row_display: &str) -> usize {
        let r = &self.rows[v.row];
        let Some(line) = r.lines.get(v.line) else {
            return 0;
        };
        let off = line.start;
        let start = v.start - off;
        let base = line.unwrapped_layout.x_for_index(start);
        let mut i = line.unwrapped_layout.closest_index_for_x(x - r.left + base) + off;
        i = i.clamp(v.start, v.end);
        // Past the end of a wrapped line: before the space it wrapped at,
        // so the caret stays on this line.
        let last_sub = sub_lines(line).len() - 1;
        if i == v.end && v.sub < last_sub && i > v.start {
            i = shelbi_app::markdown_edit::prev_boundary(row_display, i);
        }
        while i > 0 && !row_display.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    /// The visual line at `y` (the nearest one above or below the text).
    pub fn visual_at_y(&self, y: Pixels) -> Visual {
        // It's in the first row that ends under `y`, or that one or the one
        // before it is the nearest.
        let under = self.rows.partition_point(|r| r.top + r.height <= y);
        let rows = [self.shown_before(under), self.shown_from(under)];
        let mut best = Visual::default();
        let mut dist = f32::MAX;
        for v in rows.into_iter().flatten().flat_map(|ri| self.visuals(ri)) {
            if v.top <= y && y < v.top + v.height {
                return v;
            }
            let d = if y < v.top {
                (v.top - y).as_f32()
            } else {
                (y - v.top - v.height).as_f32()
            };
            if d < dist {
                dist = d;
                best = v;
            }
        }
        best
    }

    /// The source offset at `pos`.
    pub fn hit(&self, doc: &Doc, pos: Point<Pixels>) -> usize {
        self.source_at(doc, &self.visual_at_y(pos.y), pos)
    }

    /// The source offset on visual line `v` closest to `pos`: by its x, and
    /// in a table's grid row by the cell under it and the line of the cell's
    /// text at its y.
    pub fn source_at(&self, doc: &Doc, v: &Visual, pos: Point<Pixels>) -> usize {
        if let Some(src) = self.cell_source(doc, v.row, pos) {
            return src;
        }
        if let Some(src) = self.figure_source(doc, v.row, pos) {
            return src;
        }
        let row = &doc.rows[v.row];
        row.source_of(self.offset_at_x(v, pos.x, &row.display))
    }

    /// In a row drawn with its images, the source offset of the piece
    /// nearest `pos`: an image's start, or its end past its middle; in text,
    /// the offset nearest the point.
    fn figure_source(&self, doc: &Doc, row: usize, pos: Point<Pixels>) -> Option<usize> {
        let r = self.rows.get(row)?;
        let d = doc.rows.get(row)?;
        let away = |b: Bounds<Pixels>| {
            let dx = (b.left() - pos.x).max(pos.x - b.right()).max(px(0.0)).as_f32();
            let dy = (b.top() - pos.y).max(pos.y - b.bottom()).max(px(0.0)).as_f32();
            dy * 1000.0 + dx
        };
        let figure = r.figures.iter().min_by(|a, b| away(a.bounds()).total_cmp(&away(b.bounds())))?;
        match figure {
            Figure::Image { bounds, index, .. } | Figure::Placeholder { bounds, index, .. } => {
                let src = d.images.get(*index)?.source.clone();
                Some(if pos.x < bounds.center().x { src.start } else { src.end })
            }
            Figure::Text {
                bounds,
                start,
                lines,
                line_height,
            } => {
                let subs: Vec<(usize, &Line, usize, usize, bool)> = lines
                    .iter()
                    .flat_map(|line| {
                        let subs = sub_lines(line);
                        let last = subs.len().saturating_sub(1);
                        subs.into_iter()
                            .enumerate()
                            .map(move |(k, (s, e))| (line.start, line, s, e, k == last))
                    })
                    .collect();
                if subs.is_empty() {
                    return Some(d.source_of(*start));
                }
                let k = ((pos.y - bounds.top()).as_f32() / line_height.as_f32()).floor().max(0.0) as usize;
                let (at, line, s, e, last) = subs[k.min(subs.len() - 1)];
                let l = &line.unwrapped_layout;
                let mut i = l.closest_index_for_x(pos.x - bounds.left() + l.x_for_index(s)).clamp(s, e);
                let text = &d.display[*start..];
                if i == e && !last && i > s {
                    i = shelbi_app::markdown_edit::prev_boundary(&text[at..], i);
                }
                let mut off = (*start + at + i).min(d.display.len());
                while off > 0 && !d.display.is_char_boundary(off) {
                    off -= 1;
                }
                Some(d.source_of(off))
            }
        }
    }

    /// In grid row `row`, the source offset in the cell nearest `pos`.
    fn cell_source(&self, doc: &Doc, row: usize, pos: Point<Pixels>) -> Option<usize> {
        let at = self.cell_near(row, pos)?;
        let (c, cell) = (self.cell(at)?, doc.cell(at)?);
        let visuals = c.visuals();
        let k = ((pos.y - c.text.top()).as_f32() / c.line_height.as_f32()).floor().max(0.0) as usize;
        let v = visuals[k.min(visuals.len() - 1)];
        Some(cell.source_of(c.offset_at_x(&v, pos.x, &cell.display)))
    }

    /// The cell of grid row `row` nearest `pos`. `None` for a row that isn't
    /// drawn as one.
    pub fn cell_near(&self, row: usize, pos: Point<Pixels>) -> Option<CellAt> {
        let off = |c: &CellLayout| (c.cell.left() - pos.x).max(pos.x - c.cell.right()).max(px(0.0)).as_f32();
        let cells = self.rows.get(row)?.cells.iter().enumerate();
        let (col, _) = cells.min_by(|a, b| off(a.1).total_cmp(&off(b.1)))?;
        Some(CellAt { row, col })
    }

    /// How the cell at `at` is drawn, in a table drawn as a grid.
    pub fn cell(&self, at: CellAt) -> Option<&CellLayout> {
        self.rows.get(at.row)?.cells.get(at.col)
    }

    /// The table whose grid row `row` is in.
    pub fn table_of(&self, row: usize) -> Option<&TableLayout> {
        self.tables.get(self.rows.get(row)?.table?)
    }

    /// The box of the row the cell at `at` is in, or of its `column`.
    pub fn track(&self, at: CellAt, column: bool) -> Option<Bounds<Pixels>> {
        let rows = self.table_of(at.row).and_then(|t| self.rows.get(t.rows.clone())).unwrap_or_default().iter();
        let mut boxes: Vec<Bounds<Pixels>> = if column {
            rows.filter_map(|r| r.cells.get(at.col)).map(|c| c.cell).collect()
        } else {
            self.rows[at.row].cells.iter().map(|c| c.cell).collect()
        };
        let first = boxes.pop()?;
        Some(boxes.into_iter().fold(first, |a, b| a.union(&b)))
    }

    /// The caret's box at source offset `src`, in `cell` when it's the one
    /// being edited.
    pub fn caret_at(&self, doc: &Doc, src: usize, cell: Option<CellAt>) -> Bounds<Pixels> {
        if let Some(at) = cell.or_else(|| doc.cell_at(src)) {
            if let (Some(c), Some(text)) = (self.cell(at), doc.cell(at)) {
                return c.caret(text.display_of(src));
            }
        }
        let (row, d) = doc.locate(src);
        self.caret(row, d)
    }

    /// The row whose checkbox is at `pos`.
    pub fn check_at(&self, pos: Point<Pixels>) -> Option<usize> {
        let near = px(CHECK);
        self.rows_in(pos.y - near..pos.y + near).find(
            |&i| matches!(self.rows[i].gutter, Some((Gutter::Check(_), b)) if check_box(b).dilate(px(4.0)).contains(&pos)),
        )
    }

    /// Where each of find's `matches` (source ranges, each within a row or a
    /// table's cell) is drawn: a box per visual line it's on. Nothing for one
    /// that isn't drawn (a hidden fence, an image's alt text).
    pub fn found(&self, doc: &Doc, matches: &[Range<usize>]) -> Vec<Found> {
        let mut out = Vec::new();
        for (index, m) in matches.iter().enumerate() {
            let ri = doc.rows.partition_point(|r| r.lines.start <= m.start).saturating_sub(1);
            let (Some(row), Some(r)) = (doc.rows.get(ri), self.rows.get(ri)) else {
                continue;
            };
            let shown = |row: &Row| row.display_of(m.start)..row.display_of(m.end);
            let mut boxes = Vec::new();
            if let Some(t) = row.table().filter(|_| r.table.is_some()) {
                let cell = t.cells.iter().zip(&r.cells).find(|(c, _)| c.lines.start <= m.start && m.end <= c.lines.end);
                if let Some((cell, c)) = cell {
                    text_boxes(&c.lines, c.text, c.line_height, c.align, shown(cell), &mut boxes);
                }
            } else if !r.figures.is_empty() {
                let d = shown(row);
                for figure in &r.figures {
                    if let Figure::Text { bounds, start, lines, line_height } = figure {
                        let part = d.start.saturating_sub(*start)..d.end.saturating_sub(*start);
                        text_boxes(lines, *bounds, *line_height, TextAlign::Left, part, &mut boxes);
                    }
                }
            } else {
                let at = Bounds { origin: point(r.left, r.top), size: size(px(0.0), px(0.0)) };
                text_boxes(&r.lines, at, r.line_height, TextAlign::Left, shown(row), &mut boxes);
            }
            out.extend(boxes.into_iter().map(|bounds| Found { index, bounds, table: r.table }));
        }
        out
    }

    /// [`Self::found`] for the matches in `rows`: `matches` are in order, so
    /// the rest aren't looked at.
    pub fn found_in(&self, doc: &Doc, matches: &[Range<usize>], rows: Range<usize>) -> Vec<Found> {
        // The matches before row `ri` (a match is in the last row starting
        // at or before it).
        let before = |ri: usize| match doc.rows.get(ri) {
            _ if ri == 0 => 0,
            Some(row) => matches.partition_point(|m| m.start < row.lines.start),
            None => matches.len(),
        };
        let from = before(rows.start);
        let mut out = self.found(doc, &matches[from..before(rows.end).max(from)]);
        for found in &mut out {
            found.index += from;
        }
        out
    }

    /// Selection boxes for source range `sel`, in `rows`.
    pub fn selection(&self, doc: &Doc, sel: std::ops::Range<usize>, rows: Range<usize>) -> Vec<Bounds<Pixels>> {
        if sel.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (ri, row) in doc.rows.iter().enumerate().take(rows.end).skip(rows.start) {
            if sel.end < row.lines.start || sel.start > row.lines.end.max(row.content_start) {
                continue;
            }
            if let (Some(t), Some(table)) = (row.table(), self.table_of(ri)) {
                // In a cell of its grid, as far as the table's box shows it.
                let mut boxes = Vec::new();
                for (cell, c) in t.cells.iter().zip(&self.rows[ri].cells) {
                    let d = cell.display_of(sel.start)..cell.display_of(sel.end);
                    text_boxes(&c.lines, c.text, c.line_height, c.align, d, &mut boxes);
                }
                out.extend(boxes.into_iter().map(|b| b.intersect(&table.bounds)).filter(|b| b.size.width > px(0.0)));
                continue;
            }
            let d0 = if sel.start <= row.content_start {
                0
            } else {
                row.display_of(sel.start)
            };
            let past_end = sel.end > row.lines.end;
            let d1 = if past_end {
                row.display.len()
            } else {
                row.display_of(sel.end)
            };
            let visuals = self.visuals(ri);
            for (k, v) in visuals.iter().enumerate() {
                let a = d0.max(v.start);
                let b = d1.min(v.end);
                let is_last = k + 1 == visuals.len();
                if a > b || (a == b && !(past_end && is_last)) {
                    continue;
                }
                let x0 = self.x_at(v, a);
                let mut x1 = self.x_at(v, b);
                // A selection running on past the line shows its line break.
                if past_end && is_last && b == v.end {
                    x1 += px(6.0);
                }
                out.push(Bounds {
                    origin: point(x0, v.top),
                    size: size((x1 - x0).max(px(1.0)), v.height),
                });
            }
        }
        out
    }
}

/// The check's box in a gutter: 14pt at the gutter's left, centered on the
/// first line.
pub fn check_box(gutter: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds {
        origin: point(
            gutter.origin.x,
            gutter.origin.y + (gutter.size.height - px(CHECK)) / 2.0,
        ),
        size: size(px(CHECK), px(CHECK)),
    }
}

#[cfg(test)]
mod tests {
    use gpui::WindowAppearance;
    use shelbi_app::diff::highlight::SyntaxClass;
    use shelbi_app::theme::ThemePreference;

    use shelbi_app::markdown_edit::{Doc, Row, RowKind};

    use super::{code_color, face, room_above, Field, Sizing};
    use crate::theme::style::{Headings, HEADING_AFTER_RULE};
    use crate::theme::diff::contrast;
    use crate::theme::style::Type;
    use crate::theme::Theme;

    fn sized(scale: f32, body_line_height: Option<f32>) -> Sizing {
        Sizing {
            scale,
            body_line_height,
            headings: Headings::Compact,
        }
    }

    /// Documentation's body rows (paragraphs, items, quotes) sit on lines 1.4
    /// times their size at any body size; headings and code keep their
    /// own line heights, and the task body (no ratio) is unchanged.
    #[test]
    fn body_rows_take_the_body_line_height_and_the_rest_keep_theirs() {
        let theme = Theme::resolve_with(ThemePreference::Auto, 50, WindowAppearance::Dark);
        let doc = Doc::parse("A paragraph.\n\n- an item\n\n> a quote\n\n# Heading\n\n## Sub\n\n```\ncode\n```\n");
        let kinds = |pick: fn(&RowKind) -> bool| doc.rows.iter().filter(move |r| pick(&r.kind));
        let body = || kinds(|k| matches!(k, RowKind::Paragraph | RowKind::Item(_) | RowKind::Quote));
        let other = || kinds(|k| matches!(k, RowKind::Heading(_) | RowKind::Code | RowKind::Fence { .. }));
        assert_eq!(body().count(), 3);
        assert_eq!(other().count(), 5);
        for size in [14.0, 16.0] {
            let scale = size / Type::Base.size();
            for row in body() {
                let docs = face(Field::Body, row, &theme, sized(scale, Some(1.4)));
                assert_eq!(docs.size, size);
                assert_eq!(docs.line_height, (size * 1.4).round(), "{:?} at {size}", row.kind);
                let task = face(Field::Body, row, &theme, sized(scale, None));
                assert_eq!(task.line_height, (Type::Base.line_height() * scale).round(), "{:?}", row.kind);
            }
            for row in other() {
                let docs = face(Field::Body, row, &theme, sized(scale, Some(1.4)));
                let task = face(Field::Body, row, &theme, sized(scale, None));
                assert_eq!(docs.line_height, task.line_height, "{:?} at {size}", row.kind);
            }
            // The title keeps its own.
            let title = Doc::plain("Title");
            let t = |ratio| face(Field::Title, &title.rows[0], &theme, sized(scale, ratio)).line_height;
            assert_eq!(t(Some(1.4)), t(None));
        }
        // 14pt on 20 (19.6 to whole points), 16pt on 22 (22.4).
        let row = body().next().unwrap();
        assert_eq!(face(Field::Body, row, &theme, sized(1.0, Some(1.4))).line_height, 20.0);
        assert_eq!(face(Field::Body, row, &theme, sized(16.0 / 14.0, Some(1.4))).line_height, 22.0);
        // The task body is still 14 on 18.
        assert_eq!(face(Field::Body, row, &theme, sized(1.0, None)).line_height, 18.0);
    }

    /// The six heading levels: a document's at ContextStore's sizes and
    /// weights, H6 in the muted role and the rest loud, at any body size
    /// (the body scales, the headings don't); the task pane's compact scale
    /// at the UI's.
    #[test]
    fn each_heading_level_takes_its_style_at_any_body_size() {
        let theme = Theme::resolve_with(ThemePreference::Auto, 50, WindowAppearance::Dark);
        let doc = Doc::parse("# One\n\n## Two\n\n### Three\n\n#### Four\n\n##### Five\n\n###### Six\n\nBody.\n");
        let headings: Vec<&Row> = doc.rows.iter().filter(|r| matches!(r.kind, RowKind::Heading(_))).collect();
        assert_eq!(headings.len(), 6);
        let para = doc.rows.iter().find(|r| r.kind == RowKind::Paragraph).unwrap();
        for mode in [Headings::Document, Headings::Compact] {
            for scale in [1.0, 13.0 / 14.0, 18.0 / 14.0] {
                let sizing = Sizing {
                    scale,
                    body_line_height: Some(1.4),
                    headings: mode,
                };
                for (i, row) in headings.iter().enumerate() {
                    let level = i as u8 + 1;
                    let want = mode.style(level);
                    let f = face(Field::Body, row, &theme, sizing);
                    assert_eq!((f.size, f.line_height, f.weight), (want.size, want.line_height, want.weight), "h{level}");
                    let color = if level == 6 { theme.muted } else { theme.text_loud };
                    assert_eq!(f.color, color, "h{level} {mode:?}");
                }
                assert_eq!(face(Field::Body, para, &theme, sizing).size, Type::Base.size() * scale);
            }
        }
        let sizes: Vec<f32> = headings
            .iter()
            .map(|r| face(Field::Body, r, &theme, Sizing { headings: Headings::Document, ..Sizing::UI }).size)
            .collect();
        assert_eq!(sizes, [32.0, 24.0, 20.0, 17.0, 15.0, 14.0]);
    }

    /// Around a document's headings the room is ContextStore's: a heading
    /// after text gets its margin above, after a rule a smaller one, after
    /// another heading the larger of the two margins, and the text under a
    /// heading its margin below. A first row has none, and the task pane's
    /// compact headings keep the body's gaps.
    #[test]
    fn document_headings_take_their_room_above_and_below() {
        let d = Headings::Document;
        let (body, block) = (20.0, 20.0);
        let h = |l: u8| RowKind::Heading(l);
        let para = RowKind::Paragraph;
        for l in 1..=6u8 {
            let s = d.style(l);
            assert_eq!(room_above(d, Some(&para), &h(l), body, block), s.above.unwrap().max(body), "h{l}");
            assert_eq!(room_above(d, Some(&RowKind::Rule), &h(l), body, block), HEADING_AFTER_RULE);
            assert_eq!(room_above(d, Some(&h(l)), &para, 12.0, block), s.below.unwrap().max(block), "under h{l}");
            assert_eq!(room_above(d, Some(&h(l)), &RowKind::Empty, 20.0, block), 20.0);
        }
        // An h2 right under an h1: the h2's 30 over the h1's 24.
        assert_eq!(room_above(d, Some(&h(1)), &h(2), 12.0, block), 30.0);
        assert_eq!(room_above(d, None, &h(1), 0.0, block), 0.0);
        assert_eq!(room_above(Headings::Compact, Some(&para), &h(2), body, block), body);
        assert_eq!(room_above(Headings::Compact, Some(&h(2)), &para, 12.0, block), 12.0);
    }

    /// A code block's highlights read on its background in light and dark,
    /// at every contrast and window opacity (the editor paints from the
    /// opaque theme, so the glass never shows through the block).
    #[test]
    fn code_block_highlights_read_on_the_block_in_every_theme() {
        let classes = [
            SyntaxClass::Comment,
            SyntaxClass::String,
            SyntaxClass::Number,
            SyntaxClass::Keyword,
            SyntaxClass::Function,
            SyntaxClass::Type,
            SyntaxClass::Tag,
            SyntaxClass::Heading,
        ];
        for system in [WindowAppearance::Dark, WindowAppearance::Light] {
            for level in [0, 25, 50, 75, 100] {
                for opacity in [1.0, 0.6] {
                    let theme = Theme::resolve_with(ThemePreference::Auto, level, system)
                        .with_opacity(opacity)
                        .opaque();
                    for class in classes {
                        let color = code_color(&theme, class).unwrap();
                        let ratio = contrast(color, theme.background, theme.canvas);
                        assert!(
                            ratio >= 3.0,
                            "{system:?} contrast {level} opacity {opacity}: {class:?} is only {ratio}:1"
                        );
                        if class == SyntaxClass::Comment {
                            let text = contrast(theme.foreground, theme.background, theme.canvas);
                            assert!(ratio < text * 0.8, "{system:?} {level}: a comment reads quieter than code");
                        }
                    }
                }
            }
        }
    }
}
