//! The editor's element: lays the doc out at its width, paints it (block
//! chrome, selection, text, images, list gutters, the caret), and routes the
//! pointer and the input method to the [`DocEditor`].
//!
//! The layout is the last frame's while nothing it's made of changed
//! ([`super::keep`]), and only what shows is painted, or takes the pointer:
//! the part of the document inside the scroll it sits in, and a margin
//! around it ([`shown`]). So a frame costs what the window holds, however
//! long the document is.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::panic::Location;
use std::rc::Rc;

use gpui::{
    fill, point, px, relative, size, transparent_black, App, AvailableSpace, Bounds, ContentMask, Corners, CursorStyle,
    DispatchPhase, Element, ElementId, ElementInputHandler, Entity, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    Hsla, MouseUpEvent, PathBuilder, Pixels, Point, ScrollWheelEvent, SharedString, Style, TextAlign, TextRun, Window,
};
use shelbi_app::changelog::ImageSource;
use shelbi_app::markdown_edit::{Doc, Row, TablePart};

use crate::views::markdown::{self, Loaded};

use super::keep::Inputs;
use super::layout::{self, check_box, inks, DocLayout, Field, Figure, Gutter, Line, Picture};
use super::DocEditor;
use crate::theme::style::{Type, UI_FAMILY};
use crate::theme::Theme;

pub struct DocElement {
    editor: Entity<DocEditor>,
}

impl DocElement {
    pub fn new(editor: Entity<DocEditor>) -> Self {
        DocElement { editor }
    }
}

impl IntoElement for DocElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// How far past what shows a row is still painted: a letter can reach out of
/// its line.
const MARGIN: f32 = 32.0;

/// The part of an editor drawn at `bounds` that shows, top to bottom, from
/// the editor's top.
fn shown(bounds: Bounds<Pixels>, window: &Window) -> Range<Pixels> {
    let clip = window.content_mask().bounds;
    clip.top() - bounds.top() - px(MARGIN)..clip.bottom() - bounds.top() + px(MARGIN)
}

/// Whether `b` (from the editor's top) is in `span` at all.
fn shows(b: &Bounds<Pixels>, span: &Range<Pixels>) -> bool {
    b.bottom() >= span.start && b.top() <= span.end
}

type Shared = Rc<RefCell<Option<Rc<DocLayout>>>>;

pub struct Prepainted {
    hitbox: Hitbox,
    checks: Vec<Hitbox>,
}

impl Element for DocElement {
    type RequestLayoutState = Shared;
    type PrepaintState = Prepainted;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let _timer = super::work::timer(super::work::Part::Layout);
        // The fences show by the same test the caret paints by.
        let focused = self.editor.read(cx).focus.is_focused(window);
        let (shows, spans) = self.editor.update(cx, |e, _| (e.shows(focused), e.spans()));
        let (doc, pictures) = {
            let e = self.editor.read(cx);
            (e.model.shared_doc(), e.pictures.clone())
        };
        let pictures = match self.editor.read(cx).images.clone() {
            Some(base) => {
                let seen = self.editor.read(cx).seen.clone();
                let pictures = self::pictures(&doc, &shows.images, &base, pictures, seen, window, cx);
                self.editor.update(cx, |e, _| e.pictures = pictures.clone());
                pictures
            }
            None => pictures,
        };
        let e = self.editor.read(cx);
        let inputs = Inputs {
            doc,
            field: e.field,
            marked: e.model.marked(),
            sizing: layout::Sizing {
                scale: e.scale,
                body_line_height: e.body_line_height,
                headings: e.headings,
            },
            hidden: shows.hidden,
            spans,
            grid: shows.grid,
            images: shows.images,
            pictures,
            scroll: e.table_scroll.clone(),
        };
        let theme = e.theme(cx);
        let keep = e.keep.clone();
        keep.borrow_mut().show(inputs);
        let shared: Shared = Rc::new(RefCell::new(None));
        let out = shared.clone();
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        let layout_id = window.request_measured_layout(style, move |known, available, window, _| {
            let _timer = super::work::timer(super::work::Part::Layout);
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(w) => Some(w),
                _ => None,
            });
            let width = width.unwrap_or(px(600.0));
            let l = keep.borrow_mut().at(width, &theme, window);
            let h = l.height;
            *out.borrow_mut() = Some(l);
            size(width, h)
        });
        (layout_id, shared)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        shared: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let _timer = super::work::timer(super::work::Part::Prepaint);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let laid = shared.borrow().clone();
        let mut checks = Vec::new();
        let mut seen = 0..0;
        if let Some(l) = &laid {
            seen = l.rows_in(shown(bounds, window));
            for r in &l.rows[seen.clone()] {
                if let Some((Gutter::Check(_), g)) = &r.gutter {
                    let b = check_box(*g);
                    super::work::count(|w| w.checks += 1);
                    checks.push(
                        window.insert_hitbox(
                            Bounds {
                                origin: bounds.origin + b.origin,
                                size: b.size,
                            }
                            .dilate(px(4.0)),
                            HitboxBehavior::Normal,
                        ),
                    );
                }
            }
        }
        self.editor.update(cx, |e, cx| {
            e.seen = seen;
            e.painted = laid.map(|layout| super::Painted { bounds, layout });
            e.settle_table_bar(window, cx);
            e.settle_find(cx);
        });
        Prepainted { hitbox, checks }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        shared: &mut Self::RequestLayoutState,
        pre: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let _timer = super::work::timer(super::work::Part::Paint);
        let Some(l) = shared.borrow().clone() else {
            return;
        };
        let editor = self.editor.read(cx);
        let theme = editor.theme(cx);
        let focused = editor.focus.is_focused(window);
        let doc = editor.model.shared_doc();
        let spans = editor.code_spans.as_ref().map(|(_, spans)| spans.clone());
        let marked = editor.model.marked();
        let sel = editor.model.selection();
        let head = editor.model.head();
        let show_caret = focused && editor.caret_on;
        let placeholder = editor.placeholder.clone();
        let empty = editor.model.text().is_empty();
        let field = editor.field;
        let sizing = layout::Sizing {
            scale: editor.scale,
            body_line_height: editor.body_line_height,
            headings: editor.headings,
        };
        let scale = sizing.scale;
        let span = shown(bounds, window);
        let rows = l.rows_in(span.clone());
        let o = bounds.origin;
        let at = |b: Bounds<Pixels>| Bounds {
            origin: o + b.origin,
            size: b.size,
        };

        for b in l.blocks.iter().filter(|b| shows(b, &span)) {
            window.paint_quad(fill(at(*b), theme.background).corner_radii(px(6.0)));
        }
        for b in l.bars.iter().filter(|b| shows(b, &span)) {
            window.paint_quad(fill(at(*b), theme.divider_strong).corner_radii(px(1.0)));
        }
        for b in l.rules.iter().filter(|b| shows(b, &span)) {
            window.paint_quad(fill(at(*b), theme.divider));
        }
        // Tables' grids: the outline and rules inside the box each scrolls
        // in, and a scroll bar under one wider than the editor.
        for t in l.tables.iter().filter(|t| shows(&t.bounds, &span)) {
            window.with_content_mask(Some(ContentMask { bounds: at(t.bounds) }), |window| {
                window.paint_quad(
                    fill(at(t.grid), transparent_black())
                        .corner_radii(px(layout::TABLE_RADIUS * scale))
                        .border_widths(px(1.0))
                        .border_color(theme.divider),
                );
                for r in t.rules.iter().filter(|r| shows(r, &span)) {
                    window.paint_quad(fill(at(*r), theme.divider));
                }
            });
            if let Some(thumb) = t.thumb {
                window.paint_quad(fill(at(thumb), theme.divider_strong).corner_radii(px(1.5)));
            }
        }
        // The cell being edited, and the row or column a table control under
        // the pointer is about.
        let cell = editor.model.cell().filter(|_| focused);
        if let Some((at_cell, c, t)) = cell.and_then(|a| Some((a, l.cell(a)?, l.table_of(a.row)?))) {
            window.with_content_mask(Some(ContentMask { bounds: at(t.bounds) }), |window| {
                if let Some(column) = editor.table_hint {
                    let b = l.track(at_cell, column).unwrap_or(c.cell);
                    window.paint_quad(fill(at(b), theme.background_active));
                }
                window.paint_quad(
                    fill(at(c.cell.dilate(px(1.0))), transparent_black())
                        .corner_radii(px(2.0))
                        .border_widths(px(1.5))
                        .border_color(theme.focus_ring),
                );
            });
        }
        // Find's matches, the current one over the rest. It's the selection
        // too, which shows as one only while the text has the keys.
        let on_match = editor.find.as_ref().and_then(|f| f.current);
        if let Some(find) = &editor.find {
            for found in l.found_in(&doc, &find.matches, rows.clone()) {
                let color = if on_match == Some(found.index) { theme.search_current } else { theme.search_match };
                let clip = found.table.and_then(|t| l.tables.get(t)).map(|t| ContentMask { bounds: at(t.bounds) });
                window.with_content_mask(clip, |window| {
                    window.paint_quad(fill(at(found.bounds), color).corner_radii(px(2.0)));
                });
            }
        }
        if focused || (editor.find.is_some() && on_match.is_none()) {
            for b in l.selection(&doc, sel.clone(), rows.clone()) {
                window.paint_quad(fill(at(b), theme.text_selection));
            }
        }
        let pen = Pen { o, span: span.clone() };
        for ri in rows {
            super::work::count(|w| w.painted += 1);
            let (r, row) = (&l.rows[ri], &doc.rows[ri]);
            let face = layout::face(field, row, &theme, sizing);
            if !r.lines.is_empty() {
                let marked = layout::marked_in(row, marked.as_ref());
                let syntax = spans.as_ref().and_then(|s| s.get(ri)).map_or(&[][..], Vec::as_slice);
                let runs = layout::runs(row, &face, marked, syntax, &theme);
                pen.text(&r.lines, &runs, point(r.left, r.top), r.line_height, TextAlign::Left, None, window, cx);
            }
            if let (Some(t), Some(table)) = (r.table.and_then(|i| l.tables.get(i)), row.table()) {
                let header = table.part == TablePart::Header;
                window.with_content_mask(Some(ContentMask { bounds: at(t.bounds) }), |window| {
                    for (c, cell) in r.cells.iter().zip(&table.cells) {
                        let face = layout::cell_face(header, cell, sizing, &theme);
                        let runs = layout::runs(cell, &face, layout::marked_in_cell(cell, marked.as_ref()), &[], &theme);
                        let width = Some(c.text.size.width);
                        pen.text(&c.lines, &runs, c.text.origin, c.line_height, c.align, width, window, cx);
                    }
                });
            }
            if !r.figures.is_empty() {
                let runs = layout::runs(row, &face, None, &[], &theme);
                for figure in &r.figures {
                    paint_figure(figure, row, &runs, face.color, &pen, scale, &theme, window, cx);
                }
            }
            if let Some((g, gb)) = &r.gutter {
                paint_gutter(g, at(*gb), gb.size.height, scale, &theme, window, cx);
            }
        }
        if empty {
            if let Some(r) = l.rows.first() {
                let ty = if field == Field::Title { Type::Title } else { Type::Base };
                let line = shape(&placeholder, ty, scale, theme.muted, window);
                let _ = line.paint(
                    o + point(r.left, r.top),
                    r.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        }
        if show_caret && sel.is_empty() {
            let c = l.caret_at(&doc, head, cell);
            // (Not where its table is scrolled away from.)
            let table = cell.and_then(|a| l.table_of(a.row));
            if table.is_none_or(|t| t.bounds.contains(&c.origin)) {
                window.paint_quad(fill(at(c), theme.text_loud));
            }
        }

        // Pointer.
        window.set_cursor_style(CursorStyle::IBeam, &pre.hitbox);
        for c in &pre.checks {
            window.set_cursor_style(CursorStyle::PointingHand, c);
        }
        let ed = self.editor.clone();
        let hb = pre.hitbox.clone();
        let checks = pre.checks.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || e.button != MouseButton::Left || !hb.is_hovered(window) {
                return;
            }
            let on_check = checks.iter().any(|c| c.is_hovered(window));
            ed.update(cx, |ed, cx| ed.mouse_down(e, on_check, window, cx));
            window.prevent_default();
            cx.stop_propagation();
        });
        // A sideways scroll over a table wider than the editor scrolls it
        // inside its box; an up-and-down one is the page's.
        let scrollers: Vec<(usize, Bounds<Pixels>, Pixels)> = l
            .tables
            .iter()
            .filter(|t| t.max_scroll > px(0.0))
            .map(|t| (t.block, at(t.bounds), t.max_scroll))
            .collect();
        if !scrollers.is_empty() {
            let ed = self.editor.clone();
            let hb = pre.hitbox.clone();
            window.on_mouse_event(move |e: &ScrollWheelEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || !hb.is_hovered(window) {
                    return;
                }
                let Some(&(block, _, max)) = scrollers.iter().find(|s| s.1.contains(&e.position)) else {
                    return;
                };
                let d = e.delta.pixel_delta(px(20.0));
                let dx = if d.x.as_f32().abs() > d.y.as_f32().abs() {
                    d.x
                } else if e.modifiers.shift {
                    d.y
                } else {
                    return;
                };
                ed.update(cx, |ed, cx| ed.scroll_table(block, dx, max, cx));
                cx.stop_propagation();
            });
        }
        let ed = self.editor.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && e.pressed_button == Some(MouseButton::Left) {
                ed.update(cx, |ed, cx| ed.mouse_drag(e.position, window, cx));
            }
        });
        let ed = self.editor.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble {
                ed.update(cx, |ed, cx| ed.mouse_up(cx));
            }
        });
        if focused {
            let focus = self.editor.read(cx).focus.clone();
            window.handle_input(&focus, ElementInputHandler::new(bounds, self.editor.clone()), cx);
        }
        self.editor.update(cx, |e, cx| e.reveal_caret(window, cx));
    }
}

/// What each image of the rows drawn with them (`images`) has to draw, by
/// its destination: read from where `base` resolves it, through the shared
/// image cache (the editor draws again when a load lands). One that `had`
/// holds decoded is looked for again only while its row is in the ones last
/// `seen`, which takes a look at the disk for each.
fn pictures(
    doc: &Doc,
    images: &[bool],
    base: &shelbi_app::docs_document::ImageBase,
    had: Rc<HashMap<String, Picture>>,
    seen: Range<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Rc<HashMap<String, Picture>> {
    let mut out = HashMap::new();
    for (ri, (row, _)) in doc.rows.iter().zip(images).enumerate().filter(|(_, (_, shown))| **shown) {
        for image in &row.images {
            if out.contains_key(&image.url) {
                continue;
            }
            if let Some(picture @ Picture::Ready(_)) = had.get(&image.url).filter(|_| !seen.contains(&ri)) {
                out.insert(image.url.clone(), picture.clone());
                continue;
            }
            let source = base.source(&image.url);
            let picture = match markdown::load(&source, window, cx) {
                Loaded::Image(_, data) => Picture::Ready(data),
                Loaded::Loading if matches!(source, ImageSource::Far(_)) => Picture::Failed(markdown::LOADING.into()),
                Loaded::Loading => Picture::Loading,
                Loaded::Failed(why) => Picture::Failed(why),
            };
            out.insert(image.url.clone(), picture);
        }
    }
    if out == *had { had } else { Rc::new(out) }
}

/// Paints text: the editor's origin, and the part of it that shows.
struct Pen {
    o: Point<Pixels>,
    span: Range<Pixels>,
}

impl Pen {
    /// Paint the visual lines of `lines` that show, set from `from` (in the
    /// editor), in the colors `runs` (setting the whole text) gives them.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &self,
        lines: &[Line],
        runs: &[TextRun],
        from: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut y = from.y;
        for line in lines {
            let (top, height) = (y, line_height * line.count() as f32);
            y += height;
            if y < self.span.start || top > self.span.end {
                continue;
            }
            let inks = inks(runs, line);
            for (k, part) in line.parts().iter().enumerate() {
                let top = top + line_height * k as f32;
                if top + line_height >= self.span.start && top <= self.span.end {
                    let _ = part.paint(self.o + point(from.x, top), line_height, align, width, &inks, window, cx);
                }
            }
        }
    }
}

/// One piece of a row drawn with its images (`row`, set in `runs`, its text
/// `color`): text, an image (its corners rounded), or a placeholder's box
/// and line.
#[allow(clippy::too_many_arguments)]
fn paint_figure(
    figure: &Figure,
    row: &Row,
    runs: &[TextRun],
    color: Hsla,
    pen: &Pen,
    scale: f32,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) {
    let at = |b: &Bounds<Pixels>| Bounds { origin: pen.o + b.origin, size: b.size };
    match figure {
        Figure::Text {
            bounds,
            start,
            lines,
            line_height,
        } => {
            let runs = layout::slice_runs(runs, *start..row.display.len());
            pen.text(lines, &runs, bounds.origin, *line_height, TextAlign::Left, None, window, cx);
        }
        Figure::Image { bounds, image, .. } => {
            let b = at(bounds);
            let _ = window.paint_image(b, b, Corners::all(px(layout::IMAGE_RADIUS * scale)), image.clone(), 0, false);
        }
        Figure::Placeholder {
            bounds,
            label,
            line_height,
            ..
        } => {
            let b = at(bounds);
            window.paint_quad(
                fill(b, transparent_black())
                    .corner_radii(px(layout::IMAGE_RADIUS * scale))
                    .border_widths(px(1.0))
                    .border_color(theme.divider),
            );
            let origin = point(
                b.origin.x + px(layout::PLACEHOLDER_PAD_X * scale),
                b.origin.y + (b.size.height - *line_height) / 2.0,
            );
            window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                let _ = label.line().paint(origin, *line_height, TextAlign::Left, None, &label.inks(color, theme), window, cx);
            });
        }
    }
}

/// `text` in `ty` at `scale` (the editor's [`super::DocEditor::scale`]).
fn shape(text: &SharedString, ty: Type, scale: f32, color: gpui::Hsla, window: &mut Window) -> gpui::ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: gpui::Font {
            weight: ty.weight(),
            ..gpui::font(UI_FAMILY)
        },
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.clone(), px(ty.size() * scale), &[run], None)
}

/// A list item's marker: a bullet, its number, or the frame's checkbox.
/// The bullet and the number scale with the text; the checkbox keeps the
/// frame's size (its hit target is [`check_box`]).
fn paint_gutter(
    g: &Gutter,
    gb: Bounds<Pixels>,
    lh: Pixels,
    scale: f32,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) {
    match g {
        Gutter::Bullet => {
            let d = px(5.0 * scale);
            let b = Bounds {
                origin: point(gb.origin.x + px(5.0 * scale), gb.origin.y + (lh - d) / 2.0),
                size: size(d, d),
            };
            window.paint_quad(fill(b, theme.muted).corner_radii(d / 2.0));
        }
        Gutter::Number(n) => {
            let line = shape(&n.clone().into(), Type::Base, scale, theme.muted, window);
            let x = gb.origin.x + gb.size.width - px(6.0 * scale) - line.width;
            let _ = line.paint(
                point(x.max(gb.origin.x), gb.origin.y),
                lh,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
        Gutter::Check(checked) => {
            let b = check_box(gb);
            let (fill_c, edge) = if *checked {
                (theme.check_fill, theme.check_fill)
            } else {
                (theme.textbox, theme.check_border)
            };
            window.paint_quad(
                fill(b, fill_c)
                    .corner_radii(px(3.0))
                    .border_widths(px(1.0))
                    .border_color(edge),
            );
            if *checked {
                let p = |x: f32, y: f32| point(b.origin.x + px(x), b.origin.y + px(y));
                let mut path = PathBuilder::stroke(px(1.5));
                path.move_to(p(3.5, 7.2));
                path.line_to(p(6.0, 9.6));
                path.line_to(p(10.6, 4.6));
                if let Ok(path) = path.build() {
                    window.paint_path(path, theme.text_on_color);
                }
            }
        }
    }
}
