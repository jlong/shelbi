//! A breathing disc the system animates (`desktop-working-cpu`): a small
//! CoreAnimation layer over the window's Metal layer, its opacity following
//! the project pulse. The window server moves it on; the app draws nothing
//! while it does.
//!
//! `crate::elements::breathing` decides when a disc may be one, and puts it
//! back to being drawn by gpui when it may not. Only macOS has it: elsewhere
//! [`show`] says no and the disc stays gpui's.

use std::time::Duration;

use gpui::{Hsla, Pixels, Point, Window};

/// A disc in the window, breathing.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // read by the macOS code only
pub struct Disc {
    /// Its middle, from the window's top left.
    pub center: Point<Pixels>,
    pub radius: Pixels,
    /// Its color at the breath's peak.
    pub color: Hsla,
}

/// A breath: where it is now, and how it goes on.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // read by the macOS code only
pub struct Breath<'a> {
    /// How long one takes.
    pub period: Duration,
    /// How far into one the disc is now.
    pub into: Duration,
    /// Its opacity at even steps from a breath's start to its end.
    pub alphas: &'a [f32],
    /// The most often it is drawn anew, a second.
    pub fps: f32,
}

#[cfg(target_os = "macos")]
pub use imp::{show, BreathLayer};

#[cfg(not(target_os = "macos"))]
pub use other::{show, BreathLayer};

#[cfg(not(target_os = "macos"))]
mod other {
    use super::*;

    /// Never made here: only macOS animates a disc for the app.
    pub enum BreathLayer {}

    pub fn show(_: &Window, _: &Disc, _: &Breath) -> Option<BreathLayer> {
        None
    }

    impl BreathLayer {
        pub fn set_fps(&self, _: f32) {
            match *self {}
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    use objc2::encode::{Encode, Encoding};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::{ns_string, NSArray, NSNumber, NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::*;

    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" {
        fn CACurrentMediaTime() -> f64;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorCreateSRGB(red: f64, green: f64, blue: f64, alpha: f64) -> *const c_void;
        fn CGColorRelease(color: *const c_void);
    }

    /// A `CGColorRef`, as `setBackgroundColor:` takes it.
    #[repr(transparent)]
    struct ColorRef(*const c_void);

    // SAFETY: a `CGColorRef` is a pointer to the opaque struct `CGColor`.
    unsafe impl Encode for ColorRef {
        const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
    }

    /// `CAFrameRateRange`.
    #[repr(C)]
    struct FrameRates {
        minimum: f32,
        maximum: f32,
        preferred: f32,
    }

    // SAFETY: the C struct's fields, in its order.
    unsafe impl Encode for FrameRates {
        const ENCODING: Encoding =
            Encoding::Struct("CAFrameRateRange", &[f32::ENCODING, f32::ENCODING, f32::ENCODING]);
    }

    const KEY: &str = "breath";

    /// The layer: it leaves the window when this is dropped.
    pub struct BreathLayer {
        layer: Retained<AnyObject>,
    }

    impl Drop for BreathLayer {
        fn drop(&mut self) {
            // SAFETY: a plain CALayer call, on the main thread (windows and
            // their state live there).
            at_once(|| unsafe {
                let _: () = msg_send![&*self.layer, removeFromSuperlayer];
            });
        }
    }

    /// Run `change` with none of CoreAnimation's own fades, and show it now.
    fn at_once(change: impl FnOnce()) {
        // SAFETY: CATransaction's class methods, balanced.
        unsafe {
            let _: () = msg_send![class!(CATransaction), begin];
            let _: () = msg_send![class!(CATransaction), setDisableActions: Bool::YES];
            change();
            let _: () = msg_send![class!(CATransaction), commit];
        }
    }

    /// The window's content view. `None` with no such view (a test window).
    fn content_view(window: &Window) -> Option<*mut AnyObject> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        match handle.as_raw() {
            RawWindowHandle::AppKit(appkit) => Some(appkit.ns_view.as_ptr().cast()),
            _ => None,
        }
    }

    /// Breathe `disc` over `window` until the layer is dropped. `None` when
    /// the window can't have one.
    pub fn show(window: &Window, disc: &Disc, breath: &Breath) -> Option<BreathLayer> {
        let view = content_view(window)?;
        // SAFETY: AppKit and CoreAnimation calls with the documented types, on
        // the main thread (a gpui window is only reached there). The color made
        // here is released here.
        unsafe {
            let root: *mut AnyObject = msg_send![view, layer];
            if root.is_null() {
                return None;
            }
            let bounds: NSRect = msg_send![root, bounds];
            let flipped: Bool = msg_send![root, isGeometryFlipped];
            let radius = f64::from(disc.radius.as_f32());
            let x = f64::from(disc.center.x.as_f32());
            let y = f64::from(disc.center.y.as_f32());
            let y = if flipped.as_bool() { y } else { bounds.size.height - y };

            let layer: Retained<AnyObject> = msg_send![class!(CALayer), layer];
            let side = NSSize::new(radius * 2.0, radius * 2.0);
            let _: () = msg_send![&*layer, setBounds: NSRect::new(NSPoint::new(0.0, 0.0), side)];
            let _: () = msg_send![&*layer, setPosition: NSPoint::new(x, y)];
            let _: () = msg_send![&*layer, setCornerRadius: radius];
            // gpui's Metal layer names no color space, and macOS shows such
            // pixels as sRGB (compared side by side on a P3 display).
            let c = disc.color.to_rgb();
            let color = CGColorCreateSRGB(c.r.into(), c.g.into(), c.b.into(), c.a.into());
            let _: () = msg_send![&*layer, setBackgroundColor: ColorRef(color)];
            CGColorRelease(color);
            let scale: f64 = msg_send![root, contentsScale];
            let _: () = msg_send![&*layer, setContentsScale: scale];

            let animation: Retained<AnyObject> =
                msg_send![class!(CAKeyframeAnimation), animationWithKeyPath: ns_string!("opacity")];
            let values: Vec<_> = breath.alphas.iter().map(|a| NSNumber::new_f32(*a)).collect();
            let values = NSArray::from_retained_slice(&values);
            let _: () = msg_send![&*animation, setValues: &*values];
            let _: () = msg_send![&*animation, setDuration: breath.period.as_secs_f64()];
            let _: () = msg_send![&*animation, setRepeatCount: f32::INFINITY];
            let _: () = msg_send![&*animation, setBeginTime: CACurrentMediaTime() - breath.into.as_secs_f64()];
            let _: () = msg_send![&*animation, setRemovedOnCompletion: Bool::NO];
            pace(&animation, breath.fps);
            let shown = BreathLayer { layer };
            at_once(|| {
                let _: () = msg_send![&*shown.layer, addAnimation: &*animation, forKey: ns_string!(KEY)];
                let _: () = msg_send![root, addSublayer: &*shown.layer];
            });
            Some(shown)
        }
    }

    unsafe fn pace(animation: &AnyObject, fps: f32) {
        let rates = FrameRates { minimum: (fps / 2.0).max(1.0), maximum: fps, preferred: fps };
        // SAFETY: `CAAnimation.preferredFrameRateRange` (macOS 12, below the
        // app's floor).
        let _: () = unsafe { msg_send![animation, setPreferredFrameRateRange: rates] };
    }

    impl BreathLayer {
        /// Draw it at most `fps` times a second from now on.
        pub fn set_fps(&self, fps: f32) {
            // SAFETY: the layer's own animation, copied, as one that was
            // added can't be changed. The copy keeps its begin time, so the
            // breath goes on where it was.
            at_once(|| unsafe {
                let animation: Option<Retained<AnyObject>> = msg_send![&*self.layer, animationForKey: ns_string!(KEY)];
                let Some(animation) = animation else {
                    return;
                };
                let animation: Retained<AnyObject> = msg_send![&*animation, copy];
                pace(&animation, fps);
                let _: () = msg_send![&*self.layer, addAnimation: &*animation, forKey: ns_string!(KEY)];
            });
        }
    }
}
