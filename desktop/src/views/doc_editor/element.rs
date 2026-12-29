//! The editor's element: lays the doc out at its width, paints it (block
//! chrome, selection, text, images, list gutters, the caret), and routes the
//! pointer and the input method to the [`DocEditor`].

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::Location;
use std::rc::Rc;

use gpui::{
    fill, point, px, relative, size, transparent_black, App, AvailableSpace, Bounds, ContentMask, Corners, CursorStyle,
    DispatchPhase, Element, ElementId, ElementInputHandler, Entity, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, Pixels, ScrollWheelEvent, SharedString, Style, TextAlign, TextRun, Window,
};
use shelbi_app::changelog::ImageSource;
use shelbi_app::markdown_edit::{Doc, RowKind};

use crate::views::markdown::{self, Loaded};

use super::layout::{self, check_box, DocLayout, Field, Figure, Gutter, Picture};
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
        // The fences show by the same test the caret paints by.
        let focused = self.editor.read(cx).focus.is_focused(window);
        let (hidden, spans, grid) = self.editor.update(cx, |e, _| e.code_view(focused));
        // Images show while the selection is elsewhere, by the test the
        // selection paints by.
        let (images, base) = {
            let e = self.editor.read(cx);
            (e.image_rows(focused || e.find.is_some()), e.images.clone())
        };
        let doc = self.editor.read(cx).model.doc().clone();
        let pictures = match &base {
            Some(base) => pictures(&doc, &images, base, window, cx),
            None => HashMap::new(),
        };
        let e = self.editor.read(cx);
        let field = e.field;
        let sizing = layout::Sizing {
            scale: e.scale,
            body_line_height: e.body_line_height,
            headings: e.headings,
        };
        let marked = e.model.marked();
        let theme = e.theme(cx);
        let scroll = e.table_scroll.clone();
        let shared: Shared = Rc::new(RefCell::new(None));
        let out = shared.clone();
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        let layout_id = window.request_measured_layout(style, move |known, available, window, cx| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(w) => Some(w),
                _ => None,
            });
            let width = width.unwrap_or(px(600.0));
            let code = layout::Code {
                hidden: &hidden,
                spans: &spans,
                grid: &grid,
                scroll: Some(&scroll),
                images: &images,
                pictures: Some(&pictures),
            };
            let l = layout::layout(&doc, field, width, marked.clone(), code, sizing, &theme, window, cx);
            let h = l.height;
            *out.borrow_mut() = Some(Rc::new(l));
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
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let laid = shared.borrow().clone();
        let mut checks = Vec::new();
        if let Some(l) = &laid {
            for r in &l.rows {
                if let Some((Gutter::Check(_), g)) = &r.gutter {
                    let b = check_box(*g);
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
        let Some(l) = shared.borrow().clone() else {
            return;
        };
        let editor = self.editor.read(cx);
        let theme = editor.theme(cx);
        let focused = editor.focus.is_focused(window);
        let doc = editor.model.doc().clone();
        let sel = editor.model.selection();
        let head = editor.model.head();
        let show_caret = focused && editor.caret_on;
        let placeholder = editor.placeholder.clone();
        let empty = editor.model.text().is_empty();
        let field = editor.field;
        let scale = editor.scale;
        let o = bounds.origin;
        let at = |b: Bounds<Pixels>| Bounds {
            origin: o + b.origin,
            size: b.size,
        };

        for b in &l.blocks {
            window.paint_quad(fill(at(*b), theme.background).corner_radii(px(6.0)));
        }
        for b in &l.bars {
            window.paint_quad(fill(at(*b), theme.divider_strong).corner_radii(px(1.0)));
        }
        for b in &l.rules {
            window.paint_quad(fill(at(*b), theme.divider));
        }
        // Tables' grids: the outline and rules inside the box each scrolls
        // in, and a scroll bar under one wider than the editor.
        for t in &l.tables {
            window.with_content_mask(Some(ContentMask { bounds: at(t.bounds) }), |window| {
                window.paint_quad(
                    fill(at(t.grid), transparent_black())
                        .corner_radii(px(layout::TABLE_RADIUS * scale))
                        .border_widths(px(1.0))
                        .border_color(theme.divider),
                );
                for r in &t.rules {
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
            for found in l.found(&doc, &find.matches) {
                let color = if on_match == Some(found.index) { theme.search_current } else { theme.search_match };
                let clip = found.table.and_then(|t| l.tables.get(t)).map(|t| ContentMask { bounds: at(t.bounds) });
                window.with_content_mask(clip, |window| {
                    window.paint_quad(fill(at(found.bounds), color).corner_radii(px(2.0)));
                });
            }
        }
        if focused || (editor.find.is_some() && on_match.is_none()) {
            for b in l.selection(&doc, sel.clone()) {
                window.paint_quad(fill(at(b), theme.text_selection));
            }
        }
        for (ri, r) in l.rows.iter().enumerate() {
            let mut y = r.top;
            for (_, line) in &r.lines {
                let _ = line.paint(o + point(r.left, y), r.line_height, TextAlign::Left, None, window, cx);
                y += r.line_height * (line.wrap_boundaries().len() + 1) as f32;
            }
            if let Some(t) = r.table.and_then(|i| l.tables.get(i)) {
                window.with_content_mask(Some(ContentMask { bounds: at(t.bounds) }), |window| {
                    for c in &r.cells {
                        let mut y = c.text.origin.y;
                        for (_, line) in &c.lines {
                            let _ = line.paint(
                                o + point(c.text.origin.x, y),
                                c.line_height,
                                c.align,
                                Some(at(c.text)),
                                window,
                                cx,
                            );
                            y += c.line_height * (line.wrap_boundaries().len() + 1) as f32;
                        }
                    }
                });
            }
            for figure in &r.figures {
                paint_figure(figure, at, scale, &theme, window, cx);
            }
            if let Some((g, gb)) = &r.gutter {
                paint_gutter(g, at(*gb), gb.size.height, scale, &theme, doc.rows[ri].kind.clone(), window, cx);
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
/// image cache (the editor draws again when a load lands).
fn pictures(
    doc: &Doc,
    images: &[bool],
    base: &shelbi_app::docs_document::ImageBase,
    window: &mut Window,
    cx: &mut App,
) -> HashMap<String, Picture> {
    let mut out = HashMap::new();
    for (row, _) in doc.rows.iter().zip(images).filter(|(_, shown)| **shown) {
        for image in &row.images {
            if out.contains_key(&image.url) {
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
    out
}

/// One piece of a row drawn with its images: text, an image (its corners
/// rounded), or a placeholder's box and line.
fn paint_figure(
    figure: &Figure,
    at: impl Fn(Bounds<Pixels>) -> Bounds<Pixels>,
    scale: f32,
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) {
    match figure {
        Figure::Text {
            bounds,
            lines,
            line_height,
            ..
        } => {
            let mut y = bounds.origin.y;
            for (_, line) in lines {
                let origin = at(Bounds {
                    origin: point(bounds.origin.x, y),
                    size: bounds.size,
                })
                .origin;
                let _ = line.paint(origin, *line_height, TextAlign::Left, None, window, cx);
                y += *line_height * (line.wrap_boundaries().len() + 1) as f32;
            }
        }
        Figure::Image { bounds, image, .. } => {
            let b = at(*bounds);
            let _ = window.paint_image(b, b, Corners::all(px(layout::IMAGE_RADIUS * scale)), image.clone(), 0, false);
        }
        Figure::Placeholder {
            bounds,
            text,
            line_height,
            ..
        } => {
            let b = at(*bounds);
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
                let _ = text.paint(origin, *line_height, TextAlign::Left, None, window, cx);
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
#[allow(clippy::too_many_arguments)]
fn paint_gutter(
    g: &Gutter,
    gb: Bounds<Pixels>,
    lh: Pixels,
    scale: f32,
    theme: &Theme,
    _kind: RowKind,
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
