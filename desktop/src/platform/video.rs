//! Reading and playing a video file, for the Changelog page
//! (`views::changelog_video`): its first frame, size and length
//! ([`read`]), and a [`Player`] for it. macOS only, on the system's
//! AVFoundation, reached through `objc2`'s message sends and the frameworks
//! linked here, so it needs no crate the app doesn't already have. Elsewhere
//! [`SUPPORTED`] is false and nothing is read: the page hands a video to the
//! system's player.
//!
//! **Drawing.** Frames come from AVFoundation as pixel buffers in GPU memory
//! and gpui draws them as part of its own scene ([`Frame::paint`],
//! `Window::paint_surface`), so a video scrolls, clips and stacks as
//! anything else on the page does. An `AVPlayerLayer` over the window
//! wouldn't: it would draw over menus and past the edges of its pane.
//!
//! gpui 0.3.9's surface pipeline takes one format, full-range bi-planar 420,
//! and always converts it with the BT.601 matrix, whatever the buffer says.
//! So AVFoundation is asked for exactly that ([`imp::settings`]), scaled to
//! [`MAX_PIXELS`]: a screen recording's 5K frames are never copied around to
//! be drawn 680pt wide.
//!
//! A surface has no corner radius either, only a rectangular clip, so
//! [`Frame::paint`] draws the buffer once per differing row of the corners,
//! each clipped to where the curve lets that row reach.

use std::path::Path;
use std::sync::Arc;

use gpui::{Bounds, Pixels, Window};

/// Whether this system plays videos in the page.
pub const SUPPORTED: bool = cfg!(target_os = "macos");

/// The most pixels, `(width, height)`, a frame is decoded to: the Changelog
/// draws one within 680 by 400pt, at 2 pixels a point.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the macOS code only
const MAX_PIXELS: (f64, f64) = (1360.0, 800.0);

/// Why a file has no picture to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// It isn't there.
    Missing,
    /// It isn't a video, or is cut short or damaged.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only macOS reads one
    Damaged,
    /// A video this system can't play (its codec): another player may.
    Unplayable,
}

/// A video, read: what the page draws before it plays.
#[derive(Clone)]
pub struct Clip {
    /// The first frame.
    pub first: Frame,
    /// Its own size in pixels, turned the way it plays.
    pub width: f32,
    pub height: f32,
    /// Its length in seconds.
    pub duration: f64,
    /// A player at its start, paused. Cheap: reading the file did the work.
    pub open: Arc<dyn Fn() -> Box<dyn Player> + Send + Sync>,
}

/// A video being played. Dropping it stops it, sound included.
pub trait Player {
    fn play(&mut self);
    fn pause(&mut self);
    /// Go to exactly `seconds`; its frame comes from [`Player::frame`] when
    /// it's decoded, paused or not.
    fn seek(&mut self, seconds: f64);
    /// Where it is, in seconds.
    fn time(&self) -> f64;
    /// Whether it's going: false once it reaches its end, or stops itself.
    fn running(&self) -> bool;
    /// Whether it gave up on the file.
    fn failed(&self) -> bool;
    /// The frame for now, when it isn't the one given last.
    fn frame(&mut self) -> Option<Frame>;
}

/// Read `path`. Slow (it decodes a frame): never on the UI thread.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
pub fn read(path: &Path) -> Result<Clip, Problem> {
    if !path.is_file() {
        return Err(Problem::Missing);
    }
    #[cfg(target_os = "macos")]
    return imp::read(path);
    #[cfg(not(target_os = "macos"))]
    Err(Problem::Unplayable)
}

/// One decoded frame, shared by reference count. The default is empty and
/// draws nothing (tests' fakes).
#[derive(Clone, Default)]
pub struct Frame {
    #[cfg(target_os = "macos")]
    buffer: Option<imp::Buffer>,
}

impl Frame {
    /// A frame of a `CVPixelBuffer` decoded elsewhere (a simulator's picture,
    /// `sim_video`); `None` for null, or a format gpui won't draw.
    ///
    /// # Safety
    /// `buffer` is null or a pixel buffer the caller owns a reference to,
    /// which this takes over.
    #[cfg(target_os = "macos")]
    pub unsafe fn from_pixel_buffer(buffer: *mut std::ffi::c_void) -> Option<Frame> {
        // SAFETY: as the caller promises.
        unsafe { imp::Buffer::owned(buffer) }.map(|b| Frame { buffer: Some(b) })
    }

    /// Draw it over `bounds`, its corners rounded to `radius`.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    pub fn paint(&self, bounds: Bounds<Pixels>, radius: Pixels, window: &mut Window) {
        #[cfg(target_os = "macos")]
        if let Some(buffer) = &self.buffer {
            let scale = window.scale_factor();
            for strip in strips(bounds, radius, scale) {
                window.with_content_mask(Some(gpui::ContentMask { bounds: strip }), |window| {
                    buffer.paint(bounds, window);
                });
            }
        }
    }
}

/// `bounds` with its corners rounded to `radius`, as rectangles on the
/// device's pixels: the full-width middle, and above and below it a strip
/// for each run of pixel rows the curve cuts equally.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn strips(bounds: Bounds<Pixels>, radius: Pixels, scale: f32) -> Vec<Bounds<Pixels>> {
    use gpui::{point, px};
    let device = |v: Pixels| (v.as_f32() * scale).round();
    let (left, right) = (device(bounds.left()), device(bounds.right()));
    let (top, bottom) = (device(bounds.top()), device(bounds.bottom()));
    let r = device(radius).min(((right - left) / 2.0).floor()).min(((bottom - top) / 2.0).floor()).max(0.0);
    let rect = |inset: f32, from: f32, to: f32| {
        Bounds::from_corners(
            point(px((left + inset) / scale), px(from / scale)),
            point(px((right - inset) / scale), px(to / scale)),
        )
    };
    let mut out = vec![rect(0.0, top + r, bottom - r)];
    let mut row = 0.0;
    while row < r {
        // How far in the curve is at the middle of a row, `row` from the edge.
        let inset = |row: f32| (r - (r * r - (r - row - 0.5).powi(2)).max(0.0).sqrt()).round();
        let start = row;
        let at = inset(start);
        while row < r && inset(row) == at {
            row += 1.0;
        }
        out.push(rect(at, top + start, top + row));
        out.push(rect(at, bottom - row, bottom - start));
    }
    out
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr::{null_mut, NonNull};
    use std::sync::Arc;

    use gpui::{Bounds, Pixels, Window};
    use objc2::rc::{autoreleasepool, Allocated, Retained};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send, Encode, Encoding, RefEncode};
    use objc2_foundation::{NSArray, NSNumber, NSSize, NSString, NSURL};

    use super::{Clip, Frame, Player, Problem, MAX_PIXELS};

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeVideo: &'static NSString;
        static AVURLAssetReferenceRestrictionsKey: &'static NSString;
        static AVVideoColorPropertiesKey: &'static NSString;
        static AVVideoColorPrimariesKey: &'static NSString;
        static AVVideoTransferFunctionKey: &'static NSString;
        static AVVideoYCbCrMatrixKey: &'static NSString;
        static AVVideoColorPrimaries_ITU_R_709_2: &'static NSString;
        static AVVideoTransferFunction_ITU_R_709_2: &'static NSString;
        static AVVideoYCbCrMatrix_ITU_R_601_4: &'static NSString;
    }

    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        fn CMSampleBufferGetImageBuffer(buffer: *const c_void) -> *mut c_void;
        fn CMTimeGetSeconds(time: CMTime) -> f64;
        fn CMTimeMakeWithSeconds(seconds: f64, timescale: i32) -> CMTime;
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        static kCVPixelBufferPixelFormatTypeKey: &'static NSString;
        static kCVPixelBufferWidthKey: &'static NSString;
        static kCVPixelBufferHeightKey: &'static NSString;
        static kCVPixelBufferIOSurfacePropertiesKey: &'static NSString;
        static kCVPixelBufferMetalCompatibilityKey: &'static NSString;
        fn CVPixelBufferGetPixelFormatType(buffer: *mut c_void) -> u32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRetain(object: *const c_void) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }

    /// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange` (`420f`), the one
    /// format gpui's renderer takes (it asserts it).
    const FORMAT: u32 = u32::from_be_bytes(*b"420f");
    /// `AVAssetReferenceRestrictionForbidAll`: a movie file that names other
    /// files or addresses opens none of them. Entries come from the
    /// project's repository, not always from the user.
    const NO_REFERENCES: usize = 0xFFFF;
    /// `AVPlayerItemStatusFailed`.
    const FAILED: isize = 2;
    /// The clock seeks are made on: a multiple of the common frame rates.
    const TIMESCALE: i32 = 600;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        timescale: i32,
        flags: u32,
        epoch: i64,
    }

    // SAFETY: CoreMedia's `CMTime`, field for field; the encoding is the one
    // the Objective-C runtime reports for it (an anonymous struct).
    unsafe impl Encode for CMTime {
        const ENCODING: Encoding =
            Encoding::Struct("?", &[Encoding::LongLong, Encoding::Int, Encoding::UInt, Encoding::LongLong]);
    }
    // SAFETY: as above.
    unsafe impl RefEncode for CMTime {
        const ENCODING_REF: Encoding = Encoding::Pointer(&<CMTime as Encode>::ENCODING);
    }

    /// `CGAffineTransform`.
    #[repr(C)]
    #[derive(Clone, Copy, PartialEq)]
    struct Transform {
        a: f64,
        b: f64,
        c: f64,
        d: f64,
        tx: f64,
        ty: f64,
    }

    // SAFETY: CoreGraphics' `CGAffineTransform` on a 64-bit Mac.
    unsafe impl Encode for Transform {
        const ENCODING: Encoding = Encoding::Struct(
            "CGAffineTransform",
            &[
                Encoding::Double,
                Encoding::Double,
                Encoding::Double,
                Encoding::Double,
                Encoding::Double,
                Encoding::Double,
            ],
        );
    }

    #[repr(C)]
    struct SampleBuffer {
        _opaque: [u8; 0],
    }
    // SAFETY: only ever behind a pointer, `CMSampleBufferRef`.
    unsafe impl RefEncode for SampleBuffer {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("opaqueCMSampleBuffer", &[]));
    }

    #[repr(C)]
    struct PixelBuffer {
        _opaque: [u8; 0],
    }
    // SAFETY: only ever behind a pointer, `CVPixelBufferRef`.
    unsafe impl RefEncode for PixelBuffer {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CVBuffer", &[]));
    }

    /// A retained `CVPixelBuffer` in [`FORMAT`].
    pub struct Buffer(NonNull<c_void>);

    // SAFETY: CoreVideo's reference counts are atomic, and nothing writes to
    // the buffer's pixels once AVFoundation has handed it over.
    unsafe impl Send for Buffer {}
    // SAFETY: as above.
    unsafe impl Sync for Buffer {}

    impl Clone for Buffer {
        fn clone(&self) -> Self {
            // SAFETY: a live pixel buffer.
            unsafe { CFRetain(self.0.as_ptr()) };
            Buffer(self.0)
        }
    }

    impl Drop for Buffer {
        fn drop(&mut self) {
            // SAFETY: the reference this holds.
            unsafe { CFRelease(self.0.as_ptr()) };
        }
    }

    impl Buffer {
        /// Take over a +1 `CVPixelBufferRef`; `None` for null, or for a
        /// format gpui would panic on.
        ///
        /// # Safety
        /// `buffer` is null or a pixel buffer the caller owns a reference to.
        pub(super) unsafe fn owned(buffer: *mut c_void) -> Option<Self> {
            let buffer = Buffer(NonNull::new(buffer)?);
            // SAFETY: a live pixel buffer.
            (unsafe { CVPixelBufferGetPixelFormatType(buffer.0.as_ptr()) } == FORMAT).then_some(buffer)
        }

        pub fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window) {
            let owned = self.clone();
            let pointer = owned.0;
            std::mem::forget(owned);
            // SAFETY: gpui takes a `CFRetained<CVPixelBuffer>`, which is a
            // `#[repr(transparent)]` non-null pointer that owns a reference:
            // the one `owned` gave up. Its type is inferred here because it
            // comes from a crate (`objc2-core-video`) that is gpui's
            // dependency and not this one's.
            #[allow(clippy::missing_transmute_annotations)]
            window.paint_surface(bounds, unsafe { std::mem::transmute::<NonNull<c_void>, _>(pointer) });
        }
    }

    fn frame(buffer: Buffer) -> Frame {
        Frame { buffer: Some(buffer) }
    }

    /// An `AVAsset`, and the composition that turns it upright when it was
    /// recorded turned.
    struct Media {
        asset: Retained<AnyObject>,
        upright: Option<Retained<AnyObject>>,
        /// The size frames are decoded to.
        pixels: (usize, usize),
    }

    // SAFETY: `AVURLAsset` and an `AVVideoComposition` nothing changes are
    // documented as safe to use from any thread.
    unsafe impl Send for Media {}
    // SAFETY: as above.
    unsafe impl Sync for Media {}

    fn dictionary(pairs: &[(&NSString, &AnyObject)]) -> Retained<AnyObject> {
        // SAFETY: a new NSMutableDictionary, filled with string keys.
        unsafe {
            let dictionary: Retained<AnyObject> = msg_send![class!(NSMutableDictionary), dictionary];
            for (key, value) in pairs {
                let _: () = msg_send![&*dictionary, setObject: *value, forKey: *key];
            }
            dictionary
        }
    }

    /// What AVFoundation is asked for: gpui's format at `pixels`, in memory
    /// Metal can draw from, converted to the matrix gpui decodes with.
    fn settings((width, height): (usize, usize)) -> Retained<AnyObject> {
        let format = NSNumber::new_u32(FORMAT);
        let (width, height) = (NSNumber::new_usize(width), NSNumber::new_usize(height));
        let (surface, metal) = (dictionary(&[]), NSNumber::new_bool(true));
        // SAFETY: the frameworks' constant strings.
        unsafe {
            let color = dictionary(&[
                (AVVideoColorPrimariesKey, AVVideoColorPrimaries_ITU_R_709_2),
                (AVVideoTransferFunctionKey, AVVideoTransferFunction_ITU_R_709_2),
                (AVVideoYCbCrMatrixKey, AVVideoYCbCrMatrix_ITU_R_601_4),
            ]);
            dictionary(&[
                (kCVPixelBufferPixelFormatTypeKey, &format),
                (kCVPixelBufferWidthKey, &width),
                (kCVPixelBufferHeightKey, &height),
                (kCVPixelBufferIOSurfacePropertiesKey, &surface),
                (kCVPixelBufferMetalCompatibilityKey, &metal),
                (AVVideoColorPropertiesKey, &color),
            ])
        }
    }

    pub fn read(path: &Path) -> Result<Clip, Problem> {
        let path = path.to_str().ok_or(Problem::Unplayable)?;
        autoreleasepool(|_| {
            // SAFETY: AVAsset's getters, with the types its headers declare.
            // They block until the file's index is read.
            unsafe {
                let url = NSURL::fileURLWithPath(&NSString::from_str(path));
                let restrictions = NSNumber::new_usize(NO_REFERENCES);
                let options = dictionary(&[(AVURLAssetReferenceRestrictionsKey, &restrictions)]);
                let asset: Retained<AnyObject> =
                    msg_send![class!(AVURLAsset), URLAssetWithURL: &*url, options: &*options];
                let all: Retained<NSArray<AnyObject>> = msg_send![&*asset, tracks];
                if all.count() == 0 {
                    return Err(Problem::Damaged);
                }
                let tracks: Retained<NSArray<AnyObject>> =
                    msg_send![&*asset, tracksWithMediaType: AVMediaTypeVideo];
                let playable: bool = msg_send![&*asset, isPlayable];
                // No picture (only sound), or a codec this Mac doesn't have.
                if tracks.count() == 0 || !playable {
                    return Err(Problem::Unplayable);
                }
                let track = tracks.objectAtIndex(0);
                let size: NSSize = msg_send![&*track, naturalSize];
                let turn: Transform = msg_send![&*track, preferredTransform];
                let length: CMTime = msg_send![&*asset, duration];
                let duration = CMTimeGetSeconds(length);
                // Its size after the turn.
                let width = (size.width * turn.a).abs() + (size.height * turn.c).abs();
                let height = (size.width * turn.b).abs() + (size.height * turn.d).abs();
                let sound = |v: f64| v.is_finite() && v > 0.0;
                if !sound(width) || !sound(height) || !sound(duration) {
                    return Err(Problem::Damaged);
                }
                let scale = (MAX_PIXELS.0 / width).min(MAX_PIXELS.1 / height).min(1.0);
                // 420 has one color sample for two pixels each way.
                let even = |v: f64| ((v * scale / 2.0).round() * 2.0).max(2.0) as usize;
                let straight = (turn.a, turn.b, turn.c, turn.d) == (1.0, 0.0, 0.0, 1.0);
                let upright = (!straight).then(|| {
                    msg_send![class!(AVMutableVideoComposition), videoCompositionWithPropertiesOfAsset: &*asset]
                });
                let media = Media { asset, upright, pixels: (even(width), even(height)) };
                let first = first_frame(&media, &tracks)?;
                let media = Arc::new(media);
                Ok(Clip {
                    first: frame(first),
                    width: width as f32,
                    height: height as f32,
                    duration,
                    open: Arc::new(move || Box::new(MacPlayer::new(&media))),
                })
            }
        })
    }

    /// Decode the first frame.
    fn first_frame(media: &Media, tracks: &NSArray<AnyObject>) -> Result<Buffer, Problem> {
        // SAFETY: AVAssetReader as its headers declare it. The output's
        // settings are ones it takes (it throws for others): the format,
        // size and color keys above.
        unsafe {
            let reader: Option<Retained<AnyObject>> = msg_send![
                class!(AVAssetReader),
                assetReaderWithAsset: &*media.asset,
                error: null_mut::<*mut AnyObject>()
            ];
            let reader = reader.ok_or(Problem::Damaged)?;
            let settings = settings(media.pixels);
            let output: Retained<AnyObject> = match &media.upright {
                Some(upright) => {
                    let output: Retained<AnyObject> = msg_send![
                        class!(AVAssetReaderVideoCompositionOutput),
                        assetReaderVideoCompositionOutputWithVideoTracks: tracks,
                        videoSettings: &*settings
                    ];
                    let _: () = msg_send![&*output, setVideoComposition: &**upright];
                    output
                }
                None => {
                    let track = tracks.objectAtIndex(0);
                    msg_send![
                        class!(AVAssetReaderTrackOutput),
                        assetReaderTrackOutputWithTrack: &*track,
                        outputSettings: &*settings
                    ]
                }
            };
            let fits: bool = msg_send![&*reader, canAddOutput: &*output];
            if !fits {
                return Err(Problem::Unplayable);
            }
            let _: () = msg_send![&*reader, addOutput: &*output];
            let _: () = msg_send![&*output, setAlwaysCopiesSampleData: false];
            let started: bool = msg_send![&*reader, startReading];
            if !started {
                return Err(Problem::Damaged);
            }
            let sample: *mut SampleBuffer = msg_send![&*output, copyNextSampleBuffer];
            if sample.is_null() {
                return Err(Problem::Damaged);
            }
            // The image is the sample's: hold it before the sample goes.
            let image = CMSampleBufferGetImageBuffer(sample.cast());
            if !image.is_null() {
                CFRetain(image);
            }
            CFRelease(sample.cast());
            let _: () = msg_send![&*reader, cancelReading];
            Buffer::owned(image).ok_or(Problem::Damaged)
        }
    }

    /// An `AVPlayer` whose frames are copied out as they come due.
    struct MacPlayer {
        player: Retained<AnyObject>,
        item: Retained<AnyObject>,
        output: Retained<AnyObject>,
    }

    impl MacPlayer {
        fn new(media: &Media) -> Self {
            // SAFETY: AVPlayer and its item as their headers declare them,
            // on the main thread (the page's).
            unsafe {
                let item: Retained<AnyObject> =
                    msg_send![class!(AVPlayerItem), playerItemWithAsset: &*media.asset];
                if let Some(upright) = &media.upright {
                    let _: () = msg_send![&*item, setVideoComposition: &**upright];
                }
                let output: Allocated<AnyObject> = msg_send![class!(AVPlayerItemVideoOutput), alloc];
                let output: Retained<AnyObject> =
                    msg_send![output, initWithOutputSettings: &*settings(media.pixels)];
                let _: () = msg_send![&*item, addOutput: &*output];
                let player: Retained<AnyObject> = msg_send![class!(AVPlayer), playerWithPlayerItem: &*item];
                // It plays here, not on an AirPlay screen.
                let _: () = msg_send![&*player, setAllowsExternalPlayback: false];
                MacPlayer { player, item, output }
            }
        }

        fn now(&self) -> CMTime {
            // SAFETY: a getter.
            unsafe { msg_send![&*self.player, currentTime] }
        }
    }

    impl Drop for MacPlayer {
        fn drop(&mut self) {
            // Its sound ends now, whatever AVFoundation still holds of it.
            // SAFETY: AVPlayer's methods; nil leaves it with no item.
            unsafe {
                let _: () = msg_send![&*self.player, pause];
                let none: Option<&AnyObject> = None;
                let _: () = msg_send![&*self.player, replaceCurrentItemWithPlayerItem: none];
            }
        }
    }

    impl Player for MacPlayer {
        fn play(&mut self) {
            // SAFETY: AVPlayer's method.
            let _: () = unsafe { msg_send![&*self.player, play] };
        }

        fn pause(&mut self) {
            // SAFETY: AVPlayer's method.
            let _: () = unsafe { msg_send![&*self.player, pause] };
        }

        fn seek(&mut self, seconds: f64) {
            // SAFETY: AVPlayer's method; zero tolerance is an exact seek.
            unsafe {
                let (to, exact) = (CMTimeMakeWithSeconds(seconds, TIMESCALE), CMTimeMakeWithSeconds(0.0, TIMESCALE));
                let _: () =
                    msg_send![&*self.player, seekToTime: to, toleranceBefore: exact, toleranceAfter: exact];
            }
        }

        fn time(&self) -> f64 {
            // SAFETY: a valid time, or one that reads as NaN.
            let seconds = unsafe { CMTimeGetSeconds(self.now()) };
            if seconds.is_finite() { seconds.max(0.0) } else { 0.0 }
        }

        fn running(&self) -> bool {
            // SAFETY: a getter.
            let rate: f32 = unsafe { msg_send![&*self.player, rate] };
            rate != 0.0
        }

        fn failed(&self) -> bool {
            // SAFETY: a getter.
            let status: isize = unsafe { msg_send![&*self.item, status] };
            status == FAILED
        }

        fn frame(&mut self) -> Option<Frame> {
            autoreleasepool(|_| {
                let now = self.now();
                // SAFETY: AVPlayerItemVideoOutput's methods; the copy is +1,
                // and the display time isn't asked for.
                unsafe {
                    let new: bool = msg_send![&*self.output, hasNewPixelBufferForItemTime: now];
                    if !new {
                        return None;
                    }
                    let buffer: *mut PixelBuffer = msg_send![
                        &*self.output,
                        copyPixelBufferForItemTime: now,
                        itemTimeForDisplay: null_mut::<CMTime>()
                    ];
                    Buffer::owned(buffer.cast()).map(frame)
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    /// A 320 by 180 clip, a second long, its sound track silent: its quarters
    /// red, green, blue and gray.
    #[cfg(target_os = "macos")]
    const CLIP: &[u8] = include_bytes!("../../tests/fixtures/clip.mp4");

    #[cfg(target_os = "macos")]
    fn scratch(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("shelbi-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn rounded_strips_cover_the_picture_but_its_corners() {
        let bounds = Bounds::new(point(px(10.0), px(20.0)), size(px(100.0), px(50.0)));
        for (radius, scale) in [(5.0, 1.0), (5.0, 2.0), (0.0, 2.0), (5.0, 1.5)] {
            let strips = strips(bounds, px(radius), scale);
            assert!(strips.len() <= 2 * (radius * scale).ceil() as usize + 1);
            let covers = |x: f32, y: f32| strips.iter().filter(|s| s.contains(&point(px(x), px(y)))).count();
            // Every point once, but for the corners.
            for (x, y) in [(60.0, 20.4), (60.0, 45.0), (60.0, 69.4), (10.2, 45.0), (109.6, 45.0)] {
                assert_eq!(covers(x, y), 1, "{x},{y} at {radius} x{scale}");
            }
            for (x, y) in [(10.2, 20.2), (109.7, 20.2), (10.2, 69.6), (109.7, 69.6)] {
                assert_eq!(covers(x, y), usize::from(radius == 0.0), "{x},{y} at {radius} x{scale}");
            }
        }
        // Smaller than its corners: still inside its bounds.
        let small = Bounds::new(point(px(0.0), px(0.0)), size(px(4.0), px(3.0)));
        assert!(strips(small, px(5.0), 2.0).iter().all(|s| small.union(s) == small));
    }

    #[test]
    fn a_file_that_isnt_there_is_missing() {
        assert_eq!(read(Path::new("/nowhere/at-all.mp4")).err(), Some(Problem::Missing));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_clip_reads_with_its_first_frame_size_and_length() {
        let clip = read(&scratch("clip.mp4", CLIP)).expect("it reads");
        assert_eq!((clip.width, clip.height), (320.0, 180.0));
        assert!((clip.duration - 1.0).abs() < 0.1, "{}", clip.duration);
        assert!(clip.first.buffer.is_some());
        // Its frames come through the main queue, which no test thread runs:
        // `--visual-figma`'s `changelog-video` plays one.
        let player = (clip.open)();
        assert!(!player.running() && !player.failed(), "nothing plays until it's asked to");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_damaged_file_says_so_and_a_codec_it_lacks_is_for_another_player() {
        assert_eq!(read(&scratch("empty.mp4", b"")).err(), Some(Problem::Damaged));
        assert_eq!(read(&scratch("noise.mov", &[0x5a; 4096])).err(), Some(Problem::Damaged));
        assert_eq!(read(&scratch("cut.mp4", &CLIP[..CLIP.len() / 3])).err(), Some(Problem::Damaged));
        // The same clip, its codec named as one no Mac has.
        let mut codec = CLIP.to_vec();
        let at = codec.windows(4).rposition(|w| w == b"avc1").unwrap();
        codec[at..at + 4].copy_from_slice(b"zzz1");
        assert_eq!(read(&scratch("codec.mp4", &codec)).err(), Some(Problem::Unplayable));
    }
}
