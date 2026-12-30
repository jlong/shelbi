//! A simulator's live screen, decoded to draw (`sim_pane`): H.264 in, a
//! [`Frame`] out, on the Mac's hardware decoder through VideoToolbox. macOS
//! only; elsewhere every picture is refused and a pane shows screenshots.
//!
//! Each picture is one whole H.264 frame in Annex B form, with its parameter
//! sets on every keyframe (`shelbi_proto::sim::Codec::H264`). A keyframe with
//! new parameter sets (a rotation) starts a new decoder.
//!
//! Two steps follow the decoder, on the media engine, into pooled buffers:
//!
//! - **The color step.** gpui 0.3.9 draws a surface with the BT.601 matrix
//!   whatever the buffer says, and the stream is BT.709: drawn as it comes,
//!   pure red is (234, 0, 3). A pixel transfer to BT.601 fixes that
//!   (`Research/simulator-panes-spike.md`). On Xcode 27 the simulator's screen
//!   is tagged Display P3 though its pixels are sRGB, and idb's video converts
//!   from P3: going back to P3 primaries ([`Decoder::decode`]'s `p3`) brings
//!   whites, greys and most colors back. Strong reds and greens stay a little
//!   off there until idb allows for it.
//! - **The turn.** Where the tools send the picture upright however the
//!   device is held (Xcode 26), it is turned by the status's `turn` here.

pub use super::video::Frame;

/// A frame to draw, and its size in pixels as drawn.
pub type Shown = (Frame, (u32, u32));

#[cfg(target_os = "macos")]
pub use imp::Decoder;

/// Where the video can't be played: every picture is refused, and the pane
/// asks for screenshots instead.
#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub struct Decoder;

#[cfg(not(target_os = "macos"))]
impl Decoder {
    /// A decoder: here, one that refuses every picture. (`Decoder::default()`
    /// would name a unit struct, which clippy refuses.)
    pub fn new() -> Self {
        Decoder
    }

    pub fn decode(&mut self, _picture: &[u8], _turn: u16, _p3: bool) -> Result<Shown, String> {
        Err("live video plays only on macOS".into())
    }

    pub fn again(&mut self, _turn: u16) -> Option<Result<Shown, String>> {
        None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use super::{Frame, Shown};

    type P = *const c_void;
    type M = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTime {
        value: i64,
        scale: i32,
        flags: u32,
        epoch: i64,
    }

    #[repr(C)]
    struct Callback {
        f: extern "C" fn(M, M, i32, u32, M, CMTime, CMTime),
        refcon: M,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        static kCFBooleanTrue: P;
        fn CFDictionaryCreate(a: P, k: *const P, v: *const P, n: isize, kc: P, vc: P) -> P;
        fn CFNumberCreate(a: P, t: isize, v: P) -> P;
        fn CFRetain(o: P) -> P;
        fn CFRelease(o: P);
    }

    #[link(name = "CoreMedia", kind = "framework")]
    unsafe extern "C" {
        fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
            a: P,
            n: usize,
            sets: *const *const u8,
            sizes: *const usize,
            header: i32,
            out: *mut P,
        ) -> i32;
        fn CMBlockBufferCreateWithMemoryBlock(
            a: P,
            mem: M,
            len: usize,
            block_allocator: P,
            custom: P,
            offset: usize,
            data_len: usize,
            flags: u32,
            out: *mut P,
        ) -> i32;
        fn CMBlockBufferReplaceDataBytes(source: *const u8, block: P, offset: usize, len: usize) -> i32;
        #[allow(clippy::too_many_arguments)]
        fn CMSampleBufferCreateReady(
            a: P,
            block: P,
            format: P,
            samples: isize,
            timings: isize,
            timing: P,
            sizes_n: isize,
            sizes: *const usize,
            out: *mut P,
        ) -> i32;
    }

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        static kCVPixelBufferPixelFormatTypeKey: P;
        static kCVPixelBufferWidthKey: P;
        static kCVPixelBufferHeightKey: P;
        static kCVPixelBufferIOSurfacePropertiesKey: P;
        static kCVPixelBufferMetalCompatibilityKey: P;
        static kCVImageBufferColorPrimaries_P3_D65: P;
        static kCVImageBufferTransferFunction_sRGB: P;
        static kCVImageBufferYCbCrMatrix_ITU_R_601_4: P;
        fn CVPixelBufferGetWidth(b: M) -> usize;
        fn CVPixelBufferGetHeight(b: M) -> usize;
        fn CVPixelBufferPoolCreate(a: P, pool_attrs: P, buffer_attrs: P, out: *mut M) -> i32;
        fn CVPixelBufferPoolCreatePixelBuffer(a: P, pool: M, out: *mut M) -> i32;
    }

    #[link(name = "VideoToolbox", kind = "framework")]
    unsafe extern "C" {
        static kVTDecompressionPropertyKey_RealTime: P;
        static kVTPixelTransferPropertyKey_DestinationYCbCrMatrix: P;
        static kVTPixelTransferPropertyKey_DestinationColorPrimaries: P;
        static kVTPixelTransferPropertyKey_DestinationTransferFunction: P;
        static kVTPixelRotationPropertyKey_Rotation: P;
        static kVTRotation_CW90: P;
        static kVTRotation_180: P;
        static kVTRotation_CCW90: P;
        fn VTDecompressionSessionCreate(a: P, format: P, spec: P, attrs: P, cb: *const Callback, out: *mut M) -> i32;
        fn VTDecompressionSessionDecodeFrame(s: M, sample: P, flags: u32, refcon: M, out: *mut u32) -> i32;
        fn VTDecompressionSessionInvalidate(s: M);
        fn VTSessionSetProperty(s: M, k: P, v: P) -> i32;
        fn VTPixelTransferSessionCreate(a: P, out: *mut M) -> i32;
        fn VTPixelTransferSessionTransferImage(s: M, from: M, to: M) -> i32;
        fn VTPixelTransferSessionInvalidate(s: M);
        fn VTPixelRotationSessionCreate(a: P, out: *mut M) -> i32;
        fn VTPixelRotationSessionRotateImage(s: M, from: M, to: M) -> i32;
        fn VTPixelRotationSessionInvalidate(s: M);
    }

    /// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange`, the one format gpui
    /// draws.
    const FORMAT: u32 = u32::from_be_bytes(*b"420f");
    /// `kCFNumberSInt32Type`.
    const SINT32: isize = 3;

    /// One owned Core Foundation reference, released when dropped.
    struct Cf(P);

    impl Drop for Cf {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the reference this owns.
                unsafe { CFRelease(self.0) }
            }
        }
    }

    fn number(n: i32) -> Cf {
        // SAFETY: a plain number, copied.
        Cf(unsafe { CFNumberCreate(null(), SINT32, &n as *const i32 as P) })
    }

    fn dict(keys: &[P], values: &[P]) -> Cf {
        // SAFETY: equal lengths, CF objects or CF constants; the dictionary
        // retains what it holds.
        Cf(unsafe {
            CFDictionaryCreate(
                null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            )
        })
    }

    /// What gpui draws: 420f, on an IOSurface, Metal can read. With a size,
    /// for a pool.
    fn buffer_attrs(size: Option<(usize, usize)>) -> Cf {
        let format = number(FORMAT as i32);
        let surface = dict(&[], &[]);
        // SAFETY: CoreVideo's constant keys.
        let mut keys = unsafe {
            vec![kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey]
        };
        // SAFETY: as above.
        let mut values = vec![format.0, surface.0, unsafe { kCFBooleanTrue }];
        let sizes = size.map(|(w, h)| (number(w as i32), number(h as i32)));
        if let Some((w, h)) = &sizes {
            // SAFETY: as above.
            keys.extend(unsafe { [kCVPixelBufferWidthKey, kCVPixelBufferHeightKey] });
            values.extend([w.0, h.0]);
        }
        dict(&keys, &values)
    }

    /// Pixel buffers of one size, reused once gpui has let them go.
    struct Pool {
        pool: M,
        size: (usize, usize),
    }

    impl Pool {
        fn new(size: (usize, usize)) -> Result<Pool, String> {
            let attrs = buffer_attrs(Some(size));
            let mut pool = null_mut();
            // SAFETY: valid attributes; `pool` receives a +1 reference.
            let r = unsafe { CVPixelBufferPoolCreate(null(), null(), attrs.0, &mut pool) };
            if r != 0 || pool.is_null() {
                return Err(format!("no buffers for the picture ({r})"));
            }
            Ok(Pool { pool, size })
        }

        /// A buffer, +1.
        fn take(&self) -> Result<M, String> {
            let mut out = null_mut();
            // SAFETY: a live pool; `out` receives a +1 reference.
            let r = unsafe { CVPixelBufferPoolCreatePixelBuffer(null(), self.pool, &mut out) };
            if r != 0 || out.is_null() {
                return Err(format!("no buffer for the picture ({r})"));
            }
            Ok(out)
        }
    }

    impl Drop for Pool {
        fn drop(&mut self) {
            // SAFETY: the reference this owns.
            unsafe { CFRelease(self.pool) }
        }
    }

    /// A pool of `size`, made again when the size changed.
    fn pool_of(pool: &mut Option<Pool>, size: (usize, usize)) -> Result<&Pool, String> {
        if pool.as_ref().is_none_or(|p| p.size != size) {
            *pool = Some(Pool::new(size)?);
        }
        Ok(pool.as_ref().expect("just made"))
    }

    /// Where the decoder's callback puts its picture.
    type Slot = Result<M, i32>;

    extern "C" fn decoded(_: M, slot: M, status: i32, _: u32, image: M, _: CMTime, _: CMTime) {
        // SAFETY: `slot` is the `Slot` `decode` passed, alive for the call: a
        // synchronous decode calls back before it returns.
        let slot = unsafe { &mut *(slot as *mut Slot) };
        *slot = if status == 0 && !image.is_null() {
            // SAFETY: a live image the decoder gives; retained to keep.
            unsafe { CFRetain(image) };
            Ok(image)
        } else {
            Err(status)
        };
    }

    /// See the module docs. One per pane, on the thread its pictures come on.
    pub struct Decoder {
        session: M,
        format: P,
        sets: Vec<Vec<u8>>,
        transfer: M,
        /// The color setting `transfer` was made with.
        transfer_p3: bool,
        rotation: M,
        rotation_turn: u16,
        colors: Option<Pool>,
        turned: Option<Pool>,
        /// The last picture after the color step, before the turn: turned
        /// again when the device is ([`Decoder::again`]).
        last: M,
    }

    // SAFETY: VideoToolbox's sessions may be used from any one thread at a
    // time, and a `Decoder` is only ever used through `&mut`.
    unsafe impl Send for Decoder {}

    impl Default for Decoder {
        fn default() -> Self {
            Decoder {
                session: null_mut(),
                format: null(),
                sets: Vec::new(),
                transfer: null_mut(),
                transfer_p3: false,
                rotation: null_mut(),
                rotation_turn: 0,
                colors: None,
                turned: None,
                last: null_mut(),
            }
        }
    }

    impl Decoder {
        /// A decoder with no session yet: the first keyframe makes one. The
        /// one name for it on every platform.
        pub fn new() -> Self {
            Self::default()
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            self.end_session();
            // SAFETY: the sessions and the buffer this holds.
            unsafe {
                if !self.last.is_null() {
                    CFRelease(self.last);
                }
                if !self.transfer.is_null() {
                    VTPixelTransferSessionInvalidate(self.transfer);
                    CFRelease(self.transfer);
                }
                if !self.rotation.is_null() {
                    VTPixelRotationSessionInvalidate(self.rotation);
                    CFRelease(self.rotation);
                }
            }
        }
    }

    /// The NAL units of an Annex B access unit.
    pub(super) fn nal_units(data: &[u8]) -> Vec<&[u8]> {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                let from = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
                starts.push((from, i + 3));
                i += 3;
            } else {
                i += 1;
            }
        }
        (0..starts.len()).map(|n| &data[starts[n].1..starts.get(n + 1).map_or(data.len(), |s| s.0)]).collect()
    }

    impl Decoder {
        fn end_session(&mut self) {
            // SAFETY: what this made, once.
            unsafe {
                if !self.session.is_null() {
                    VTDecompressionSessionInvalidate(self.session);
                    CFRelease(self.session);
                    self.session = null_mut();
                }
                if !self.format.is_null() {
                    CFRelease(self.format);
                    self.format = null();
                }
            }
        }

        fn start_session(&mut self, sets: Vec<Vec<u8>>) -> Result<(), String> {
            self.end_session();
            let (pointers, sizes): (Vec<*const u8>, Vec<usize>) = sets.iter().map(|s| (s.as_ptr(), s.len())).unzip();
            // SAFETY: `sets` outlives the call; `format` receives +1.
            let r = unsafe {
                CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    null(),
                    pointers.len(),
                    pointers.as_ptr(),
                    sizes.as_ptr(),
                    4,
                    &mut self.format,
                )
            };
            if r != 0 {
                return Err(format!("the video's parameters didn't read ({r})"));
            }
            let callback = Callback { f: decoded, refcon: null_mut() };
            let attrs = buffer_attrs(None);
            // SAFETY: a live format; `session` receives +1. The callback
            // record is copied by the call.
            let r = unsafe { VTDecompressionSessionCreate(null(), self.format, null(), attrs.0, &callback, &mut self.session) };
            if r != 0 {
                self.session = null_mut();
                return Err(format!("no video decoder ({r})"));
            }
            // SAFETY: a live session, a constant key and value.
            unsafe { VTSessionSetProperty(self.session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue) };
            self.sets = sets;
            Ok(())
        }

        /// One picture in, one frame to draw out, with its size in pixels as
        /// drawn. `turn` is degrees clockwise to turn it; `p3` takes the
        /// colors back to Display P3 (Xcode 27).
        pub fn decode(&mut self, picture: &[u8], turn: u16, p3: bool) -> Result<Shown, String> {
            let (mut sets, mut data) = (Vec::new(), Vec::with_capacity(picture.len() + 16));
            for nal in nal_units(picture) {
                match nal.first().map(|b| b & 31) {
                    None => {}
                    Some(7 | 8) => sets.push(nal.to_vec()),
                    Some(_) => {
                        data.extend((nal.len() as u32).to_be_bytes());
                        data.extend_from_slice(nal);
                    }
                }
            }
            if !sets.is_empty() && sets != self.sets {
                self.start_session(sets)?;
            }
            if self.session.is_null() {
                return Err("waiting for a picture that starts the video".into());
            }
            if data.is_empty() {
                return Err("a picture with nothing to show".into());
            }
            let image = self.decode_frame(&data)?;
            let image = Cf(image);
            let colored = self.color(image.0 as M, p3)?;
            // SAFETY: a live buffer, kept with a reference of its own; the one
            // it replaces is let go.
            unsafe {
                CFRetain(colored);
                if !self.last.is_null() {
                    CFRelease(self.last);
                }
            }
            self.last = colored;
            self.show(colored, turn)
        }

        /// The last picture again, turned `turn` degrees: the device turned
        /// and nothing on its screen moved, so no new picture comes (an
        /// iPhone's home screen doesn't rotate). `None` before any picture.
        pub fn again(&mut self, turn: u16) -> Option<Result<Shown, String>> {
            if self.last.is_null() {
                return None;
            }
            // SAFETY: a live buffer; the reference is the one `show` takes.
            unsafe { CFRetain(self.last) };
            Some(self.show(self.last, turn))
        }

        /// `colored` (+1, taken) turned and wrapped to draw.
        fn show(&mut self, colored: M, turn: u16) -> Result<Shown, String> {
            let shown = if turn.is_multiple_of(360) { colored } else { self.turn(colored, turn)? };
            // SAFETY: a live pixel buffer.
            let size = unsafe { (CVPixelBufferGetWidth(shown) as u32, CVPixelBufferGetHeight(shown) as u32) };
            // SAFETY: `shown` is a +1 buffer in 420f, handed over.
            let frame = unsafe { Frame::from_pixel_buffer(shown) }.ok_or("the picture isn't in a format that draws")?;
            Ok((frame, size))
        }

        /// The decoded picture, +1.
        fn decode_frame(&mut self, data: &[u8]) -> Result<P, String> {
            let len = data.len();
            let (mut block, mut sample) = (null(), null());
            // SAFETY: the block owns a copy of `data`; both are released here.
            unsafe {
                let r = CMBlockBufferCreateWithMemoryBlock(null(), null_mut(), len, null(), null(), 0, len, 1, &mut block);
                if r != 0 {
                    return Err(format!("no room for the picture ({r})"));
                }
                let block = Cf(block);
                CMBlockBufferReplaceDataBytes(data.as_ptr(), block.0, 0, len);
                let r = CMSampleBufferCreateReady(null(), block.0, self.format, 1, 0, null(), 1, &len, &mut sample);
                if r != 0 {
                    return Err(format!("the picture didn't wrap ({r})"));
                }
                let sample = Cf(sample);
                let mut slot: Slot = Err(-1);
                let r = VTDecompressionSessionDecodeFrame(self.session, sample.0, 0, &mut slot as *mut Slot as M, null_mut());
                if r != 0 {
                    return Err(format!("the picture didn't decode ({r})"));
                }
                slot.map(|m| m as P).map_err(|e| format!("the picture didn't decode ({e})"))
            }
        }

        /// `image` in BT.601 (and P3 with `p3`), in a pooled buffer, +1.
        fn color(&mut self, image: M, p3: bool) -> Result<M, String> {
            // SAFETY: sessions this owns; constant keys and values.
            unsafe {
                if !self.transfer.is_null() && self.transfer_p3 != p3 {
                    VTPixelTransferSessionInvalidate(self.transfer);
                    CFRelease(self.transfer);
                    self.transfer = null_mut();
                }
                if self.transfer.is_null() {
                    let r = VTPixelTransferSessionCreate(null(), &mut self.transfer);
                    if r != 0 {
                        self.transfer = null_mut();
                        return Err(format!("no color step ({r})"));
                    }
                    VTSessionSetProperty(
                        self.transfer,
                        kVTPixelTransferPropertyKey_DestinationYCbCrMatrix,
                        kCVImageBufferYCbCrMatrix_ITU_R_601_4,
                    );
                    if p3 {
                        VTSessionSetProperty(
                            self.transfer,
                            kVTPixelTransferPropertyKey_DestinationColorPrimaries,
                            kCVImageBufferColorPrimaries_P3_D65,
                        );
                        VTSessionSetProperty(
                            self.transfer,
                            kVTPixelTransferPropertyKey_DestinationTransferFunction,
                            kCVImageBufferTransferFunction_sRGB,
                        );
                    }
                    self.transfer_p3 = p3;
                }
                let size = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image));
                let out = pool_of(&mut self.colors, size)?.take()?;
                let r = VTPixelTransferSessionTransferImage(self.transfer, image, out);
                if r != 0 {
                    CFRelease(out);
                    return Err(format!("the color step failed ({r})"));
                }
                Ok(out)
            }
        }

        /// `image` (+1, taken) turned `turn` degrees clockwise, +1.
        fn turn(&mut self, image: M, turn: u16) -> Result<M, String> {
            let image = Cf(image);
            // SAFETY: a session this owns; constant keys and values.
            unsafe {
                if self.rotation.is_null() || self.rotation_turn != turn {
                    if self.rotation.is_null() {
                        let r = VTPixelRotationSessionCreate(null(), &mut self.rotation);
                        if r != 0 {
                            self.rotation = null_mut();
                            return Err(format!("no turning step ({r})"));
                        }
                    }
                    let how = match turn % 360 {
                        90 => kVTRotation_CW90,
                        180 => kVTRotation_180,
                        _ => kVTRotation_CCW90,
                    };
                    VTSessionSetProperty(self.rotation, kVTPixelRotationPropertyKey_Rotation, how);
                    self.rotation_turn = turn;
                }
                let (w, h) = (CVPixelBufferGetWidth(image.0 as M), CVPixelBufferGetHeight(image.0 as M));
                let size = if turn % 180 == 90 { (h, w) } else { (w, h) };
                let out = pool_of(&mut self.turned, size)?.take()?;
                let r = VTPixelRotationSessionRotateImage(self.rotation, image.0 as M, out);
                if r != 0 {
                    CFRelease(out);
                    return Err(format!("the picture didn't turn ({r})"));
                }
                Ok(out)
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::imp::nal_units;
    use super::*;

    #[test]
    fn an_access_unit_splits_into_its_nal_units_whichever_start_code() {
        let au = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 5];
        assert_eq!(nal_units(&au), [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 4, 5]]);
        assert!(nal_units(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn a_picture_before_any_keyframe_waits_for_one() {
        let mut d = Decoder::default();
        let err = d.decode(&[0, 0, 0, 1, 0x41, 1, 2, 3], 0, false).err().unwrap();
        assert!(err.contains("waiting"), "{err}");
    }
}

/// Against a real simulator, opt in: `SHELBI_LIVE_SIM_SOCK=<its host's sock>
/// cargo test live_simulator -- --ignored --nocapture`. It watches, decodes,
/// taps, swipes, pinches, types, rotates and stops watching, through the same
/// link, model and decoder a pane uses, and prints what it measured.
#[cfg(all(test, target_os = "macos"))]
mod live {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use shelbi_app::sim_pane::link::{LinkEvent, SimLink};
    use shelbi_app::sim_pane::{Area, Heard, SimPaneModel};
    use shelbi_proto::sim::{ClientMessage, Codec, SimInput, SimOrientation};
    use shelbi_state::simulators::SimPlatform;

    use super::Decoder;

    struct Live {
        model: SimPaneModel,
        link: SimLink,
        rx: mpsc::Receiver<(LinkEvent, Instant)>,
        decoder: Decoder,
        decoded: Vec<(u32, u32)>,
        pictures: usize,
        last_picture: Option<Instant>,
        done: Vec<(u64, String)>,
        refused: Vec<(u64, String)>,
    }

    impl Live {
        fn pump(&mut self, for_: Duration) {
            let until = Instant::now() + for_;
            while let Ok((event, at)) = self.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                let was = self.model.screen().map_or(0, |s| s.turn);
                match &event {
                    LinkEvent::Done { seq, skipped } => self.done.push((*seq, skipped.clone())),
                    LinkEvent::Refused { seq, error } => self.refused.push((*seq, error.clone())),
                    // As a pane does: turned, the last picture turns.
                    LinkEvent::Status(status) => {
                        let now = status.screen.map_or(0, |s| s.turn);
                        if now != was {
                            if let Some(Ok((_, size))) = self.decoder.again(now) {
                                self.decoded.push(size);
                            }
                        }
                    }
                    _ => {}
                }
                if let Heard::Picture(p) = self.model.hear(event, at) {
                    self.pictures += 1;
                    self.last_picture = Some(at);
                    if p.codec == Codec::H264 {
                        let turn = self.model.screen().map_or(0, |s| s.turn);
                        match self.decoder.decode(&p.bytes, turn, false) {
                            Ok((_, size)) => self.decoded.push(size),
                            Err(why) => println!("undecoded: {why}"),
                        }
                    }
                }
                if Instant::now() >= until {
                    break;
                }
            }
        }

        fn send(&mut self, m: Option<ClientMessage>) -> u64 {
            let m = m.expect("the model sends it");
            let seq = match &m {
                ClientMessage::Input { seq, .. } => *seq,
                _ => 0,
            };
            self.link.send(m);
            seq
        }

        /// Wait until no picture has come for `quiet`.
        fn settle(&mut self, quiet: Duration) {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until {
                self.pump(Duration::from_millis(20));
                if self.last_picture.is_none_or(|at| at.elapsed() >= quiet) {
                    return;
                }
            }
        }

        /// Send `m` once the screen is still, and how long until the next
        /// picture after it.
        fn delay(&mut self, m: Option<ClientMessage>) -> Option<Duration> {
            self.settle(Duration::from_millis(300));
            let sent = Instant::now();
            self.send(m);
            let until = sent + Duration::from_secs(3);
            while Instant::now() < until {
                self.pump(Duration::from_millis(5));
                if let Some(at) = self.last_picture.filter(|at| *at > sent) {
                    return Some(at - sent);
                }
            }
            None
        }

        fn area(&self) -> Area {
            let s = self.model.screen().expect("running");
            Area::new(0.0, 0.0, s.width, s.height)
        }
    }

    #[test]
    #[ignore = "needs a running simulator: SHELBI_LIVE_SIM_SOCK"]
    fn live_simulator() {
        let sock = std::env::var("SHELBI_LIVE_SIM_SOCK").expect("SHELBI_LIVE_SIM_SOCK");
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let link = SimLink::connect(
            std::path::Path::new(&sock),
            "live-test",
            Box::new(move |e| {
                let _ = tx.lock().unwrap().send((e, Instant::now()));
            }),
        )
        .expect("link");
        let mut l = Live {
            model: SimPaneModel::default(),
            link,
            rx,
            decoder: Decoder::default(),
            decoded: Vec::new(),
            pictures: 0,
            last_picture: None,
            done: Vec::new(),
            refused: Vec::new(),
        };
        l.pump(Duration::from_secs(2));
        let status = l.model.status().cloned().expect("a status");
        println!("held at the start: {:?}", l.model.held());
        println!("status: {status:?}");
        let screen = l.model.screen().expect("running with a screen");
        assert!(l.model.takes_input(), "{:?}", l.model.why_limited());
        let android = SimPlatform::of(&status.os) == SimPlatform::Android;

        // Watching: the first picture decodes, in proportion.
        let watch = l.model.gate.drawn(Instant::now(), 1.0);
        l.send(watch);
        l.pump(Duration::from_secs(2));
        let first = *l.decoded.first().expect("a decoded picture");
        println!("first picture {first:?}, screen {}x{} @{}x", screen.width, screen.height, screen.scale);
        let (want, got) = (screen.width / screen.height, first.0 as f64 / first.1 as f64);
        assert!((want - got).abs() < 0.02, "in proportion: {want} vs {got}");

        // Swipe left on the home screen, which pages it: the delay to the
        // next picture.
        let area = l.area();
        let mut delays = Vec::new();
        for _ in 0..5 {
            let (y, from, to) = (area.h * 0.5, area.w * 0.8, area.w * 0.2);
            let down = l.model.press(area, (from, y), false);
            let d = l.delay(down);
            for step in 1..=6 {
                let x = from + (to - from) * step as f64 / 6.0;
                let m = l.model.drag(area, (x, y));
                l.send(m);
                l.pump(Duration::from_millis(16));
            }
            let up = l.model.release(area, (to, y));
            l.send(up);
            l.pump(Duration::from_millis(600));
            delays.extend(d);
            // And back.
            let down = l.model.press(area, (to, y), false);
            l.send(down);
            for step in 1..=6 {
                let x = to + (from - to) * step as f64 / 6.0;
                let m = l.model.drag(area, (x, y));
                l.send(m);
                l.pump(Duration::from_millis(16));
            }
            let up = l.model.release(area, (from, y));
            l.send(up);
            l.pump(Duration::from_millis(600));
        }
        delays.sort();
        println!("touch-down to next picture: {delays:?}");

        // Home, a tap, a pinch, typing (with an emoji it can't type), dark
        // and light, a text size.
        let seqs = [
            {
                let m = l.model.button(shelbi_proto::sim::SimButton::Home);
                l.send(m)
            },
            {
                let tap_down = l.model.press(area, (area.w / 2.0, area.h * 0.9), false);
                l.send(tap_down);
                let up = l.model.release(area, (area.w / 2.0, area.h * 0.9));
                l.send(up)
            },
            {
                let start = l.model.press(area, (area.w * 0.6, area.h * 0.5), true);
                let moved = l.model.drag(area, (area.w * 0.8, area.h * 0.5));
                assert_eq!((start.is_some(), moved.is_some()), (android, android), "live on Android only");
                for m in [start, moved].into_iter().flatten() {
                    l.send(Some(m));
                }
                let pinch = l.model.release(area, (area.w * 0.8, area.h * 0.5));
                l.send(pinch)
            },
            {
                let m = l.model.key(SimInput::Text { text: "hi".into() });
                l.send(m)
            },
            {
                let m = l.model.paste("ok🙂");
                l.send(m)
            },
            {
                let m = l.model.appearance(true);
                l.send(m)
            },
            {
                let m = l.model.appearance(false);
                l.send(m)
            },
            {
                let m = l.model.text_size(shelbi_proto::sim::SimTextSize::Large);
                l.send(m)
            },
        ];
        l.pump(Duration::from_secs(4));
        println!("done: {:?}", l.done);
        println!("refused: {:?}", l.refused);
        for seq in seqs {
            assert!(l.done.iter().any(|(s, _)| *s == seq), "seq {seq} done");
        }
        let named = l.done.iter().any(|(_, skipped)| skipped.contains('🙂'));
        assert_eq!(named, !android, "an iOS keyboard has no emoji, and Android's is pasted");

        // Rotate left, from however it is held: the pictures turn with it.
        // Then right, back to where it was.
        for right in [false, true] {
            let held = l.model.held();
            let before = *l.decoded.last().unwrap();
            let rotate = l.model.rotate(right);
            l.send(rotate);
            l.pump(Duration::from_secs(4));
            let after = *l.decoded.last().unwrap();
            let want = if right { held.right() } else { held.left() };
            println!("rotated {held:?} -> {:?}: {before:?} -> {after:?}", l.model.held());
            assert_eq!(l.model.held(), want);
            let wide = |o: SimOrientation| matches!(o, SimOrientation::LandscapeLeft | SimOrientation::LandscapeRight);
            assert_eq!(after.0 > after.1, wide(want), "the picture is the shape it is held");
        }
        // Left upright for the next run.
        while l.model.held() != SimOrientation::Portrait {
            let m = l.model.rotate(true);
            l.send(m);
            l.pump(Duration::from_secs(3));
        }

        // Unwatch: no more pictures.
        l.link.send(ClientMessage::Unwatch);
        l.pump(Duration::from_millis(500));
        let count = l.pictures;
        l.pump(Duration::from_secs(2));
        println!("pictures after unwatching: {}", l.pictures - count);
        assert_eq!(l.pictures, count, "nothing comes unwatched");
    }
}
