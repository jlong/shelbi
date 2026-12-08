//! A one-line label that takes the room its row leaves it and draws the
//! longest of its forms that fits there, right-aligned
//! (`Weekly limit · resumes 11pm`, then `Limit · resumes 11pm`, then
//! `Resumes 11pm`, then cut at its end).
//!
//! A sidebar row's right label: laid out with no width of its own (flex
//! basis 0, growing), so the name beside it keeps all the room it needs and
//! the label gets what's left. The forms and the pick are shared with the
//! TUI ([`shelbi_app::view::right_label_steps`],
//! [`shelbi_app::view::fit_label`]); the caller keeps the whole text in a
//! tooltip.

use std::panic::Location;

use gpui::{
    App, Bounds, ContentMask, DefiniteLength, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, ShapedLine, SharedString, Style, TextAlign, Window,
};

/// `label`'s longest form that fits the room its parent leaves, in the
/// inherited text style, against the right edge.
pub fn fitted_label(label: &str) -> FittedLabel {
    FittedLabel {
        steps: shelbi_app::view::right_label_steps(label),
    }
}

pub struct FittedLabel {
    steps: Vec<String>,
}

impl IntoElement for FittedLabel {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for FittedLabel {
    type RequestLayoutState = ();
    /// The form that fits (`None`: no room for one), and the line height it
    /// paints in.
    type PrepaintState = Option<(ShapedLine, Pixels)>;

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
        let line_height = window.text_style().line_height_in_pixels(window.rem_size());
        // No width of its own: whatever the row's other children leave.
        let mut style = Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: DefiniteLength::from(Pixels::ZERO).into(),
            ..Style::default()
        };
        style.size.height = line_height.into();
        style.min_size.width = Pixels::ZERO.into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let text_style = window.text_style();
        let rem = window.rem_size();
        let font_size = text_style.font_size.to_pixels(rem);
        let line_height = text_style.line_height_in_pixels(rem);
        let shape = |text: &str, window: &mut Window| {
            let run = text_style.to_run(text.len());
            window
                .text_system()
                .shape_line(SharedString::from(text.to_string()), font_size, &[run], None)
        };
        // Half a point of slack: a shaped width a hair over a whole point
        // still fits the box laid out for it.
        let width = bounds.size.width.as_f32() + 0.5;
        let text = shelbi_app::view::fit_label(&self.steps, width, |s| shape(s, window).width.as_f32())?;
        Some((shape(&text, window), line_height))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((line, line_height)) = prepaint else {
            return;
        };
        let origin = gpui::point(bounds.right() - line.width, bounds.origin.y);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let _ = line.paint(origin, *line_height, TextAlign::Left, None, window, cx);
        });
    }
}
