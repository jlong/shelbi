//! The window's minimize, maximize and close buttons on Windows.
//!
//! Every window opens with a transparent title bar, which on Windows takes
//! the system's caption buttons away with the caption, so the app draws its
//! own over the top row's right end. macOS keeps its native traffic lights
//! and Linux draws none: there [`over`] returns the window's content as it
//! is.
//!
//! The buttons only mark themselves ([`WindowControlArea`]): gpui answers
//! the system's hit test with them (`HTMINBUTTON`, `HTMAXBUTTON`,
//! `HTCLOSE`), and minimizes, maximizes, restores or closes the window on
//! the release. So Windows 11 shows its Snap Layouts over the maximize
//! button, and the close button asks to close as Alt+F4 does. They have no
//! click listeners of their own, which would do it all twice.
//!
//! They are drawn at the window's root, over its content and any dialog's
//! scrim, so a window always has them whatever it shows. They block the
//! pointer from what is under them, since gpui takes the first marked area
//! the pointer is over and a listener underneath that stops a press would
//! stop the button's. The rows they sit on keep
//! [`WINDOW_CONTROLS_W`](crate::views::sidebar::WINDOW_CONTROLS_W) clear at
//! their right end, and show through them.

use gpui::{
    canvas, div, font, point, prelude::*, px, AnyElement, Div, HitboxBehavior, Hsla, SharedString, Stateful,
    TextAlign, TextRun, Window, WindowControlArea,
};

use super::window_drag;
use crate::theme::Theme;
use crate::views::sidebar::TITLEBAR_H;

/// A button's width, as Windows draws its own.
pub const BUTTON_W: f32 = 46.0;
/// A button's height: the top row's.
pub const BUTTON_H: f32 = TITLEBAR_H;
/// The glyphs' size, as Windows draws its own.
const GLYPH: f32 = 10.0;
/// Windows' own caption glyphs (Windows 10 and 11 both have it), hinted for
/// this size so the thin lines stay sharp at any display scale.
const GLYPH_FONT: &str = "Segoe MDL2 Assets";
/// How much of a glyph's color an inactive window's keeps.
const INACTIVE: f32 = 0.5;
/// The height of the strip along a small window's top that moves it
/// ([`Buttons::Close`]): what every one of them pads its content by at least.
const STRIP_H: f32 = 32.0;

/// The band along a resizable window's top edge where a press resizes it:
/// the system's frame, 8pt, and the pixel gpui counts after it.
const RESIZE_H: f32 = 9.0;

/// Windows' close red, under the pointer and pressed.
const CLOSE_HOVER: u32 = 0xc42b1cff;
const CLOSE_PRESSED: u32 = 0xc42b1ce6;

/// Which buttons a window has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Buttons {
    /// Minimize, maximize or restore, and close. The window's top row moves
    /// it ([`window_drag`]).
    All,
    /// Close alone: a small window of one size that doesn't minimize
    /// (`about::options`, not resizable). It has no top row, so a strip
    /// along its top moves it.
    Close,
}

/// One button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Button {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Button {
    fn id(self) -> &'static str {
        match self {
            Button::Minimize => "window-minimize",
            // One button, whichever it draws.
            Button::Maximize | Button::Restore => "window-maximize",
            Button::Close => "window-close",
        }
    }

    fn area(self) -> WindowControlArea {
        match self {
            Button::Minimize => WindowControlArea::Min,
            Button::Maximize | Button::Restore => WindowControlArea::Max,
            Button::Close => WindowControlArea::Close,
        }
    }

    /// Its character in [`GLYPH_FONT`].
    fn glyph(self) -> &'static str {
        match self {
            Button::Minimize => "\u{e921}",
            Button::Maximize => "\u{e922}",
            Button::Restore => "\u{e923}",
            Button::Close => "\u{e8bb}",
        }
    }
}

/// The buttons of a window, left to right.
fn list(buttons: Buttons, maximized: bool) -> Vec<Button> {
    let zoom = if maximized { Button::Restore } else { Button::Maximize };
    match buttons {
        Buttons::All => vec![Button::Minimize, zoom, Button::Close],
        Buttons::Close => vec![Button::Close],
    }
}

/// A window's whole `content` with its buttons over the top right corner.
/// Off Windows, `content` alone.
pub fn over(content: impl IntoElement, buttons: Buttons, theme: &Theme, window: &Window) -> AnyElement {
    if !cfg!(windows) {
        return content.into_any_element();
    }
    // Under the content, so a dialog over the window covers it.
    let strip = (buttons == Buttons::Close).then(|| {
        window_drag::region("window-drag-strip")
            .debug_selector(|| "window-drag-strip".into())
            .absolute()
            .top_0()
            .left_0()
            .right(px(BUTTON_W))
            .h(px(STRIP_H))
    });
    div()
        .relative()
        .size_full()
        .children(strip)
        .child(content)
        .child(render(buttons, theme, window))
        .children((buttons == Buttons::All && !window.is_maximized() && !window.is_fullscreen()).then(resize_band))
        .into_any_element()
}

/// Keeps a press that resizes the window from its top edge off whatever is
/// drawn there. gpui hands the app that press too but never its release,
/// which the system's resize takes, so a tab under it would be left in a drag
/// nobody started. The other edges are outside the content.
fn resize_band() -> Div {
    div()
        .debug_selector(|| "window-resize-band".into())
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(RESIZE_H))
        .occlude()
}

fn render(buttons: Buttons, theme: &Theme, window: &Window) -> Div {
    let ink = if window.is_window_active() { theme.icon } else { theme.icon.opacity(INACTIVE) };
    let inside = pointer_inside(window);
    div()
        .debug_selector(|| "window-controls".into())
        .absolute()
        .top_0()
        .right_0()
        .flex()
        .flex_row()
        .children(list(buttons, window.is_maximized()).into_iter().map(|b| button(b, ink, inside, theme)))
}

/// Whether the pointer is in the window. gpui still has it where it last was
/// after it leaves, which for these buttons is often right over them, and its
/// own flag for this also clears when the pointer only crosses from the
/// content onto a marked area. It redraws either way, so the system's answer
/// is asked for then.
fn pointer_inside(window: &Window) -> bool {
    #[cfg(all(windows, not(test)))]
    {
        crate::platform::os::pointer_over(window)
    }
    #[cfg(not(all(windows, not(test))))]
    {
        window.is_window_hovered()
    }
}

/// One button; `inside` is [`pointer_inside`].
fn button(button: Button, ink: Hsla, inside: bool, theme: &Theme) -> Stateful<Div> {
    let (hover, pressed, loud): (Hsla, Hsla, Hsla) = match button {
        Button::Close => (gpui::rgba(CLOSE_HOVER).into(), gpui::rgba(CLOSE_PRESSED).into(), gpui::white()),
        _ => (theme.background_hover, theme.background_active, theme.text_loud),
    };
    let el = div()
        .id(button.id())
        .debug_selector(move || button.id().into())
        .flex_none()
        .w(px(BUTTON_W))
        .h(px(BUTTON_H))
        .occlude()
        .when(inside, |d| d.hover(move |s| s.bg(hover)))
        .active(move |s| s.bg(pressed))
        .child(glyph(button, ink, if inside { loud } else { ink }));
    mark(el, button.area())
}

/// A button's glyph, centered in it: `loud` under the pointer, else `ink`.
/// Painted here rather than as the button's text: gpui fixes a text's color
/// at layout, where the hover can be a frame behind the fill's, which would
/// leave a white glyph on no red.
fn glyph(button: Button, ink: Hsla, loud: Hsla) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            let text = SharedString::from(button.glyph());
            let run = TextRun {
                len: text.len(),
                font: font(GLYPH_FONT),
                color: if hitbox.is_hovered(window) { loud } else { ink },
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let line = window.text_system().shape_line(text, px(GLYPH), &[run], None);
            let at = bounds.center() - point(line.width / 2.0, px(GLYPH / 2.0));
            line.paint(at, px(GLYPH), TextAlign::Left, None, window, cx).ok();
        },
    )
    .size_full()
}

/// Mark `el` as `area` for the system's hit test.
pub(super) fn mark(el: Stateful<Div>, area: WindowControlArea) -> Stateful<Div> {
    let el = el.window_control_area(area);
    #[cfg(test)]
    let el = el.child(test_log::probe(area));
    el
}

/// Where the marked areas painted, for tests: gpui's test window keeps its
/// own list to itself.
#[cfg(test)]
pub mod test_log {
    use std::cell::RefCell;

    use gpui::{canvas, prelude::*, Bounds, Pixels, VisualTestContext, WindowControlArea};

    thread_local! {
        static AREAS: RefCell<Vec<(WindowControlArea, Bounds<Pixels>)>> = const { RefCell::new(Vec::new()) };
        /// The spots that move the window ([`super::window_drag::region`]),
        /// on every system: only Windows marks them as areas.
        static REGIONS: RefCell<Vec<Bounds<Pixels>>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn probe(area: WindowControlArea) -> impl IntoElement {
        shown_probe(move |shown| AREAS.with_borrow_mut(|a| a.push((area, shown))))
    }

    pub(in crate::elements) fn region_probe() -> impl IntoElement {
        shown_probe(|shown| REGIONS.with_borrow_mut(|r| r.push(shown)))
    }

    /// Hands `log` where its parent painted, if any of it shows.
    fn shown_probe(log: impl Fn(Bounds<Pixels>) + 'static) -> impl IntoElement {
        canvas(
            // What gpui hit-tests: the part inside the clip.
            move |bounds, window, _| {
                let shown = bounds.intersect(&window.content_mask().bounds);
                if shown.size.width > gpui::px(0.0) && shown.size.height > gpui::px(0.0) {
                    log(shown)
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Draw the window once, and the areas it marked.
    pub fn areas(cx: &mut VisualTestContext) -> Vec<(WindowControlArea, Bounds<Pixels>)> {
        cx.update(|window, cx| {
            window.refresh();
            AREAS.with_borrow_mut(Vec::clear);
            REGIONS.with_borrow_mut(Vec::clear);
            window.draw(cx).clear(cx);
        });
        AREAS.with_borrow_mut(std::mem::take)
    }

    /// Nothing in `selectors` (a window's buttons and tabs) is under the
    /// window's own buttons or a spot that moves the window, either of which
    /// would take its presses; and, on Windows, the window has both. The
    /// spots are checked on every system, so an overlap doesn't wait for a
    /// Windows run to show.
    pub fn assert_clear(cx: &mut VisualTestContext, selectors: &[&'static str]) {
        let areas = areas(cx);
        let regions = REGIONS.with_borrow_mut(std::mem::take);
        if cfg!(windows) {
            assert!(areas.iter().any(|(a, _)| *a == WindowControlArea::Close), "a close button");
            assert!(areas.iter().any(|(a, _)| *a == WindowControlArea::Drag), "a spot to move it by");
        } else {
            assert_eq!(areas, []);
        }
        // Nor do the marked areas cover each other.
        for (i, (a, ab)) in areas.iter().enumerate() {
            for (b, bb) in &areas[i + 1..] {
                assert!(!overlap(ab, bb), "{a:?} {ab:?} over {b:?} {bb:?}");
            }
        }
        for (i, a) in regions.iter().enumerate() {
            for b in &regions[i + 1..] {
                assert!(!overlap(a, b), "a spot that moves the window {a:?} over another {b:?}");
            }
        }
        for selector in selectors {
            let own = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"));
            for (area, at) in &areas {
                assert!(!overlap(&own, at), "{selector} {own:?} under {area:?} {at:?}");
            }
            for at in &regions {
                assert!(!overlap(&own, at), "{selector} {own:?} under a spot that moves the window {at:?}");
            }
        }
    }

    /// Whether `a` and `b` share more than an edge.
    fn overlap(a: &Bounds<Pixels>, b: &Bounds<Pixels>) -> bool {
        let shared = a.intersect(b);
        shared.size.width > gpui::px(0.0) && shared.size.height > gpui::px(0.0)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, size, Bounds, Context, Pixels, TestAppContext, VisualTestContext};

    use super::*;
    use crate::views::sidebar::WINDOW_CONTROLS_W;

    struct Root(Buttons);

    impl Render for Root {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = *cx.global::<Theme>();
            let content = div().debug_selector(|| "content".into()).size_full();
            over(content, self.0, &theme, window)
        }
    }

    fn open(buttons: Buttons, cx: &mut TestAppContext) -> VisualTestContext {
        crate::views::about::tests::init(cx);
        let window = cx.add_window(|_, _| Root(buttons));
        VisualTestContext::from_window(window.into(), cx)
    }

    /// `n`th button from the right edge of a window `w` wide.
    fn slot(w: Pixels, n: f32) -> Bounds<Pixels> {
        Bounds::new(point(w - px(BUTTON_W * n), px(0.0)), size(px(BUTTON_W), px(BUTTON_H)))
    }

    #[test]
    fn the_rows_reserve_the_buttons_width_on_windows_alone() {
        let want = if cfg!(windows) { 3.0 * BUTTON_W } else { 0.0 };
        assert_eq!(WINDOW_CONTROLS_W, want);
    }

    #[test]
    fn a_maximized_windows_button_restores_it() {
        assert_eq!(list(Buttons::All, false), [Button::Minimize, Button::Maximize, Button::Close]);
        assert_eq!(list(Buttons::All, true), [Button::Minimize, Button::Restore, Button::Close]);
        assert_eq!(list(Buttons::Close, false), [Button::Close]);
        assert_eq!(Button::Maximize.area(), Button::Restore.area());
        assert_ne!(Button::Maximize.glyph(), Button::Restore.glyph());
    }

    #[gpui::test]
    fn the_buttons_are_the_systems_to_hit_at_the_top_right(cx: &mut TestAppContext) {
        let mut cx = open(Buttons::All, cx);
        let areas = test_log::areas(&mut cx);
        let view = cx.update(|window, _| window.viewport_size());
        assert_eq!(cx.debug_bounds("content").unwrap().size, view, "the content fills the window");
        if cfg!(windows) {
            assert_eq!(
                areas,
                [
                    (WindowControlArea::Min, slot(view.width, 3.0)),
                    (WindowControlArea::Max, slot(view.width, 2.0)),
                    (WindowControlArea::Close, slot(view.width, 1.0)),
                ]
            );
        } else {
            assert_eq!(areas, []);
            assert!(cx.debug_bounds("window-controls").is_none());
        }
    }

    #[gpui::test]
    fn a_small_window_has_close_alone_and_a_strip_that_moves_it(cx: &mut TestAppContext) {
        let mut cx = open(Buttons::Close, cx);
        let areas = test_log::areas(&mut cx);
        let w = cx.update(|window, _| window.viewport_size().width);
        if cfg!(windows) {
            let strip = Bounds::new(point(px(0.0), px(0.0)), size(w - px(BUTTON_W), px(STRIP_H)));
            assert_eq!(areas, [(WindowControlArea::Drag, strip), (WindowControlArea::Close, slot(w, 1.0))]);
        } else {
            assert_eq!(areas, []);
            assert!(cx.debug_bounds("window-drag-strip").is_none());
        }
    }
}
