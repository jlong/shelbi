//! Pictures to H.264, by the Mac's own encoder (VideoToolbox).
//!
//! The emulator hands over pixels, and the viewers take video, as idb sends it
//! for iOS: Annex B, with the parameter sets on every keyframe.

#[cfg(target_os = "macos")]
pub use mac::Encoder;
#[cfg(not(target_os = "macos"))]
pub use none::Encoder;

/// Some pixels: rows of red, green, blue and one more, a byte each.
#[derive(Clone, Copy)]
pub struct Pixels<'a> {
    #[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "only the Mac's encoder reads it"))]
    pub bytes: &'a [u8],
    pub width: usize,
    pub height: usize,
}

impl Pixels<'_> {
    /// The size it is encoded at. Video has one color for every four pixels, so
    /// an odd last row or column is left out.
    #[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "only the Mac's encoder asks"))]
    fn even(&self) -> (usize, usize) {
        (self.width & !1, self.height & !1)
    }
}

/// Elsewhere there are no emulators to encode yet.
#[cfg(not(target_os = "macos"))]
mod none {
    pub struct Encoder;

    impl Encoder {
        pub fn new(_width: usize, _height: usize) -> anyhow::Result<Encoder> {
            anyhow::bail!("live video isn't supported on this system")
        }

        pub fn fits(&self, _pixels: super::Pixels) -> bool {
            false
        }

        pub fn encode(&mut self, _pixels: super::Pixels, _keyframe: bool) -> anyhow::Result<Vec<u8>> {
            anyhow::bail!("live video isn't supported on this system")
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use anyhow::{bail, Result};

    use super::Pixels;

    type Ref = *const c_void;
    type Mut = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        scale: i32,
        flags: u32,
        epoch: i64,
    }

    /// No particular time.
    const NONE: CMTime = CMTime { value: 0, scale: 0, flags: 0, epoch: 0 };

    #[repr(C)]
    struct ImageBuffer {
        data: Mut,
        height: usize,
        width: usize,
        row_bytes: usize,
    }

    type Output = extern "C" fn(Mut, Mut, i32, u32, Ref);

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFBooleanTrue: Ref;
        static kCFBooleanFalse: Ref;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFDictionaryCreate(alloc: Ref, keys: *const Ref, values: *const Ref, n: isize, kc: Ref, vc: Ref) -> Ref;
        fn CFNumberCreate(alloc: Ref, kind: isize, value: Ref) -> Ref;
        fn CFRelease(object: Ref);
    }
    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        static kCVPixelBufferIOSurfacePropertiesKey: Ref;
        static kCVImageBufferYCbCrMatrix_ITU_R_709_2: Ref;
        static kCVImageBufferColorPrimaries_ITU_R_709_2: Ref;
        static kCVImageBufferTransferFunction_ITU_R_709_2: Ref;
        fn CVPixelBufferCreate(alloc: Ref, w: usize, h: usize, format: u32, attributes: Ref, out: *mut Mut) -> i32;
        fn CVPixelBufferLockBaseAddress(buffer: Mut, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(buffer: Mut, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(buffer: Mut) -> Mut;
        fn CVPixelBufferGetBytesPerRow(buffer: Mut) -> usize;
    }
    #[link(name = "CoreMedia", kind = "framework")]
    extern "C" {
        fn CMSampleBufferGetDataBuffer(sample: Ref) -> Ref;
        fn CMSampleBufferGetFormatDescription(sample: Ref) -> Ref;
        fn CMBlockBufferGetDataLength(block: Ref) -> usize;
        fn CMBlockBufferCopyDataBytes(block: Ref, from: usize, len: usize, to: *mut u8) -> i32;
        fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format: Ref,
            index: usize,
            set: *mut *const u8,
            size: *mut usize,
            count: *mut usize,
            header: *mut i32,
        ) -> i32;
    }
    #[link(name = "VideoToolbox", kind = "framework")]
    extern "C" {
        static kVTCompressionPropertyKey_RealTime: Ref;
        static kVTCompressionPropertyKey_AllowFrameReordering: Ref;
        static kVTCompressionPropertyKey_AverageBitRate: Ref;
        static kVTCompressionPropertyKey_ExpectedFrameRate: Ref;
        static kVTCompressionPropertyKey_YCbCrMatrix: Ref;
        static kVTCompressionPropertyKey_ColorPrimaries: Ref;
        static kVTCompressionPropertyKey_TransferFunction: Ref;
        static kVTVideoEncoderSpecification_EnableLowLatencyRateControl: Ref;
        static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: Ref;
        static kVTEncodeFrameOptionKey_ForceKeyFrame: Ref;
        fn VTCompressionSessionCreate(
            alloc: Ref,
            width: i32,
            height: i32,
            codec: u32,
            specification: Ref,
            attributes: Ref,
            data_alloc: Ref,
            output: Output,
            context: Mut,
            out: *mut Mut,
        ) -> i32;
        fn VTCompressionSessionEncodeFrame(
            session: Mut,
            image: Mut,
            at: CMTime,
            lasts: CMTime,
            options: Ref,
            context: Mut,
            flags: *mut u32,
        ) -> i32;
        fn VTCompressionSessionCompleteFrames(session: Mut, until: CMTime) -> i32;
        fn VTCompressionSessionInvalidate(session: Mut);
        fn VTSessionSetProperty(session: Mut, key: Ref, value: Ref) -> i32;
    }
    #[link(name = "Accelerate", kind = "framework")]
    extern "C" {
        fn vImagePermuteChannels_ARGB8888(from: *const ImageBuffer, to: *const ImageBuffer, map: *const u8, flags: u32) -> isize;
    }

    const H264: u32 = u32::from_be_bytes(*b"avc1");
    const BGRA: u32 = u32::from_be_bytes(*b"BGRA");
    /// Plenty for a phone's screen, over a local socket.
    const BITS_PER_SECOND: i32 = 8_000_000;
    const MOST_FRAMES: i32 = 60;

    /// Something of Core Foundation's to let go of.
    struct Owned(Ref);

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: made by a `Create` call, and released once.
            unsafe { CFRelease(self.0) }
        }
    }

    fn number(n: i32) -> Owned {
        const SINT32: isize = 3;
        // SAFETY: the number is copied.
        Owned(unsafe { CFNumberCreate(null(), SINT32, (&raw const n).cast()) })
    }

    fn dictionary(entries: &[(Ref, Ref)]) -> Owned {
        let (keys, values): (Vec<Ref>, Vec<Ref>) = entries.iter().copied().unzip();
        // SAFETY: both are as long as said, and what is in them is retained.
        Owned(unsafe {
            CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        })
    }

    /// An encoder for pictures of one size.
    pub struct Encoder {
        session: Owned,
        image: Owned,
        keyframe: Owned,
        size: (usize, usize),
        frames: i64,
    }

    // SAFETY: neither the session nor its image is tied to a thread, and `&mut`
    // keeps it to one at a time.
    unsafe impl Send for Encoder {}

    impl Encoder {
        pub fn new(width: usize, height: usize) -> Result<Encoder> {
            let size = Pixels { bytes: &[], width, height }.even();
            // SAFETY: plain calls, with everything passed alive until they return.
            unsafe {
                let specification = dictionary(&[
                    (kVTVideoEncoderSpecification_EnableLowLatencyRateControl, kCFBooleanTrue),
                    (kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder, kCFBooleanTrue),
                ]);
                let (w, h) = (size.0 as i32, size.1 as i32);
                let mut session = null_mut();
                let failed = VTCompressionSessionCreate(
                    null(), w, h, H264, specification.0, null(), null(), encoded, null_mut(), &mut session,
                );
                if failed != 0 || session.is_null() {
                    bail!("the Mac's video encoder didn't start (error {failed})");
                }
                let session = Owned(session);
                let (bits, frames) = (number(BITS_PER_SECOND), number(MOST_FRAMES));
                for (key, value) in [
                    (kVTCompressionPropertyKey_RealTime, kCFBooleanTrue),
                    (kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse),
                    (kVTCompressionPropertyKey_AverageBitRate, bits.0),
                    (kVTCompressionPropertyKey_ExpectedFrameRate, frames.0),
                    (kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
                    (kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2),
                    (kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2),
                ] {
                    // One it doesn't have is one it does without.
                    VTSessionSetProperty(session.0.cast_mut(), key, value);
                }
                let nothing = dictionary(&[]);
                let shared = dictionary(&[(kCVPixelBufferIOSurfacePropertiesKey, nothing.0)]);
                let mut image = null_mut();
                let failed = CVPixelBufferCreate(null(), size.0, size.1, BGRA, shared.0, &mut image);
                if failed != 0 || image.is_null() {
                    bail!("there is no memory for a picture (error {failed})");
                }
                let keyframe = dictionary(&[(kVTEncodeFrameOptionKey_ForceKeyFrame, kCFBooleanTrue)]);
                Ok(Encoder { session, image: Owned(image), keyframe, size, frames: 0 })
            }
        }

        /// Whether it is for pictures of this size.
        pub fn fits(&self, pixels: Pixels) -> bool {
            self.size == pixels.even()
        }

        /// Encode one picture, as one that needs no other when `keyframe` says so.
        /// Blocks for some milliseconds.
        pub fn encode(&mut self, pixels: Pixels, keyframe: bool) -> Result<Vec<u8>> {
            let row = pixels.width * 4;
            if !self.fits(pixels) || pixels.bytes.len() < row * pixels.height {
                bail!("a picture of another size");
            }
            let mut out = Encoded::default();
            // SAFETY: the pixels are as many as was just checked, the image as big
            // as it was made, and `out` outlives the wait for the encoder.
            let failed = unsafe {
                let image = self.image.0.cast_mut();
                CVPixelBufferLockBaseAddress(image, 0);
                let (width, height) = self.size;
                let from = ImageBuffer { data: pixels.bytes.as_ptr().cast_mut().cast(), height, width, row_bytes: row };
                let row_bytes = CVPixelBufferGetBytesPerRow(image);
                let to = ImageBuffer { data: CVPixelBufferGetBaseAddress(image), height, width, row_bytes };
                // Red and blue change places.
                let copied = vImagePermuteChannels_ARGB8888(&from, &to, [2u8, 1, 0, 3].as_ptr(), 0);
                CVPixelBufferUnlockBaseAddress(image, 0);
                if copied != 0 {
                    bail!("the picture couldn't be copied (error {copied})");
                }
                self.frames += 1;
                let at = CMTime { value: self.frames * 16, scale: 1000, flags: 1, epoch: 0 };
                let options = if keyframe { self.keyframe.0 } else { null() };
                let session = self.session.0.cast_mut();
                let context = (&raw mut out).cast();
                let failed = VTCompressionSessionEncodeFrame(session, image, at, NONE, options, context, null_mut());
                VTCompressionSessionCompleteFrames(session, NONE);
                failed
            };
            match out {
                _ if failed != 0 => bail!("the picture couldn't be encoded (error {failed})"),
                Encoded { failed, .. } if failed != 0 => bail!("the picture couldn't be encoded (error {failed})"),
                // Too much moved for the bits it has, so it left this one out.
                Encoded { bytes, .. } => Ok(bytes),
            }
        }
    }

    impl Drop for Encoder {
        fn drop(&mut self) {
            // SAFETY: before the session is released.
            unsafe { VTCompressionSessionInvalidate(self.session.0.cast_mut()) }
        }
    }

    #[derive(Default)]
    struct Encoded {
        bytes: Vec<u8>,
        failed: i32,
    }

    /// The encoder's answer, on a thread of its own while [`Encoder::encode`]
    /// waits. `context` is that call's [`Encoded`].
    extern "C" fn encoded(_: Mut, context: Mut, failed: i32, _: u32, sample: Ref) {
        // SAFETY: `encode` passed it, and is waiting.
        let out = unsafe { &mut *context.cast::<Encoded>() };
        out.failed = failed;
        if failed != 0 || sample.is_null() {
            return;
        }
        // SAFETY: the sample is alive until this returns.
        let (units, format) = unsafe {
            let block = CMSampleBufferGetDataBuffer(sample);
            let mut units = vec![0u8; CMBlockBufferGetDataLength(block)];
            CMBlockBufferCopyDataBytes(block, 0, units.len(), units.as_mut_ptr());
            (units, CMSampleBufferGetFormatDescription(sample))
        };
        let mut rest = &units[..];
        let mut picture = Vec::with_capacity(units.len() + 64);
        let mut keyframe = false;
        // Each unit has its length before it. A stream has a mark there instead.
        while let Some((len, after)) = rest.split_first_chunk::<4>() {
            let Some((unit, after)) = after.split_at_checked(u32::from_be_bytes(*len) as usize) else { break };
            keyframe |= unit.first().is_some_and(|kind| kind & 31 == 5);
            picture.extend([0, 0, 0, 1]);
            picture.extend(unit);
            rest = after;
        }
        if keyframe {
            for index in 0..2 {
                let (mut set, mut size) = (null(), 0);
                // SAFETY: the set lives as long as the sample's format.
                unsafe {
                    let failed = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        format, index, &mut set, &mut size, null_mut(), null_mut(),
                    );
                    if failed == 0 {
                        out.bytes.extend([0, 0, 0, 1]);
                        out.bytes.extend(std::slice::from_raw_parts(set, size));
                    }
                }
            }
        }
        out.bytes.extend(picture);
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod tests {
    use super::*;

    /// Red, but for a square that is somewhere else in each.
    fn picture(width: usize, height: usize, n: usize) -> Vec<u8> {
        let at = |x: usize, y: usize| (x / 32 == n % 4 && y / 32 == 1, [200, 20, 20, 255]);
        (0..width * height).flat_map(|i| match at(i % width, i / width) {
            (true, _) => [20, 20, 200, 255],
            (false, red) => red,
        }).collect()
    }

    /// The Mac's encoder gives what a viewer can start with, whenever it is asked
    /// to, and small changes after it.
    #[test]
    fn pictures_become_video_that_can_start_anywhere() {
        let mut encoder = Encoder::new(320, 641).unwrap();
        let sizes: Vec<(bool, usize)> = (0..6)
            .map(|n| {
                let bytes = picture(320, 641, n);
                let video = encoder.encode(Pixels { bytes: &bytes, width: 320, height: 641 }, n == 0 || n == 4).unwrap();
                assert_eq!(crate::h264::sequence(&video).is_some(), crate::h264::is_keyframe(&video), "with its sizes");
                (crate::h264::is_keyframe(&video), video.len())
            })
            .collect();
        let keyframes: Vec<bool> = sizes.iter().map(|(key, _)| *key).collect();
        assert_eq!(keyframes, [true, false, false, false, true, false], "{sizes:?}");
        let turned = picture(640, 320, 0);
        let turned = Pixels { bytes: &turned, width: 640, height: 320 };
        assert!(!encoder.fits(turned) && encoder.encode(turned, true).is_err());
    }
}
