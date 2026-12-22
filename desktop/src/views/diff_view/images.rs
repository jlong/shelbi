//! The changed images in the diff's rows: each file's before and after side by
//! side, or as an onion skin, under the button that switches between the two.
//!
//! The state says which files have a preview, how tall it is and where its
//! pictures go ([`shelbi_app::diff::image`]). Here the files are decoded, off
//! the UI thread, and a preview in view is drawn as one element over its rows,
//! clipped to the body like the text.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    div, img, point, prelude::*, px, AnyElement, App, Bounds, Context, Div, MouseButton, ObjectFit, Pixels, Point,
    RenderImage, SharedString, SvgRenderer, Task, Window,
};
use shelbi_app::diff::image::{
    first_frame, DiffImage, ImageFormat, ImageRect, ImageSetup, IMAGE_HEAD_ROWS, ONION_OPACITY,
};
use shelbi_app::diff::{DiffAction, ImageMode, Row, Side};

use super::DiffView;
use crate::theme::diff::DiffColors;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The space either side of a preview: past the cursor's bar, and short of the
/// scrollbar.
const MARGIN: f32 = 12.0;
/// The space between two pictures side by side.
const GAP: f32 = 16.0;
/// The longest side a picture may have: what every GPU takes as one texture.
const MAX_SIDE: u32 = 8_192;
/// The formats gpui decodes.
const FORMATS: &[ImageFormat] =
    &[ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif, ImageFormat::Webp, ImageFormat::Bmp];
/// How much decoded picture to keep for files scrolled out of view.
const KEEP_BYTES: usize = 128 * 1024 * 1024;

/// How previews are drawn in a body `bounds` big.
pub(super) fn setup(bounds: Bounds<Pixels>, row_h: Pixels) -> ImageSetup {
    ImageSetup {
        width: (f32::from(bounds.size.width) - 2.0 * MARGIN).max(1.0),
        row: f32::from(row_h),
        gap: GAP,
        max_side: MAX_SIDE,
        formats: FORMATS,
    }
}

enum Picture {
    /// Being decoded. Dropping it calls that off.
    Decoding(#[allow(dead_code)] Task<()>),
    Ready(Arc<RenderImage>),
}

/// The pictures decoded so far, by [`DiffImage::id`].
#[derive(Default)]
pub(super) struct Pictures(HashMap<u64, Picture>);

impl Pictures {
    fn ready(&self, id: u64) -> Option<Arc<RenderImage>> {
        match self.0.get(&id) {
            Some(Picture::Ready(image)) => Some(image.clone()),
            _ => None,
        }
    }

    /// Let go of what isn't in `shown`, once there's a lot of it.
    fn trim(&mut self, shown: &[u64], window: &mut Window) {
        let size = |image: &RenderImage| image.as_bytes(0).map_or(0, <[u8]>::len);
        let held: usize = self
            .0
            .values()
            .map(|p| match p {
                Picture::Ready(image) => size(image),
                Picture::Decoding(_) => 0,
            })
            .sum();
        if held <= KEEP_BYTES {
            return;
        }
        self.0.retain(|id, picture| {
            let keep = shown.contains(id);
            if let (false, Picture::Ready(image)) = (keep, &*picture) {
                let _ = window.drop_image(image.clone());
            }
            keep
        });
    }

    /// Free every texture: the view is going away.
    pub(super) fn release(&mut self, cx: &mut App) {
        for (_, picture) in self.0.drain() {
            if let Picture::Ready(image) = picture {
                cx.drop_image(image, None);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn decoded(&self) -> usize {
        self.0.values().filter(|p| matches!(p, Picture::Ready(_))).count()
    }
}

/// `image` as gpui draws it, or `None` when it's damaged.
fn decode(image: &DiffImage, svg: SvgRenderer) -> Option<Arc<RenderImage>> {
    let format = match image.format {
        ImageFormat::Png => gpui::ImageFormat::Png,
        ImageFormat::Jpeg => gpui::ImageFormat::Jpeg,
        ImageFormat::Gif => gpui::ImageFormat::Gif,
        ImageFormat::Webp => gpui::ImageFormat::Webp,
        ImageFormat::Bmp => gpui::ImageFormat::Bmp,
    };
    // gpui would decode every frame of an animation; a diff shows the first.
    let bytes = first_frame(image.format, image.bytes()?);
    let decoded = gpui::Image::from_bytes(format, bytes).to_image_data(svg).ok()?;
    (decoded.frame_count() > 0).then_some(decoded)
}

/// The previews in view, each with where its first row is (above the body when
/// that's scrolled away). Starts decoding any picture that isn't.
pub(super) fn previews(
    view: &mut DiffView,
    bounds: Bounds<Pixels>,
    row_h: Pixels,
    focused: bool,
    window: &mut Window,
    cx: &mut Context<DiffView>,
) -> Vec<(AnyElement, Point<Pixels>)> {
    let mut files: Vec<(u32, Pixels)> = Vec::new();
    for (offset, row) in view.state().visible_rows().iter().enumerate() {
        if let Row::Image { file, line } = *row {
            if files.last().is_none_or(|(last, _)| *last != file) {
                files.push((file, row_h * (offset as f32 - f32::from(line))));
            }
        }
    }
    let shown: Vec<DiffImage> = files
        .iter()
        .filter_map(|(file, _)| view.state().image_preview(*file))
        .flat_map(|preview| [preview.old, preview.new])
        .filter_map(|version| version.image().cloned())
        .collect();
    view.pictures.trim(&shown.iter().map(|image| image.id).collect::<Vec<_>>(), window);
    for image in shown {
        if image.bytes().is_some() && !view.pictures.0.contains_key(&image.id) {
            let id = image.id;
            view.pictures.0.insert(id, Picture::Decoding(start(image, cx)));
        }
    }
    files
        .into_iter()
        .filter_map(|(file, y)| {
            let element = preview(view, file, bounds.size.width, row_h, focused, cx)?;
            Some((element, point(bounds.origin.x + px(MARGIN), bounds.origin.y + y)))
        })
        .collect()
}

/// Decode `image` off the UI thread, then draw it or say it's damaged.
fn start(image: DiffImage, cx: &mut Context<DiffView>) -> Task<()> {
    let svg = cx.svg_renderer();
    cx.spawn(async move |this, cx| {
        let id = image.id;
        let decoded = cx.background_spawn(async move { decode(&image, svg) }).await;
        let _ = this.update(cx, |view, cx| {
            match decoded {
                Some(decoded) => {
                    view.pictures.0.insert(id, Picture::Ready(decoded));
                }
                None => {
                    view.pictures.0.remove(&id);
                    view.session.state_mut().image_failed(id);
                }
            }
            cx.notify();
        });
    })
}

fn preview(
    view: &DiffView,
    file: u32,
    width: Pixels,
    row_h: Pixels,
    focused: bool,
    cx: &mut Context<DiffView>,
) -> Option<AnyElement> {
    let theme = Theme::of(cx);
    let colors = DiffColors::of(&theme);
    let state = view.state();
    let preview = state.image_preview(file)?;
    let layout = preview.layout;
    let on_button = focused && state.table().rows.get(state.cursor()) == Some(&Row::Image { file, line: 0 });
    let button = preview.button.map(|to| {
        style::button(
            SharedString::from(format!("diff-image-mode-{file}")),
            to.label(),
            ButtonKind::Secondary,
            ButtonSize::XSmall,
            on_button,
            &theme,
        )
        // It stays inside its row, which is as tall as a line of code.
        .h(row_h - px(2.0))
        .debug_selector(move || format!("diff-image-mode-{file}"))
        // The press is the button's: the rows under it don't take the cursor.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _, window, cx| {
            this.take_focus(window, cx);
            this.list_focus = false;
            let row = Row::Image { file, line: 0 };
            if let Some(at) = this.state().table().rows.iter().position(|r| *r == row) {
                this.session.state_mut().click_row(at);
            }
            let effects = this.session.action(DiffAction::ToggleImageMode);
            this.client_effects(effects, cx);
            this.after_change();
            cx.notify();
        }))
    });
    let title = match preview.button {
        Some(_) => format!("Showing: {}", preview.title()),
        None => preview.title().to_string(),
    };
    let head = div()
        .absolute()
        .top_0()
        .left_0()
        .h(row_h)
        .flex()
        .items_center()
        .gap(px(8.0))
        .whitespace_nowrap()
        .children(button)
        .child(div().text_color(theme.muted).child(title));

    let second = px(layout.second);
    let width = (width - px(2.0 * MARGIN)).max(px(1.0));
    let label = |side: Side| {
        let (x, w, color, name) = match side {
            Side::Old => (px(0.0), second - px(GAP), colors.del, "old"),
            Side::New => (second, width - second, colors.add, "new"),
        };
        div()
            .debug_selector(move || format!("diff-image-label-{name}-{file}"))
            .absolute()
            .top(row_h)
            .left(x)
            .w(w.max(px(1.0)))
            .h(row_h)
            .line_height(row_h)
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_color(color)
            .child(preview.label(side))
    };
    let picture = |side: Side, rect: Option<ImageRect>| -> Option<Div> {
        let (rect, image) = (rect?, preview.version(side).image()?);
        let name = if side == Side::Old { "old" } else { "new" };
        let over = side == Side::New && preview.mode == ImageMode::OnionSkin;
        let base = div()
            .debug_selector(move || format!("diff-image-{name}-{file}"))
            .absolute()
            .top(row_h * f32::from(IMAGE_HEAD_ROWS))
            .left(px(rect.x))
            .w(px(rect.width))
            .h(px(rect.height));
        Some(match view.pictures.ready(image.id) {
            Some(decoded) => base
                .when(over, |d| d.opacity(ONION_OPACITY))
                .child(img(decoded).size_full().object_fit(ObjectFit::Fill)),
            // Its place, while it's decoded.
            None => base.bg(theme.background_hover),
        })
    };
    Some(
        div()
            .debug_selector(move || format!("diff-image-{file}"))
            .relative()
            .w(width)
            .h(row_h * f32::from(IMAGE_HEAD_ROWS + layout.rows))
            .type_style(Type::XSmall)
            .child(head)
            .child(label(Side::Old))
            .child(label(Side::New))
            .children(picture(Side::Old, layout.old))
            .children(picture(Side::New, layout.new))
            .into_any_element(),
    )
}
