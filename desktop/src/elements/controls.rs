//! The Figma form components (the Components page, `2196:10061`), styled in
//! the palette's roles. Settings composes them; any form can.
//!
//! - [`labeled_control`] (`2238:25403`): the label (Base, loud), the control,
//!   then an optional helper (X-Small, `form_hint`), 6px apart, at most
//!   [`LABELED_MAX_W`] wide;
//! - [`segmented_track`] and [`segment`] (`2238:25203`, item `2238:25185`):
//!   the `theme.search` track, 4px in, 10px corners; the selected item the
//!   canvas with the raised card's drops ([`selected_segment`]), which
//!   slides between items (a [`motion::SlideTrack`] probes them);
//! - [`textbox`] (`2238:25293`): 32px, a 1px `input_border` around the
//!   `textbox` well (5px corners inside 6), its text Base in `form_text`, or
//!   `form_hint` for a placeholder; focused, the edge is the
//!   `focus/default/ring` with the 3px `focus-glow` around it;
//!   [`textarea_box`] is its multi-line form (Contact Us' Message);
//! - [`picker`] (`2238:25517`): a textbox with a [`form_button`] after it,
//!   8px apart, [`CONTROL_W`] wide;
//! - [`form_button`] and [`form_icon_button`]: the Button component's
//!   Default style at the Base size (32px, 6px corners), and its 32px
//!   square Icon Button;
//! - [`check`] (`2238:25598`), [`checkbox`] (`2238:25621`) and
//!   [`checkbox_list`] (`2238:25702`): a 14px check (a 12px box, 2px
//!   corners, stroked 1px outside, as Figma strokes it) edged in
//!   `check_border` and checked in `check_fill` with Figma's 12pt mark,
//!   beside its label; the list stacks them 4px apart;
//! - [`icon_choice`] and [`icon_choices`]: a picture to pick (the App icon
//!   setting), its name in a tooltip. The Components page draws no such
//!   picker either, so it borrows the drawn controls' tokens: the segmented
//!   track's `theme.search` well (10px corners), its items' hover and press
//!   fills, and, picked, the checkbox's `check_fill` as a 2px ring with its
//!   `check_glow` around it, both laid over the well so picking moves
//!   nothing;
//! - [`Slider`]: a value along a track, its readout after it. The
//!   Components page draws no slider, so it is built from the tokens the
//!   drawn controls use: the segmented track's `theme.search` for the rail,
//!   `check_fill` (the forms' selected color) for the filled part, and a
//!   round thumb in the Button's fill over the canvas, with the textbox's
//!   edge and the raised drops; the focus ring and glow around the thumb
//!   while it has the keyboard. ← / → step it, ⇧← / ⇧→ step it further,
//!   Home / End go to the ends; a click or a drag on the track sets it.
//!   The rail spans the control (its ends line up with the label and the
//!   helper), so at either end the thumb overhangs it by half a thumb.
//!
//! [`motion::SlideTrack`]: crate::theme::motion::SlideTrack

use std::cell::Cell;
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    canvas, div, img, prelude::*, px, relative, App, Bounds, Context, DispatchPhase, Div, EventEmitter,
    FocusHandle, Focusable, Hsla, Image, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, SharedString, SpringAnimation, Stateful, Window, AnimationExt,
};

use crate::assets::{check_mark, heroicon, icons, Icon};
use crate::elements::terminal::metrics::PRIMARY_FAMILY as MONO_FAMILY;
use crate::theme::motion::{fill_layer, mix, SWITCH_EPSILON, SWITCH_SPRING};
use crate::theme::style::{
    self, button, focus_shadow, raised_drops, tooltip, ButtonKind, ButtonSize, Type, Typography, BUTTON_H,
};
use crate::theme::Theme;

/// A labeled control's widest: its helper wraps at this.
pub const LABELED_MAX_W: f32 = 640.0;
/// A form control's width (a picker, a full-width textbox, the Theme
/// segmented control, the checkbox list).
pub const CONTROL_W: f32 = 400.0;
/// The gap between a picker's textbox and its button, and between a
/// textbox and the icon buttons after it.
pub const CONTROL_GAP: f32 = 8.0;

/// A labeled control: `label`, then `control`, then `help` when given.
/// Further lines (a warning under the helper) go in as children. Only the
/// components sheet draws it now that the Settings pages use
/// `settings_ui`'s rows.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn labeled_control(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    help: Option<SharedString>,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .w_full()
        .max_w(px(LABELED_MAX_W))
        .child(
            div()
                .type_style(Type::Base)
                .text_color(theme.text_loud)
                .child(label.into()),
        )
        .child(div().flex().flex_row().items_start().w_full().child(control))
        .children(help.map(|help| helper(help, theme)))
}

/// A labeled control's helper line: X-Small in `form_hint`.
pub fn helper(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div().type_style(Type::XSmall).text_color(theme.form_hint).child(text.into())
}

/// A segmented control's track. Its items go in as children ([`segment`]),
/// after [`motion::origin_probe`] and, while the selection slides, a
/// [`motion::floating_chip`] painted by [`selected_segment`].
///
/// [`motion::origin_probe`]: crate::theme::motion::origin_probe
/// [`motion::floating_chip`]: crate::theme::motion::floating_chip
pub fn segmented_track(theme: &Theme) -> Div {
    div()
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .p(px(4.0))
        .rounded(px(10.0))
        .bg(theme.search)
}

/// Paint `el` as a segmented control's selected item: the canvas, 6px
/// corners, with the raised card's drops. The canvas is the opaque one
/// whatever the window's translucency: the drops would show through it.
pub fn selected_segment<E: Styled>(el: E, theme: &Theme) -> E {
    el.bg(theme.opaque().canvas).rounded(px(6.0)).shadow(raised_drops(theme))
}

/// One item of a [`segmented_track`]: 24px, 12px across, Base in
/// `form_text`; selected, Base medium and loud on the [`selected_segment`]
/// (unless `chip_inline` is false while a sliding chip stands in).
/// Unselected, no fill: the pointer changes only the cursor.
pub fn segment(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    chip_inline: bool,
    theme: &Theme,
) -> Stateful<Div> {
    segment_with(id, None, label, selected, chip_inline, theme)
}

/// A [`segment`] with `icon` (16px, in the label's color) before its label,
/// 6px apart (the Jobs and Reminders toolbar's `[Jobs | Reminders]`). The
/// icon is `<id>-icon` to a test.
pub fn icon_segment(
    id: impl Into<SharedString>,
    icon: Icon,
    label: impl Into<SharedString>,
    selected: bool,
    chip_inline: bool,
    theme: &Theme,
) -> Stateful<Div> {
    segment_with(id, Some(icon), label, selected, chip_inline, theme)
}

fn segment_with(
    id: impl Into<SharedString>,
    icon: Option<Icon>,
    label: impl Into<SharedString>,
    selected: bool,
    chip_inline: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let icon_selector = format!("{id}-icon");
    let selector = id.clone();
    let d = div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h(px(24.0))
        .px(px(12.0))
        .rounded(px(6.0))
        .whitespace_nowrap()
        .cursor_pointer();
    let d = if selected {
        let d = d.type_style(Type::BaseMedium).text_color(theme.text_loud);
        if chip_inline {
            selected_segment(d, theme)
        } else {
            d
        }
    } else {
        d.type_style(Type::Base).text_color(theme.form_text)
    };
    let color = if selected { theme.text_loud } else { theme.form_text };
    d.when_some(icon, |d, icon| {
        d.gap(px(6.0)).child(
            div()
                .debug_selector(move || icon_selector)
                .flex_none()
                .child(heroicon(icon).size(px(16.0)).text_color(color)),
        )
    })
    .child(label.into())
}

/// The focus glow around a focused control whose corners are `radius`: a
/// 3px band in `color` just outside it (the ring, the control's own edge,
/// keeps its color).
fn glow(radius: f32, color: Hsla) -> Div {
    div()
        .absolute()
        .top(px(-3.0))
        .left(px(-3.0))
        .right(px(-3.0))
        .bottom(px(-3.0))
        .rounded(px(radius + 3.0))
        .border(px(3.0))
        .border_color(color)
}

/// A textbox around `content` (an `Input` with its appearance off, or the
/// text itself): 32px tall, the caller sets its width. `focused` turns the
/// edge to the focus ring, with the glow around it.
pub fn textbox(content: impl IntoElement, focused: bool, theme: &Theme) -> Div {
    let edge = if focused {
        theme.focus_ring
    } else {
        theme.input_border
    };
    edged_textbox(content, edge, focused.then_some(theme.focus_glow), theme)
}

/// A [`textbox`] holding text it won't take (a color that isn't one): the
/// edge in `error`, and its glow while focused. The Components page draws
/// no error state for the Textbox, so this is the form's own.
pub fn invalid_textbox(content: impl IntoElement, focused: bool, theme: &Theme) -> Div {
    edged_textbox(content, theme.error, focused.then(|| theme.error.opacity(0.3)), theme)
}

fn edged_textbox(content: impl IntoElement, edge: Hsla, glow_color: Option<Hsla>, theme: &Theme) -> Div {
    edged(div().relative().flex().flex_row().flex_none().h(px(BUTTON_H)), edge, theme)
        .child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .rounded(px(5.0))
                .bg(theme.textbox)
                .type_style(Type::Base)
                .text_color(theme.form_text)
                .child(content),
        )
        .children(glow_color.map(|color| glow(6.0, color)))
}

/// A textbox's 1px `edge` around its well. Opaque, the edge is the box's
/// fill, showing 1px around the well, so the well's 5px corners sit inside
/// the box's 6px as Figma nests them. Translucent, the well is a tint of the
/// glass ([`crate::theme::glass`]) and a fill under it would show through,
/// so the edge is a 1px border around it instead (the same box).
fn edged(el: Div, edge: Hsla, theme: &Theme) -> Div {
    let el = el.rounded(px(6.0));
    if theme.translucent() {
        el.border_1().border_color(edge)
    } else {
        el.p(px(1.0)).bg(edge)
    }
}

/// A multi-line [`textbox`] around `content` (a `Textarea` with its
/// appearance off): the same 1px edge, `textbox` well and focus glow, as
/// tall as its content (the caller sets its width).
pub fn textarea_box(content: impl IntoElement, focused: bool, theme: &Theme) -> Div {
    textarea_frame(
        div()
            .px(px(8.0))
            .py(px(6.0))
            .type_style(Type::Base)
            .text_color(theme.form_text)
            .child(content),
        focused,
        theme,
    )
}

/// The frame of a multi-line textbox around `well` (the caller's inset,
/// type and content): `well` takes the `textbox` fill inside the 1px edge,
/// which turns to the focus ring, with the glow around it, while
/// `focused`. Focus never changes the fill. [`textarea_box`] is this with
/// the compact inset; a tall editor sets its own inset and height.
pub fn textarea_frame(well: Div, focused: bool, theme: &Theme) -> Div {
    let edge = if focused { theme.focus_ring } else { theme.input_border };
    edged(div().relative().flex().flex_row(), edge, theme)
        .child(well.relative().flex_1().min_w_0().rounded(px(5.0)).bg(theme.textbox))
        .children(focused.then(|| glow(6.0, theme.focus_glow)))
}

/// A picker: `textbox` (it grows) and `button` after it, [`CONTROL_W`]
/// wide.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))] // The components sheet draws it.
pub fn picker(textbox: impl IntoElement, button: impl IntoElement) -> Div {
    div()
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(CONTROL_GAP))
        .w(px(CONTROL_W))
        .child(textbox)
        .child(button)
}

/// A form's button (a picker's Browse): the Button component's Default
/// style at the Base size. Hover and press fade to the stronger fills.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))] // The components sheet draws it.
pub fn form_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    button(id, label, ButtonKind::Secondary, ButtonSize::Base, false, theme).whitespace_nowrap()
}

/// The Icon Button beside a textbox: 32px square, 6px corners, `icon` in
/// `button_icon` on `theme.background`. `inert` dims it and drops the
/// pointer (a stepper at its end).
pub fn form_icon_button(id: impl Into<SharedString>, icon: Icon, inert: bool, theme: &Theme) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let d = div()
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(BUTTON_H))
        .rounded(px(6.0))
        .when(inert, |d| d.opacity(0.4))
        .when(!inert, |d| d.cursor_pointer());
    fill_layer(d, id, px(6.0), [theme.background, theme.background_hover, theme.background_active])
        .child(heroicon(icon).text_color(theme.button_icon))
}

/// The check by itself: Figma's 12px box with 2px corners and a 1px stroke
/// outside it, so 14px edge to edge (3px corners). Unchecked, the
/// `textbox` well in a `check_border` edge (`checkbox/default/border`, its
/// own token: lighter than a textbox's edge in Dark); checked,
/// `check_fill` with the mark in white. `focused` turns the edge to the
/// ring (`check_fill` when checked) with the glow around it.
pub fn check(selected: bool, focused: bool, theme: &Theme) -> Div {
    check_parts(selected, focused, theme, None)
}

/// [`check`], its mark and glow carrying `{selector}-mark` and
/// `{selector}-ring` debug selectors when `selector` is given, so a test can
/// see whether a [`checkbox`] draws checked or focused.
fn check_parts(selected: bool, focused: bool, theme: &Theme, selector: Option<SharedString>) -> Div {
    let mark_selector = selector.clone();
    let (fill, edge) = if selected {
        (theme.check_fill, theme.check_fill)
    } else if focused {
        (theme.textbox, theme.focus_ring)
    } else {
        (theme.textbox, theme.check_border)
    };
    let glow_color = if selected {
        theme.check_glow
    } else {
        theme.focus_glow
    };
    div()
        .relative()
        .flex_none()
        .size(px(14.0))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .rounded(px(3.0))
                .border_1()
                .border_color(edge)
                .bg(fill),
        )
        .when(selected, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(1.0))
                    .left(px(1.0))
                    .when_some(mark_selector, |d, s| d.debug_selector(move || format!("{s}-mark")))
                    .child(check_mark().text_color(theme.text_on_color)),
            )
        })
        .when(focused, |d| {
            d.child(
                glow(3.0, glow_color).when_some(selector, |d, s| d.debug_selector(move || format!("{s}-ring"))),
            )
        })
}

/// The Switch (`2739:1615`): a 36 × 22 pill with an 18pt white thumb 2pt
/// in, at the left when off on the Default control fill (`background`),
/// at the right when on in the checked-control tint (`check_fill`, the
/// checkbox's). The caller gives it a visible label beside it and its role.
///
/// `id` keys its motion ([`switch_motion`]): a change slides the thumb
/// across and crossfades the track. Debug selectors: `switch-on` or
/// `switch-off` on the whole, `{id}-knob` on the thumb.
pub fn switch(id: impl Into<SharedString>, on: bool, theme: &Theme) -> Div {
    const W: f32 = 36.0;
    const H: f32 = 22.0;
    const THUMB: f32 = 18.0;
    const INSET: f32 = (H - THUMB) / 2.0;
    let id: SharedString = id.into();
    let knob = format!("{id}-knob");
    let (off_fill, on_fill) = (theme.background, theme.check_fill);
    div()
        .debug_selector(move || if on { "switch-on".into() } else { "switch-off".into() })
        .relative()
        .flex_none()
        .w(px(W))
        .h(px(H))
        .child(div().absolute().top_0().left_0().size_full().rounded_full().with_spring(
            SharedString::from(format!("{id}-motion")),
            switch_motion(on),
            move |d, v: f32| {
                let v = v.clamp(0.0, 1.0);
                d.bg(mix(off_fill, on_fill, v)).child(
                    div()
                        .debug_selector(move || knob.clone())
                        .absolute()
                        .top(px(INSET))
                        .left(px(switch_knob_left(v, W, THUMB, INSET)))
                        .size(px(THUMB))
                        .rounded_full()
                        .bg(gpui::white()),
                )
            },
        ))
}

/// A switch's spring toward `on` (1) or off (0): a newly drawn switch
/// starts at rest there, a change eases to the other end on
/// [`SWITCH_SPRING`], a change mid-way reverses from where the knob is,
/// and under Reduce Motion gpui draws the end at once.
fn switch_motion(on: bool) -> SpringAnimation<f32> {
    SpringAnimation::new(SWITCH_SPRING).to(if on { 1.0 } else { 0.0 }).with_epsilon(SWITCH_EPSILON)
}

/// A switch knob's left edge at `v` of the way from off (0) to on (1): `inset`
/// in from the track's left end, `inset` in from its right.
fn switch_knob_left(v: f32, track_w: f32, knob: f32, inset: f32) -> f32 {
    inset + (track_w - knob - 2.0 * inset) * v
}

/// The scrollbar's thumb beside a scrolling list, while it scrolls (`None`
/// when the list fits, and before it was first laid out). The list's parent
/// is `relative()`; the list notifies on the wheel, to move it.
pub fn scroll_thumb(selector: &'static str, scroll: &gpui::ScrollHandle, theme: &Theme) -> Option<Div> {
    let max = scroll.max_offset().y;
    (max > px(0.5)).then(|| {
        let view = scroll.bounds().size.height;
        let track = view - px(4.0);
        let thumb = (track * (view / (view + max))).max(px(24.0));
        let at = (-scroll.offset().y / max).clamp(0.0, 1.0);
        div()
            .debug_selector(move || selector.into())
            .absolute()
            .right(px(1.0))
            .top(px(2.0) + (track - thumb) * at)
            .w(px(6.0))
            .h(thumb)
            .rounded(px(3.0))
            .bg(theme.muted)
    })
}

/// A checkbox: the [`check`] and its label (Base; loud when checked,
/// `form_text` when not), 8px apart, 2px in. Debug selectors: `id` on the
/// whole row, `{id}-mark` on the check mark while selected, `{id}-ring` on
/// the focus glow while focused.
pub fn checkbox(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    focused: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let id_selector = id.clone();
    div()
        .id(id)
        .debug_selector(move || id_selector.to_string())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(2.0))
        .cursor_pointer()
        .child(check_parts(selected, focused, theme, Some(selector.clone())))
        .child(
            div()
                .type_style(Type::Base)
                .whitespace_nowrap()
                .text_color(if selected { theme.text_loud } else { theme.form_text })
                .child(label.into()),
        )
}

/// An [`icon_choice`]'s picture, in points.
pub const CHOICE_IMAGE: f32 = 64.0;

/// The gap between an [`icon_choice`]'s well and its picture, all round.
const CHOICE_PAD: f32 = 12.0;

/// The icon inside an [`icon_choice`]'s picture: an app icon as macOS
/// draws it, on Apple's grid (an 824 squircle with 185.4 corners, centered
/// on a 1024 canvas), so it sits 100/1024 of the picture in from each edge.
/// Every Shelbi icon is masked to that grid (the Retro pair within a point
/// and a half of it).
const CHOICE_ICON_INSET: f32 = CHOICE_IMAGE * 100.0 / 1024.0;
const CHOICE_ICON_RADIUS: f32 = CHOICE_IMAGE * 185.4 / 1024.0;

/// An [`icon_choice`]'s well's corners, concentric with the icon's: its
/// curve carried out across the transparent margin and the well's padding
/// (about 30), so the gap is as wide at the corners as along the sides.
const CHOICE_RADIUS: f32 = CHOICE_ICON_RADIUS + CHOICE_ICON_INSET + CHOICE_PAD;

/// A picture to pick: `image` at [`CHOICE_IMAGE`] in a `theme.search` well
/// [`CHOICE_PAD`] around it, its corners concentric with the icon's (its
/// debug selector `id`), `name` under it (Small, `form_text`, `text_loud` when picked: the color changes, not the weight,
/// so nothing widens), wrapping at the well's width. Picked, the well is
/// ringed in `check_fill` with the glow around it, both laid over it, so a
/// picked tile and an unpicked one have the same bounds. The tile (well and
/// name) is `{id}-tile`, and takes the click.
pub fn icon_choice(
    id: impl Into<SharedString>,
    image: Arc<Image>,
    name: impl Into<SharedString>,
    selected: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let well = div()
        .id(SharedString::from(format!("{id}-well")))
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .p(px(CHOICE_PAD))
        .rounded(px(CHOICE_RADIUS))
        .bg(theme.search);
    let clear = theme.background_hover.opacity(0.0);
    let well = fill_layer(well, id.clone(), px(CHOICE_RADIUS), [clear, theme.background_hover, theme.background_active])
        .child(img(image).size(px(CHOICE_IMAGE)).flex_none())
        .when(selected, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .rounded(px(CHOICE_RADIUS))
                    .border(px(2.0))
                    .border_color(theme.check_fill),
            )
            .child(glow(CHOICE_RADIUS, theme.check_glow))
        });
    let tile = SharedString::from(format!("{id}-tile"));
    let tile_selector = tile.clone();
    div()
        .id(tile)
        .debug_selector(move || tile_selector.to_string())
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .w(px(CHOICE_IMAGE + 2.0 * CHOICE_PAD))
        .cursor_pointer()
        .child(div().debug_selector(move || selector.to_string()).flex().flex_none().child(well))
        .child(
            div()
                .w_full()
                .text_center()
                .type_style(Type::Small)
                .text_color(if selected { theme.text_loud } else { theme.form_text })
                .child(name.into()),
        )
}

/// A row of [`icon_choice`]s, 16px apart (room for a picked one's glow).
pub fn icon_choices() -> Div {
    div().flex().flex_row().flex_none().items_start().gap(px(16.0)).py(px(3.0)).px(px(3.0))
}

/// A checkbox list: its [`checkbox`]es stacked 4px apart, 4px in from top
/// and bottom, [`CONTROL_W`] wide.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))] // The components sheet draws it.
pub fn checkbox_list() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(4.0))
        .py(px(4.0))
        .w(px(CONTROL_W))
}

/// A slider's thumb, across.
pub const THUMB: f32 = 16.0;
/// A slider's rail, tall.
const RAIL_H: f32 = 4.0;
/// The slider's height: the thumb with its glow's room.
const SLIDER_H: f32 = 24.0;
/// The slider's track in a settings row.
const TRACK_W: f32 = 200.0;
/// The readout's column after the track.
const READOUT_W: f32 = 48.0;

/// `value` moved `delta` along `range`, stopping at its ends.
pub fn slider_step(value: i32, delta: i32, range: &RangeInclusive<i32>) -> i32 {
    value.saturating_add(delta).clamp(*range.start(), *range.end())
}

/// Where along the rail `value` sits, 0 to 1.
pub fn slider_fraction(value: i32, range: &RangeInclusive<i32>) -> f32 {
    let span = (range.end() - range.start()) as f32;
    if span <= 0.0 {
        return 0.0;
    }
    ((value - range.start()) as f32 / span).clamp(0.0, 1.0)
}

/// The value under `x` on a track spanning `left..right` (the thumb's
/// center travels it), to the nearest whole step.
pub fn slider_value_at(x: f32, left: f32, right: f32, range: &RangeInclusive<i32>) -> i32 {
    let t = if right > left { ((x - left) / (right - left)).clamp(0.0, 1.0) } else { 0.0 };
    let span = (range.end() - range.start()) as f32;
    range.start() + (t * span).round() as i32
}

/// What a [`Slider`] tells its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliderEvent {
    /// The value moved (each step of a drag): show it.
    Changed(i32),
    /// The user let go (the end of a drag or click, or a key step): keep it.
    Committed(i32),
}

/// A slider: a value in `range` along a 200pt track, its readout (the value
/// and `unit`, right-aligned Small in `form_text`, 48 wide) 12 after it.
pub struct Slider {
    id: SharedString,
    value: i32,
    range: RangeInclusive<i32>,
    /// What ← / → move it by, and ⇧← / ⇧→.
    step: i32,
    big_step: i32,
    unit: &'static str,
    disabled: bool,
    focus: FocusHandle,
    /// The track's bounds as last painted (where a click or drag lands):
    /// the rail's, which the thumb's center travels end to end.
    track: Rc<Cell<Option<Bounds<Pixels>>>>,
    dragging: bool,
}

impl EventEmitter<SliderEvent> for Slider {}

impl Focusable for Slider {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Slider {
    pub fn new(
        id: impl Into<SharedString>,
        value: i32,
        range: RangeInclusive<i32>,
        (step, big_step): (i32, i32),
        unit: &'static str,
        cx: &mut Context<Self>,
    ) -> Self {
        Slider {
            id: id.into(),
            value: value.clamp(*range.start(), *range.end()),
            range,
            step,
            big_step,
            unit,
            disabled: false,
            focus: cx.focus_handle().tab_stop(true),
            track: Rc::default(),
            dragging: false,
        }
    }

    #[cfg(test)]
    pub fn value(&self) -> i32 {
        self.value
    }

    /// Show `value` (clamped) without telling the owner: a value set
    /// elsewhere.
    pub fn set_value(&mut self, value: i32, cx: &mut Context<Self>) {
        let value = value.clamp(*self.range.start(), *self.range.end());
        if value != self.value {
            self.value = value;
            cx.notify();
        }
    }

    /// Dim the slider and stop it taking input.
    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if disabled != self.disabled {
            self.disabled = disabled;
            self.dragging = false;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Move to `value` (clamped) as the user did, telling the owner it
    /// changed.
    fn change(&mut self, value: i32, cx: &mut Context<Self>) {
        let value = value.clamp(*self.range.start(), *self.range.end());
        if value != self.value {
            self.value = value;
            cx.emit(SliderEvent::Changed(value));
            cx.notify();
        }
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        cx.emit(SliderEvent::Committed(self.value));
    }

    /// The keys: ← / → a step, with ⇧ a big step, Home / End the ends.
    /// Returns whether the key was the slider's.
    pub fn key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) -> bool {
        if self.disabled {
            return false;
        }
        let by = if shift { self.big_step } else { self.step };
        let next = match key {
            "left" => slider_step(self.value, -by, &self.range),
            "right" => slider_step(self.value, by, &self.range),
            "home" => *self.range.start(),
            "end" => *self.range.end(),
            _ => return false,
        };
        self.change(next, cx);
        self.commit(cx);
        true
    }

    /// The value under window `x` on the track as last painted.
    fn value_at(&self, x: Pixels) -> Option<i32> {
        let b = self.track.get()?;
        Some(slider_value_at(x.as_f32(), b.left().as_f32(), b.right().as_f32(), &self.range))
    }

    fn press(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        window.focus(&self.focus, cx);
        self.dragging = true;
        if let Some(value) = self.value_at(x) {
            self.change(value, cx);
        }
        cx.notify();
    }

    fn drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(value) = self.value_at(x).filter(|_| self.dragging) {
            self.change(value, cx);
        }
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.dragging) {
            self.commit(cx);
            cx.notify();
        }
    }
}

impl Render for Slider {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let fraction = slider_fraction(self.value, &self.range);
        let focused = !self.disabled && self.focus.is_focused(window);
        let track = self.track.clone();
        let weak = cx.entity().downgrade();
        let dragging = self.dragging;
        // Measure the track, and while a drag is on follow the pointer
        // anywhere in the window until the button comes up.
        let probe = canvas(
            move |bounds, _, _| track.set(Some(bounds)),
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let moved = weak.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = moved.update(cx, |s, cx| s.drag(e.position.x, cx));
                    }
                });
                let up = weak.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = up.update(cx, |s, cx| s.release(cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let mut shadows = raised_drops(&theme);
        if focused {
            shadows.extend(focus_shadow(&theme));
        }
        let thumb_id = SharedString::from(format!("{}-thumb", self.id));
        let thumb = div()
            .absolute()
            .top(px((SLIDER_H - THUMB) / 2.0))
            .left(px(-THUMB / 2.0))
            .size(px(THUMB))
            .rounded_full()
            .bg(theme.opaque().canvas)
            .border_1()
            .border_color(theme.input_border)
            .shadow(shadows)
            .when(!self.disabled, |d| d.cursor_pointer())
            // At either end half the thumb hangs past the track, outside
            // its hitbox: the thumb takes its own presses.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    this.press(e.position.x, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.release(cx)))
            .child(fill_layer(
                div().id(thumb_id.clone()).debug_selector(move || thumb_id.to_string()).size_full().rounded_full(),
                format!("{}-thumb", self.id),
                px(THUMB / 2.0),
                [theme.background, theme.background_hover, theme.background_active],
            ));
        let rail =
            |d: Div| d.absolute().top(px((SLIDER_H - RAIL_H) / 2.0)).left_0().h(px(RAIL_H)).rounded(px(RAIL_H / 2.0));
        // The rail spans the track, its ends on the label's and helper's
        // edges, and the thumb's center travels it end to end: at either
        // end the thumb (with its ring and glow) overhangs the control by
        // half a thumb, into the page's padding or the readout's gap.
        let thumb = div().absolute().top_0().left(relative(fraction)).child(thumb);
        let selector = self.id.clone();
        let track = div()
            .id(self.id.clone())
            .debug_selector(move || selector.to_string())
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .h(px(SLIDER_H))
            .when(!self.disabled, |d| d.cursor_pointer())
            .child(probe)
            .child(rail(div()).right_0().bg(theme.search))
            .child(rail(div()).w(relative(fraction)).bg(theme.check_fill))
            .child(thumb)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                if this.key(e.keystroke.key.as_str(), e.keystroke.modifiers.shift, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    this.press(e.position.x, window, cx);
                    cx.stop_propagation();
                }),
            )
            // A click lets go before the drag's window-wide listener is
            // painted.
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.release(cx)));
        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .w(px(TRACK_W + 12.0 + READOUT_W))
            .when(self.disabled, |d| d.opacity(0.4))
            .child(track)
            .child(
                div()
                    .flex_none()
                    .w(px(READOUT_W))
                    .text_right()
                    .type_style(Type::Small)
                    .text_color(theme.form_text)
                    .child(format!("{}{}", self.value, self.unit)),
            )
    }
}

// ---- the Settings controls (`Plans/desktop-settings-redesign.md`) ----------
//
// Every control in a settings row is 32 tall. A text field there takes the
// **field** treatment instead of the black `textbox` well: the `toolbar`
// tint as its fill and a 1px `input_border` edge, 6pt corners, the focus
// ring unchanged (the glass mode's edged look made the default; no new
// role). The Select is `elements::select`, the option list
// `elements::option_list`.

/// A text field in a settings row.
pub const FIELD_W: f32 = 280.0;
/// A number field, its unit inside it.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const NUMBER_W: f32 = 96.0;
/// A path field, its buttons inside it.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const PATH_W: f32 = 320.0;
/// A color field (the swatch and the hex).
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const COLOR_W: f32 = 112.0;
/// A color field's swatch.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const SWATCH: f32 = 20.0;
/// Between a stepper's field and its buttons, and between keycaps.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const STEPPER_GAP: f32 = 4.0;
/// The Settings switch's track and knob.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const SWITCH_W: f32 = 32.0;
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const SWITCH_H: f32 = 18.0;
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const SWITCH_KNOB: f32 = 14.0;
/// A keycap's height and least width.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const KEYCAP_H: f32 = 24.0;
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub const KEYCAP_MIN_W: f32 = 32.0;

/// The focus glow around a control with a 1px border of its own (an
/// absolute child sits inside the border, so it steps out past it).
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
fn glow_past_border(radius: f32, color: Hsla) -> Div {
    div()
        .absolute()
        .top(px(-4.0))
        .left(px(-4.0))
        .right(px(-4.0))
        .bottom(px(-4.0))
        .rounded(px(radius + 3.0))
        .border(px(3.0))
        .border_color(color)
}

/// The field treatment around `content`: 32pt, the `toolbar` tint in a 1px
/// `edge`, 8pt in, Base in `form_text`, with `glow` around it while
/// focused. The caller sets the width.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
fn field_frame(content: impl IntoElement, edge: Hsla, glow_color: Option<Hsla>, theme: &Theme) -> Div {
    div()
        .relative()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .h(px(BUTTON_H))
        .px(px(8.0))
        .rounded(px(6.0))
        .bg(theme.toolbar)
        .border_1()
        .border_color(edge)
        .type_style(Type::Base)
        .text_color(theme.form_text)
        .child(content)
        .children(glow_color.map(|color| glow_past_border(6.0, color)))
}

/// A settings text field around `content` (an `Input` with its appearance
/// off, or the text itself): the field treatment, its edge the focus ring
/// with the glow around it while `focused`.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn field(content: impl IntoElement, focused: bool, theme: &Theme) -> Div {
    let edge = if focused { theme.focus_ring } else { theme.input_border };
    field_frame(content, edge, focused.then_some(theme.focus_glow), theme)
}

/// A [`field`] holding a value it won't take: the `error` edge, and its
/// glow while focused (the row's error line says why).
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn invalid_field(content: impl IntoElement, focused: bool, theme: &Theme) -> Div {
    field_frame(content, theme.error, focused.then(|| theme.error.opacity(0.3)), theme)
}

/// A multi-line [`field`] around `well` (the caller's inset, type and
/// content): the same fill, edge and focus, as tall as its content.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn field_area(well: Div, focused: bool, theme: &Theme) -> Div {
    let edge = if focused { theme.focus_ring } else { theme.input_border };
    div()
        .relative()
        .flex()
        .flex_row()
        .rounded(px(6.0))
        .bg(theme.toolbar)
        .border_1()
        .border_color(edge)
        .child(well.flex_1().min_w_0())
        .children(focused.then(|| glow_past_border(6.0, theme.focus_glow)))
}

/// `el` in the monospace face Settings sets code in (branch names,
/// `owner/repo`, IDs, commands, hex colors): the terminal's face at 13 /
/// 18.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn mono<E: Styled>(el: E) -> E {
    el.font_family(MONO_FAMILY).text_size(px(13.0)).line_height(px(18.0))
}

/// A number field around `content`: a [`field`] [`NUMBER_W`] wide with
/// `unit` inside it on the right (Small, `muted`: "sec", "pt").
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn number_field(
    content: impl IntoElement,
    unit: impl Into<SharedString>,
    focused: bool,
    invalid: bool,
    theme: &Theme,
) -> Div {
    let content = div()
        .flex()
        .flex_row()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(4.0))
        .child(div().flex_1().min_w_0().child(content))
        .child(div().flex_none().type_style(Type::Small).text_color(theme.muted).child(unit.into()));
    let frame = if invalid {
        invalid_field(content, focused, theme)
    } else {
        field(content, focused, theme)
    };
    frame.w(px(NUMBER_W))
}

/// What ↑ / ↓ move a number field by: 1, or 10 with ⇧. `None` for any
/// other key.
pub fn number_step(key: &str, shift: bool) -> Option<i64> {
    let by = if shift { 10 } else { 1 };
    match key {
        "up" => Some(by),
        "down" => Some(-by),
        _ => None,
    }
}

/// A stepper: `field` (a [`number_field`]), then `down` and `up` (32pt
/// icon buttons), 4 apart.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn stepper(field: impl IntoElement, down: impl IntoElement, up: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(STEPPER_GAP))
        .child(field)
        .child(down)
        .child(up)
}

#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
type ClickFn = Rc<dyn Fn(&gpui::ClickEvent, &mut Window, &mut App)>;

/// A path field `id` showing `path`: see [`PathField`].
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn path_field(id: impl Into<SharedString>, path: Option<SharedString>, theme: &Theme) -> PathField {
    PathField {
        id: id.into(),
        path,
        missing: "Not found".into(),
        choose: None,
        reset: None,
        reset_tooltip: None,
        reset_id: None,
        choose_id: None,
        disabled: false,
        theme: *theme,
    }
}

/// A read-only path in a [`PATH_W`] row: the field (it grows) holding the
/// path middle-truncated (`/Users/jlong/…/wt/charlie`), the whole of it in a
/// tooltip; while the path is overridden a 24pt `ARROW_UTURN_LEFT` reset
/// inside the field's right edge; then a Small `Secondary` "Choose…". With
/// no path the field reads its `missing` text in `error`. Parts:
/// `{id}-field`, `{id}-reset`, `{id}-choose`.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
#[derive(IntoElement)]
pub struct PathField {
    id: SharedString,
    path: Option<SharedString>,
    missing: SharedString,
    choose: Option<ClickFn>,
    reset: Option<ClickFn>,
    reset_tooltip: Option<SharedString>,
    reset_id: Option<SharedString>,
    choose_id: Option<SharedString>,
    disabled: bool,
    theme: Theme,
}

impl PathField {
    /// What Choose… runs.
    pub fn on_choose(mut self, f: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.choose = Some(Rc::new(f));
        self
    }

    /// Show the reset (the path is overridden), with what it runs and its
    /// tooltip.
    pub fn on_reset(
        mut self,
        tooltip: impl Into<SharedString>,
        f: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.reset = Some(Rc::new(f));
        self.reset_tooltip = Some(tooltip.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Name the reset and Choose… buttons `reset` and `choose` rather than
    /// `{id}-reset` and `{id}-choose` (a page keeping the selectors its
    /// tests already use).
    pub fn part_selectors(mut self, reset: impl Into<SharedString>, choose: impl Into<SharedString>) -> Self {
        self.reset_id = Some(reset.into());
        self.choose_id = Some(choose.into());
        self
    }
}

impl RenderOnce for PathField {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let theme = self.theme;
        let id = self.id;
        let part = |name: &str| SharedString::from(format!("{id}-{name}"));
        let value = match &self.path {
            Some(path) => div()
                .flex()
                .flex_1()
                .min_w_0()
                .child(crate::elements::middle_truncate::middle_truncate(path.clone())),
            None => div().flex_1().min_w_0().truncate().text_color(theme.error).child(self.missing),
        };
        let reset = self.reset.filter(|_| !self.disabled).map(|on_reset| {
            let tip = self.reset_tooltip.clone().unwrap_or_default();
            style::icon_button(self.reset_id.clone().unwrap_or_else(|| part("reset")), icons::ARROW_UTURN_LEFT, style::IconButtonSize::Small, false, &theme)
                .tooltip(tooltip(tip))
                .on_click(move |e, window, cx| on_reset(e, window, cx))
        });
        let field_id = part("field");
        let field_selector = field_id.clone();
        let mut frame = field(value, false, &theme).flex_1().min_w_0().when(reset.is_some(), |d| d.pr(px(4.0)));
        frame = frame.children(reset);
        let frame = frame
            .id(field_id)
            .debug_selector(move || field_selector.to_string())
            .when_some(self.path.clone(), |d, path| d.tooltip(tooltip(path)));
        let choose_id = self.choose_id.clone().unwrap_or_else(|| part("choose"));
        let choose = if self.disabled {
            style::disabled_button(choose_id, "Choose…", ButtonKind::Secondary, ButtonSize::Small, &theme)
        } else {
            let on_choose = self.choose;
            button(choose_id, "Choose…", ButtonKind::Secondary, ButtonSize::Small, false, &theme)
                .when_some(on_choose, |d, f| d.on_click(move |e, window, cx| f(e, window, cx)))
        };
        let selector = id.clone();
        div()
            .debug_selector(move || selector.to_string())
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(CONTROL_GAP))
            .w(px(PATH_W))
            .when(self.disabled, |d| d.opacity(0.4))
            .child(frame)
            .child(choose.whitespace_nowrap())
    }
}

/// A color field `id`: a [`SWATCH`] of `color` (an empty one, ringed, for a
/// value that isn't a color) inside the left of a [`COLOR_W`] field holding
/// `content` (the hex, an `Input`) in [`mono`], `focused` while that field
/// has the keyboard. A click on the swatch moves the keyboard to `focus`
/// (the hex's field): there is no color wheel.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn color_field(
    id: impl Into<SharedString>,
    color: Option<Hsla>,
    content: impl IntoElement,
    focus: &FocusHandle,
    focused: bool,
    invalid: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let to_field = focus.clone();
    let swatch_id = SharedString::from(format!("{id}-swatch"));
    let swatch_selector = swatch_id.clone();
    let swatch = div()
        .id(swatch_id)
        .debug_selector(move || swatch_selector.to_string())
        .flex_none()
        .size(px(SWATCH))
        .rounded(px(4.0))
        .border_1()
        .border_color(theme.ring)
        .when_some(color, |d, c| d.bg(c))
        .cursor_pointer()
        .on_click(move |_, window, cx| window.focus(&to_field, cx));
    let content = mono(div().flex_1().min_w_0().child(content));
    let inner = div().flex().flex_row().flex_1().min_w_0().items_center().gap(px(6.0)).child(swatch).child(content);
    let frame = if invalid {
        invalid_field(inner, focused, theme)
    } else {
        field(inner, focused, theme)
    };
    let selector = id.clone();
    frame.pl(px(6.0)).w(px(COLOR_W)).id(id).debug_selector(move || selector.to_string())
}

/// The Settings switch `id`: a 32 × 18 track with a 14pt `text_on_color`
/// knob 2pt in (with the raised drops, so it reads on Light's pale track),
/// left on `background_hover` (hovering `background_active` with its row,
/// `hover_group`) inside a 1px
/// `button_icon` edge that reads at rest, right on `check_fill`.
/// `focused`, the ring goes round the track. Its debug selector is
/// `{id}-on` or `{id}-off`. (The New task dialog and the Connect flow keep
/// [`switch`], the Figma component's 36 × 22.)
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn settings_switch(
    id: impl Into<SharedString>,
    on: bool,
    focused: bool,
    hover_group: Option<SharedString>,
    theme: &Theme,
) -> Div {
    const INSET: f32 = (SWITCH_H - SWITCH_KNOB) / 2.0;
    let id: SharedString = id.into();
    let selector = format!("{id}-{}", if on { "on" } else { "off" });
    let knob = format!("{id}-knob");
    // Off, one step past the Default control fill (`background_hover`,
    // hovering `background_active`): on Light's `background` the white
    // knob vanished, so the switch read as an empty pill.
    let (off_fill, hover, edge, on_fill) =
        (theme.background_hover, theme.background_active, theme.button_icon, theme.check_fill);
    let (knob_fill, knob_drops) = (theme.text_on_color, raised_drops(theme));
    // The track is the off track under an on fill that fades in over it, so
    // the off track's hover and edge show through the crossfade; resting on,
    // the off track isn't drawn at all, as before.
    let track = div().absolute().top_0().left_0().size_full().rounded_full().with_spring(
        SharedString::from(format!("{id}-motion")),
        switch_motion(on),
        move |d, v: f32| {
            let v = v.clamp(0.0, 1.0);
            let off_shows = v < 1.0;
            d.when(off_shows, |d| d.bg(off_fill))
                .when_some(hover_group.filter(|_| off_shows), |d, group| d.group_hover(group, move |s| s.bg(hover)))
                // Off, the track's edge is what reads at rest: `button_icon`
                // (the Default button's icon gray) is the faintest role at
                // 3:1 or more against the canvas in both themes (the
                // dividers and the hover fill reach 1.9 at most). Laid over
                // the track, so the knob doesn't move.
                .when(off_shows, |d| {
                    d.child(
                        div().absolute().top_0().left_0().size_full().rounded_full().border_1().border_color(edge),
                    )
                })
                .when(v > 0.0, |d| {
                    d.child(div().absolute().top_0().left_0().size_full().rounded_full().bg(on_fill.opacity(v)))
                })
                .child(
                    div()
                        .debug_selector(move || knob.clone())
                        .absolute()
                        .top(px(INSET))
                        .left(px(switch_knob_left(v, SWITCH_W, SWITCH_KNOB, INSET)))
                        .size(px(SWITCH_KNOB))
                        .rounded_full()
                        .bg(knob_fill)
                        // The raised drops lift the white knob off a pale
                        // track (Light's off `background` is barely a tint).
                        .shadow(knob_drops),
                )
        },
    );
    div()
        .debug_selector(move || selector)
        .relative()
        .flex_none()
        .w(px(SWITCH_W))
        .h(px(SWITCH_H))
        .child(track)
        .when(focused, |d| d.children(style::focus_bands(SWITCH_H / 2.0, theme)))
}

/// A row whose whole area toggles a switch: `content` (a setting row with a
/// [`settings_switch`] for its control, `hover_group` the switch's), taking
/// the keyboard at `focus`; a click or Space runs `on_toggle`. `id` is also
/// its hover group.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn toggle_row(
    id: impl Into<SharedString>,
    focus: &FocusHandle,
    disabled: bool,
    content: impl IntoElement,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let on_toggle = Rc::new(on_toggle);
    let on_key = on_toggle.clone();
    div()
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .group(id)
        .w_full()
        .child(content)
        .when(!disabled, |d| {
            d.track_focus(focus)
                .cursor_pointer()
                .on_click(move |_, window, cx| on_toggle(window, cx))
                .on_key_down(move |e: &KeyDownEvent, window, cx| {
                    if e.keystroke.key == "space" {
                        cx.stop_propagation();
                        on_key(window, cx);
                    }
                })
        })
}

/// A key-chord keycap `id`: the Button's hotkey shape at [`KEYCAP_H`], at
/// least [`KEYCAP_MIN_W`] wide, `chord` (`⌘⇧P`) in X-Small Medium,
/// `muted`; "None" for no chord. `recording`, it reads "Press keys" and
/// wears the focus ring (Esc cancels, in the owner). Several sit
/// [`STEPPER_GAP`] apart in [`keycaps`], with no "or" between.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn keycap(id: impl Into<SharedString>, chord: Option<&str>, recording: bool, theme: &Theme) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let label = if recording {
        div().child("Press keys").into_any_element()
    } else {
        match chord {
            Some(chord) => style::keycap_label(style::split_chord(chord), theme)
                .type_style(Type::XSmallMedium)
                .text_color(theme.muted)
                .into_any_element(),
            None => div().child("None").into_any_element(),
        }
    };
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(KEYCAP_H))
        .min_w(px(KEYCAP_MIN_W))
        .px(px(8.0))
        .rounded(px(4.0))
        .bg(theme.keycap)
        .shadow(vec![gpui::BoxShadow::new(px(0.0), px(1.0), theme.button_keycap_edge)])
        .type_style(Type::XSmallMedium)
        .text_color(theme.muted)
        .whitespace_nowrap()
        .cursor_pointer()
        .child(label)
        .when(recording, |d| d.children(style::focus_bands(4.0, theme)))
}

/// A row of [`keycap`]s, [`STEPPER_GAP`] apart.
#[cfg_attr(not(feature = "visual-check"), allow(dead_code))]
pub fn keycaps() -> Div {
    div().flex().flex_row().flex_none().items_center().gap(px(STEPPER_GAP))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_stops_at_the_ends() {
        let r = 30..=100;
        assert_eq!((slider_step(85, 1, &r), slider_step(85, -1, &r)), (86, 84));
        assert_eq!((slider_step(85, 10, &r), slider_step(35, -10, &r)), (95, 30));
        assert_eq!((slider_step(100, 1, &r), slider_step(30, -1, &r)), (100, 30));
        assert_eq!(slider_step(i32::MAX, 1, &r), 100, "no overflow");
    }

    #[test]
    fn the_thumb_sits_by_fraction_and_a_position_maps_back() {
        let r = 0..=50;
        assert_eq!((slider_fraction(0, &r), slider_fraction(25, &r), slider_fraction(50, &r)), (0.0, 0.5, 1.0));
        assert_eq!(slider_fraction(80, &r), 1.0);
        assert_eq!(slider_fraction(3, &(5..=5)), 0.0, "an empty range");
        // A 200pt track from x 100: its ends, its middle, a pointer past it.
        assert_eq!(slider_value_at(100.0, 100.0, 300.0, &r), 0);
        assert_eq!(slider_value_at(200.0, 100.0, 300.0, &r), 25);
        assert_eq!(slider_value_at(203.0, 100.0, 300.0, &r), 26, "to the nearest step");
        assert_eq!((slider_value_at(20.0, 100.0, 300.0, &r), slider_value_at(900.0, 100.0, 300.0, &r)), (0, 50));
        let o = 30..=100;
        assert_eq!(slider_value_at(200.0, 100.0, 300.0, &o), 65);
        for v in o.clone() {
            let x = 100.0 + slider_fraction(v, &o) * 200.0;
            assert_eq!(slider_value_at(x, 100.0, 300.0, &o), v, "round trip at {v}");
        }
    }

    /// An off switch has to read as a control at rest: its track's edge is
    /// at least 3:1 against the canvas (WCAG's non-text contrast) in both
    /// themes.
    #[test]
    fn an_off_switchs_edge_reads_at_3_to_1_in_both_themes() {
        use shelbi_app::theme::ThemePreference;
        for (pref, appearance) in [
            (ThemePreference::Dark, gpui::WindowAppearance::Dark),
            (ThemePreference::Light, gpui::WindowAppearance::Light),
        ] {
            let theme = Theme::resolve(pref, appearance);
            let ratio = crate::theme::diff::contrast(theme.button_icon, theme.canvas.opacity(0.0), theme.canvas);
            assert!(ratio >= 3.0, "{pref:?}: {ratio:.2}");
        }
    }

    /// The Instructions box read as a block of focus-ring blue: a dark,
    /// full-contrast, translucent window's canvas is the well's own black,
    /// so the `textbox` tint over it is fully clear, and a frame that drew
    /// its edge as a fill under the well showed that fill through it. The
    /// frame draws a 1px border there, and focus never fills it.
    #[test]
    fn a_textarea_frame_draws_a_border_where_the_well_is_clear() {
        use gpui::Styled;
        use shelbi_app::theme::ThemePreference;
        let dark = Theme::resolve_with(ThemePreference::Dark, 100, gpui::WindowAppearance::Dark);
        let glass = dark.with_opacity(0.8);
        assert_eq!(glass.textbox.a, 0.0, "the well is clear on this glass");
        for (focused, edge) in [(false, glass.input_border), (true, glass.focus_ring)] {
            let mut frame = textarea_frame(div(), focused, &glass);
            let style = frame.style();
            assert_eq!(style.background, None, "no fill behind a clear well (focused: {focused})");
            assert_eq!(style.border_widths.left, Some(px(1.0).into()));
            assert_eq!(style.border_color, Some(edge));
        }
        // Opaque, the edge is the box's fill, 1px of it around the well.
        let mut frame = textarea_frame(div(), true, &dark);
        assert_eq!(frame.style().background, Some(dark.focus_ring.into()));
    }
}

/// The switches' motion, drawn in a window: a first paint at rest, a
/// toggle that starts where the knob was and lands at the other end, a
/// reversal mid-way, and Reduce Motion.
#[cfg(test)]
mod switch_motion_tests {
    use super::*;
    use gpui::{point, size, Entity, TestAppContext, VisualTestContext};
    use std::time::{Duration, Instant};

    /// The Settings switch (`set`) and the Figma one (`fig`), side by side.
    struct Switches {
        on: bool,
        theme: Theme,
    }

    impl Render for Switches {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .child(settings_switch("set", self.on, false, Some("set".into()), &self.theme))
                .child(switch("fig", self.on, &self.theme))
        }
    }

    struct Harness {
        view: Entity<Switches>,
        cx: VisualTestContext,
    }

    /// Where a resting knob's left edge sits, from its track's left.
    const SET_OFF: f32 = 2.0;
    const SET_ON: f32 = SWITCH_W - SWITCH_KNOB - 2.0;
    const FIG_OFF: f32 = 2.0;
    const FIG_ON: f32 = 36.0 - 18.0 - 2.0;

    impl Harness {
        fn open(cx: &mut TestAppContext, on: bool, reduce_motion: bool) -> Harness {
            use shelbi_app::theme::ThemePreference;
            let theme = Theme::resolve(ThemePreference::Dark, gpui::WindowAppearance::Dark);
            let bounds = gpui::Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(60.0)));
            let window = cx.update(|cx| {
                cx.set_reduce_motion(reduce_motion);
                cx.open_window(
                    gpui::WindowOptions {
                        window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| Switches { on, theme }),
                )
                .unwrap()
            });
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let view = window.root(&mut cx).unwrap();
            let mut h = Harness { view, cx };
            h.draw();
            h
        }

        fn draw(&mut self) {
            self.cx.update(|window, cx| window.draw(cx).clear(cx));
            self.cx.run_until_parked();
        }

        fn set(&mut self, on: bool) {
            self.view.update(&mut self.cx, |v, cx| {
                v.on = on;
                cx.notify();
            });
            self.draw();
        }

        /// Each knob's left edge from its track's left: (Settings, Figma).
        fn knobs(&mut self) -> (f32, f32) {
            let on = self.view.read_with(&self.cx, |v, _| v.on);
            let (set_sel, fig_sel) = if on { ("set-on", "switch-on") } else { ("set-off", "switch-off") };
            let set_track = self.cx.debug_bounds(set_sel).expect("settings switch");
            let fig_track = self.cx.debug_bounds(fig_sel).expect("figma switch");
            let set = self.cx.debug_bounds("set-knob").expect("settings knob");
            let fig = self.cx.debug_bounds("fig-knob").expect("figma knob");
            (f32::from(set.origin.x - set_track.origin.x), f32::from(fig.origin.x - fig_track.origin.x))
        }

        /// Draw until the springs settle (they run on the real clock).
        fn settle(&mut self) {
            let until = Instant::now() + Duration::from_millis(400);
            while Instant::now() < until {
                std::thread::sleep(Duration::from_millis(16));
                self.draw();
            }
        }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.05
    }

    #[gpui::test]
    fn a_switch_first_draws_at_rest_on_either_end(cx: &mut TestAppContext) {
        let (set, fig) = Harness::open(cx, true, false).knobs();
        assert!(near(set, SET_ON) && near(fig, FIG_ON), "on at once, no slide in: {set} {fig}");
    }

    #[gpui::test]
    fn a_toggle_slides_the_knob_from_where_it_was_to_the_other_end(cx: &mut TestAppContext) {
        let mut h = Harness::open(cx, false, false);
        let (set, fig) = h.knobs();
        assert!(near(set, SET_OFF) && near(fig, FIG_OFF), "rests off: {set} {fig}");
        h.set(true);
        let (set, fig) = h.knobs();
        assert!(set < (SET_OFF + SET_ON) / 2.0 && fig < (FIG_OFF + FIG_ON) / 2.0, "starts at the off end: {set} {fig}");
        h.settle();
        let (set, fig) = h.knobs();
        assert!(near(set, SET_ON) && near(fig, FIG_ON), "lands on: {set} {fig}");
        h.set(false);
        h.settle();
        let (set, fig) = h.knobs();
        assert!(near(set, SET_OFF) && near(fig, FIG_OFF), "and back off: {set} {fig}");
    }

    #[gpui::test]
    fn a_toggle_mid_slide_reverses_from_where_the_knob_is(cx: &mut TestAppContext) {
        let mut h = Harness::open(cx, false, false);
        h.set(true);
        // Draw until the knob is under way, a few points in.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut set = h.knobs().0;
        while set < SET_OFF + 3.0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            h.draw();
            set = h.knobs().0;
        }
        assert!(set > SET_OFF + 0.5 && set < SET_ON - 0.5, "mid-slide: {set}");
        // Toggled back: no snap to either end.
        h.set(false);
        let back = h.knobs().0;
        assert!(back > SET_OFF + 0.2 && back < SET_ON - 0.2, "reverses from the middle: {set} -> {back}");
        h.settle();
        let (set, fig) = h.knobs();
        assert!(near(set, SET_OFF) && near(fig, FIG_OFF), "ends at the final value, off: {set} {fig}");
    }

    #[gpui::test]
    fn reduce_motion_changes_a_switch_at_once(cx: &mut TestAppContext) {
        let mut h = Harness::open(cx, false, true);
        h.set(true);
        let (set, fig) = h.knobs();
        assert!(near(set, SET_ON) && near(fig, FIG_ON), "no slide: {set} {fig}");
    }

    #[test]
    fn a_knob_rests_inset_from_either_end() {
        assert_eq!(switch_knob_left(0.0, SWITCH_W, SWITCH_KNOB, 2.0), SET_OFF);
        assert_eq!(switch_knob_left(1.0, SWITCH_W, SWITCH_KNOB, 2.0), SET_ON);
        assert_eq!(switch_knob_left(0.5, 36.0, 18.0, 2.0), (FIG_OFF + FIG_ON) / 2.0);
    }
}
