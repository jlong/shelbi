//! A breathing disc the system animates (`desktop-working-cpu`): a small
//! CoreAnimation layer over the window's Metal layer, its opacity following
//! the project pulse. The window server moves it on; the app draws nothing
//! while it does. A picture behind the disc has a layer of its own, whose
//! opacity goes the other way.
//!
//! `crate::elements::breathing` decides when a disc may be one, and puts it
//! back to being drawn by gpui when it may not. Only macOS has it: elsewhere
//! [`show`] says no and the disc stays gpui's.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Bounds, Hsla, Pixels, Point, RenderImage, Window};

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

/// A picture behind the disc, as opaque as the disc is not.
#[derive(Clone, PartialEq)]
pub struct Picture {
    pub image: Arc<RenderImage>,
    /// Where it is in the window, on whole device pixels.
    pub bounds: Bounds<Pixels>,
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({:?} at {:?})", self.image.id, self.bounds)
    }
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

    pub fn show(_: &Window, _: &Disc, _: Option<&Picture>, _: &Breath) -> Option<BreathLayer> {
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
        static kCGColorSpaceSRGB: *const c_void;
        fn CGColorSpaceCreateWithName(name: *const c_void) -> *const c_void;
        fn CGColorSpaceRelease(space: *const c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *const c_void,
            info: u32,
        ) -> *mut c_void;
        fn CGBitmapContextCreateImage(context: *mut c_void) -> *mut AnyObject;
        fn CGContextRelease(context: *mut c_void);
        fn CGImageRelease(image: *mut AnyObject);
    }

    /// `kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little`: blue
    /// first, as gpui has it.
    const BGRA: u32 = 2 | 2 << 12;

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

    /// The picture's layer, if any, then the disc's over it: they leave the window when this
    /// is dropped.
    pub struct BreathLayer {
        layers: Vec<Retained<AnyObject>>,
    }

    impl Drop for BreathLayer {
        fn drop(&mut self) {
            // SAFETY: a plain CALayer call, on the main thread (windows and
            // their state live there).
            at_once(|| unsafe {
                for layer in &self.layers {
                    let _: () = msg_send![&**layer, removeFromSuperlayer];
                }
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

    /// Breathe `disc` over `window` until the layer is dropped, and `behind`
    /// against it. `None` when the window can't have one.
    pub fn show(window: &Window, disc: &Disc, behind: Option<&Picture>, breath: &Breath) -> Option<BreathLayer> {
        let view = content_view(window)?;
        // SAFETY: an AppKit call on the main thread (a gpui window is only
        // reached there), and the layer it gives, or null.
        unsafe {
            let root: *mut AnyObject = msg_send![view, layer];
            if root.is_null() { None } else { show_on(root, disc, behind, breath) }
        }
    }

    /// [`show`], on the layer `root`, which has to be one.
    unsafe fn show_on(
        root: *mut AnyObject,
        disc: &Disc,
        behind: Option<&Picture>,
        breath: &Breath,
    ) -> Option<BreathLayer> {
        // SAFETY: CoreAnimation calls with the documented types, on the main
        // thread. The color made here is released here.
        unsafe {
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

            // One start for both, so they keep in step.
            let begin = CACurrentMediaTime() - breath.into.as_secs_f64();
            // From the back to the front.
            let mut parts = vec![(layer, fade(breath, begin, |alpha| alpha))];
            if let Some(Picture { image, bounds: at }) = behind {
                let layer = picture_layer(image)?;
                let size = NSSize::new(at.size.width.as_f32().into(), at.size.height.as_f32().into());
                let (x, y) = (f64::from(at.center().x.as_f32()), f64::from(at.center().y.as_f32()));
                let y = if flipped.as_bool() { y } else { bounds.size.height - y };
                let _: () = msg_send![&*layer, setBounds: NSRect::new(NSPoint::new(0.0, 0.0), size)];
                let _: () = msg_send![&*layer, setPosition: NSPoint::new(x, y)];
                let _: () = msg_send![&*layer, setContentsScale: scale];
                parts.insert(0, (layer, fade(breath, begin, |alpha| 1.0 - alpha)));
            }
            at_once(|| {
                for (layer, animation) in &parts {
                    let _: () = msg_send![&**layer, addAnimation: &**animation, forKey: ns_string!(KEY)];
                    let _: () = msg_send![root, addSublayer: &**layer];
                }
            });
            Some(BreathLayer { layers: parts.into_iter().map(|(layer, _)| layer).collect() })
        }
    }

    /// The opacity of a layer that goes through `breath` as `of` its alphas,
    /// from `begin` on.
    unsafe fn fade(breath: &Breath, begin: f64, of: impl Fn(f32) -> f32) -> Retained<AnyObject> {
        let values: Vec<_> = breath.alphas.iter().map(|a| NSNumber::new_f32(of(*a))).collect();
        let values = NSArray::from_retained_slice(&values);
        // SAFETY: CoreAnimation calls with the documented types.
        unsafe {
            let animation: Retained<AnyObject> =
                msg_send![class!(CAKeyframeAnimation), animationWithKeyPath: ns_string!("opacity")];
            let _: () = msg_send![&*animation, setValues: &*values];
            let _: () = msg_send![&*animation, setDuration: breath.period.as_secs_f64()];
            let _: () = msg_send![&*animation, setRepeatCount: f32::INFINITY];
            let _: () = msg_send![&*animation, setBeginTime: begin];
            let _: () = msg_send![&*animation, setRemovedOnCompletion: Bool::NO];
            pace(&animation, breath.fps);
            animation
        }
    }

    /// A layer showing `image`, in sRGB as the disc's color is.
    fn picture_layer(image: &RenderImage) -> Option<Retained<AnyObject>> {
        let size = image.size(0);
        let (width, height) = (usize::try_from(size.width.0).ok()?, usize::try_from(size.height.0).ok()?);
        let mut pixels = image.as_bytes(0)?.to_vec();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let alpha = u16::from(pixel[3]);
            for color in &mut pixel[..3] {
                *color = ((u16::from(*color) * alpha + 127) / 255) as u8;
            }
        }
        if width == 0 || height == 0 || pixels.len() != width * height * 4 {
            return None;
        }
        // SAFETY: `pixels` is as big as the context is told, and outlives it;
        // the image has a copy of its own. All made here is released here (the
        // layer keeps the image).
        unsafe {
            let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            let context = CGBitmapContextCreate(pixels.as_mut_ptr().cast(), width, height, 8, width * 4, space, BGRA);
            CGColorSpaceRelease(space);
            if context.is_null() {
                return None;
            }
            let picture = CGBitmapContextCreateImage(context);
            CGContextRelease(context);
            if picture.is_null() {
                return None;
            }
            let layer: Retained<AnyObject> = msg_send![class!(CALayer), layer];
            let _: () = msg_send![&*layer, setContents: picture];
            CGImageRelease(picture);
            Some(layer)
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
            // SAFETY: each layer's own animation, copied, as one that was
            // added can't be changed. The copy keeps its begin time, so the
            // breath goes on where it was.
            at_once(|| unsafe {
                for layer in &self.layers {
                    let animation: Option<Retained<AnyObject>> = msg_send![&**layer, animationForKey: ns_string!(KEY)];
                    let Some(animation) = animation else {
                        continue;
                    };
                    let animation: Retained<AnyObject> = msg_send![&*animation, copy];
                    pace(&animation, fps);
                    let _: () = msg_send![&**layer, addAnimation: &*animation, forKey: ns_string!(KEY)];
                }
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use gpui::{point, px, size};
        use image::{Frame, Rgba, RgbaImage};

        use super::*;

        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGContextTranslateCTM(context: *mut c_void, x: f64, y: f64);
            fn CGContextScaleCTM(context: *mut c_void, x: f64, y: f64);
        }

        /// A `CGContextRef`, as `renderInContext:` takes it.
        #[repr(transparent)]
        struct ContextRef(*mut c_void);

        // SAFETY: a `CGContextRef` is a pointer to the opaque struct `CGContext`.
        unsafe impl Encode for ContextRef {
            const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("CGContext", &[]));
        }

        /// What `root`, 20pt on a side at 2x, looks like with its layers at
        /// full opacity: rows from the top, blue first.
        fn rendered(root: &AnyObject, flipped: bool) -> Vec<[u8; 4]> {
            let mut pixels = vec![0u8; 40 * 40 * 4];
            // SAFETY: the context draws into `pixels`, and is gone before it.
            unsafe {
                let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
                let context = CGBitmapContextCreate(pixels.as_mut_ptr().cast(), 40, 40, 8, 160, space, BGRA);
                CGColorSpaceRelease(space);
                if flipped {
                    // The view's part: a flipped layer draws down from the top.
                    CGContextTranslateCTM(context, 0.0, 40.0);
                    CGContextScaleCTM(context, 2.0, -2.0);
                } else {
                    CGContextScaleCTM(context, 2.0, 2.0);
                }
                let _: () = msg_send![root, renderInContext: ContextRef(context)];
                CGContextRelease(context);
            }
            pixels.as_chunks::<4>().0.to_vec()
        }

        /// The two fade against each other: opposite opacities at every step,
        /// from one start, over one period.
        #[test]
        fn a_picture_fades_in_as_the_disc_fades_out() {
            let image = Arc::new(RenderImage::new([Frame::new(RgbaImage::new(4, 4))]));
            let picture = Picture { image, bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(2.0), px(2.0))) };
            let disc = Disc { center: point(px(1.0), px(1.0)), radius: px(1.0), color: gpui::rgb(0xff0000).into() };
            let alphas = [1.0, 0.75, 0.0, 0.25, 1.0];
            let breath = Breath { period: Duration::from_secs(1), into: Duration::ZERO, alphas: &alphas, fps: 15.0 };
            // SAFETY: plain CALayer and CAAnimation calls on this test's own.
            let read = |layer: &AnyObject| unsafe {
                let fade: Retained<AnyObject> = msg_send![layer, animationForKey: ns_string!(KEY)];
                let values: Retained<NSArray<NSNumber>> = msg_send![&*fade, values];
                let (begin, takes): (f64, f64) = (msg_send![&*fade, beginTime], msg_send![&*fade, duration]);
                (values.iter().map(|v| v.as_f32()).collect::<Vec<_>>(), begin, takes)
            };
            let root: Retained<AnyObject> = unsafe { msg_send![class!(CALayer), layer] };
            let shown = unsafe { show_on(Retained::as_ptr(&root).cast_mut(), &disc, Some(&picture), &breath) }.unwrap();
            let check = || {
                let [behind, over] = &shown.layers[..] else { panic!("a layer for each") };
                let (behind, over) = (read(behind), read(over));
                assert_eq!(over.0, alphas);
                assert_eq!(behind.0, alphas.map(|a| 1.0 - a));
                assert_eq!((behind.1, behind.2), (over.1, over.2));
            };
            check();
            shown.set_fps(10.0);
            check();
        }

        /// The picture is upright, pixel for pixel, where it was asked for and
        /// in its own colors, with the disc over it.
        #[test]
        fn a_picture_is_drawn_as_it_is_under_the_disc() {
            // Another color in each pixel, a see-through one in each corner.
            let image = RgbaImage::from_fn(20, 20, |x, y| {
                let corner = !(3..=16).contains(&x) && !(3..=16).contains(&y);
                Rgba([x as u8 * 12, y as u8 * 12, 90, if corner { 128 } else { 255 }])
            });
            let picture = Picture {
                image: Arc::new(RenderImage::new([Frame::new(image.clone())])),
                bounds: Bounds::new(point(px(4.0), px(6.0)), size(px(10.0), px(10.0))),
            };
            let disc = Disc { center: point(px(16.0), px(3.0)), radius: px(2.0), color: gpui::rgb(0xff0000).into() };
            let breath = Breath { period: Duration::from_secs(1), into: Duration::ZERO, alphas: &[1.0, 0.0, 1.0], fps: 15.0 };
            for flipped in [false, true] {
                // SAFETY: plain CALayer calls on a layer of this test's own.
                let pixels = unsafe {
                    let root: Retained<AnyObject> = msg_send![class!(CALayer), layer];
                    let bounds = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(20.0, 20.0));
                    let _: () = msg_send![&*root, setBounds: bounds];
                    let _: () = msg_send![&*root, setGeometryFlipped: Bool::new(flipped)];
                    let _layers = show_on(Retained::as_ptr(&root).cast_mut(), &disc, Some(&picture), &breath).unwrap();
                    rendered(&root, flipped)
                };
                for y in 0..40u32 {
                    for x in 0..40u32 {
                        let got = pixels[(y * 40 + x) as usize];
                        if (8..28).contains(&x) && (12..32).contains(&y) {
                            let [b, g, r, a] = image.get_pixel(x - 8, y - 12).0;
                            let want = [b, g, r].map(|c| (f32::from(c) * f32::from(a) / 255.0) as i32);
                            let near = (0..3).all(|c| (i32::from(got[c]) - want[c]).abs() <= 1) && got[3] == a;
                            assert!(near, "flipped {flipped}, {x},{y}: {got:?}, not {want:?} at {a}");
                        } else if (x, y) == (32, 6) {
                            assert_eq!(got, [0, 0, 255, 255], "flipped {flipped}: the disc's middle");
                        } else if x < 27 || y > 11 {
                            assert_eq!(got, [0; 4], "flipped {flipped}, {x},{y}: nothing else");
                        }
                    }
                }
            }
        }
    }
}
