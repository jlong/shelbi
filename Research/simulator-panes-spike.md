# Simulator panes spike

**Go for iOS, on `idb_companion` 1.8.0.** It streams H.264 with no window open and takes touch, typing, Home and rotation on both Xcode 27.2 and 26.2. The delay from a tap to a frame ready to draw is about 30 ms, against a target of 100 ms. It uses no CPU when nobody watches.

**Android is not proven.** Its tools aren't installed on either Mac, so nothing was run. From the documentation and source, scrcpy's server is the better choice. Measure it before starting `sim-android`.

Run on 2026-12-29 for `sim-spike`. Plan: `Plans/simulator-panes.md`.

## Recommendation

| | Build on | Why |
|---|---|---|
| iOS | `idb_companion`, run and owned by `shelbi-sim` | Everything asked for works on both Xcode versions. Meta tracks Apple's changes, including the new touch path in Xcode 27. MIT licensed |
| Android | scrcpy's server over `adb` (not measured) | Sends H.264, so the pane's decoder is shared. Also works for real phones. Apache 2.0 |

Keep the iOS backend behind a small interface. Reading the screen directly through Apple's private frameworks also works on both versions, and is faster with better color (below). It has no input path of its own in this spike, and we would have to repair it with each Xcode. It is the fallback, not the start.

## Measurements

Measured with a test app that flips between black and white on touch, on an iPhone 17 simulator (1206 x 2622) with no window open.

- **Xcode 27.2**: the hub, an M4 with 32 GB, iOS 27.2. Other work kept its load average between 400 and 550.
- **Xcode 26.2**: mac2, an M2 with 16 GB, iOS 26.3. The load average was between 7 and 145.

### Delay from tap to picture

| | Xcode 27.2 | Xcode 26.2 |
|---|---|---|
| idb: tap sent to frame decoded and ready to paint, median | 26 to 29 ms (3 runs, 70 taps) | 26 to 35 ms (3 runs, 80 taps) |
| Same, slowest tenth starts at | 31 to 34 ms | 28 to 38 ms |
| idb: the first tap on a new connection, worst seen | 1319 ms | 336 ms |
| Direct: tap sent through idb to new pixels in the screen's memory, median | 10.6 ms (19 taps) | 10.6 ms (19 taps) |

How: the probe notes the time, sends a touch-down, and waits for a decoded frame whose center changed. The time includes decoding and the color step.

**Not included:** gpui's own drawing and the display's refresh. Expect up to one or two more refreshes (8 to 33 ms at 60 Hz). That is an estimate, not a measurement.

### CPU

Percent of one core, from CPU time used over 6 seconds, with a fresh companion.

| | Companion | Video encoder | Probe and decoder |
|---|---|---|---|
| **Xcode 27.2 (M4)** | | | |
| Nobody watching, still or moving | 0.0 | 0.0 | none |
| Watching, still | 0.0 | 0.0 | 0.0 |
| Watching, moving, full size (60 fps, 6.8 Mbit/s) | 9.4 | 4.6 | 11.9 + 4.5 |
| Watching, moving, half size (58 fps, 3.3 Mbit/s) | 8.6 | 3.5 | 7.9 + 3.3 |
| **Xcode 26.2 (M2)** | | | |
| Nobody watching, still or moving | 0.0 | 0.0 | none |
| Watching, still | 0.5 | 0.0 | 0.0 |
| Watching, moving, full size (60 fps, 7.6 Mbit/s) | 14.9 | 11.0 | 18.2 + 8.8 |
| Watching, moving, half size (60 fps, 3.3 Mbit/s) | 14.6 | 10.4 | 15.9 + 10.2 |

- The encoder and decoder are system processes shared by every app, so those columns could include other work. They read 0.0 with no stream open.
- The simulator itself uses CPU whether or not anyone watches: about 0.5% still and 9% moving on the M4. On mac2 it was between 3% and 33% soon after it started.
- Reading directly used 0.9% (M4) and 1.3% (M2) to follow every frame, and 4.4% and 5.3% with conversion to the format gpui draws. That is with no video encoding.

### Memory

| | Xcode 27.2 | Xcode 26.2 |
|---|---|---|
| One simulator, all its processes | 2.9 GB | 5.1 GB |
| Companion, idle / streaming | 10 / 34 MB | 9 / 33 MB |
| Video encoder while streaming at full size | 127 MB | 120 MB |

This is the sum of each process's memory footprint, for a fresh device running one tiny app. A real app adds to it.

## What works

| | Xcode 27.2 | Xcode 26.2 |
|---|---|---|
| H.264 with no window | Yes | Yes |
| Tap, swipe, drag following a pointer | Yes | Yes |
| Pinch | Yes, as a ready-made gesture | Same |
| Typing, including `ö` | Yes | Yes |
| Delete key | Not confirmed (see below) | Yes |
| Cmd+A | Yes | Not tried |
| Home | Yes | Yes |
| Rotate | Yes. The video changes shape. **The open input stream ends** | Yes. **The video stays upright**, and touches stay in upright positions |
| Two input streams at once | The second waits until the first closes | Not tried |
| Paste (`simctl pbcopy`, then Cmd+V) | **No** | Not tried |
| Light and dark, text size (`simctl ui`) | Accepted | Not tried |
| Colors through idb | **Slightly wrong** | Right |
| Colors read directly | Right | Right |

Delete was sent on Xcode 27.2 and the app reported a change, but I only confirmed the shortened text on 26.2.

### Drawing in gpui: proven

Frames from both simulators were decoded and drawn by gpui 0.3.9 with `Window::paint_surface`, in an offscreen window, and the pixels were read back. The decoder gives full-range bi-planar 420 in GPU memory, which gpui accepts as it is. Hardware decoding takes about 3 to 4 ms a frame at full size.

It was not shown in a live window or in Shelbi's own app.

### Colors need one extra step

gpui always converts with BT.601. The stream is BT.709. Drawn as it arrives, pure red comes out as (234, 0, 3). One `VTPixelTransferSession` step fixes this and costs 2.6 ms (M4) to 4 ms (M2) a frame at full size. On Xcode 26.2 the test colors were then right to within 3 of 255.

On Xcode 27.2 that isn't enough. The screen's memory is marked Display P3 although its pixels are sRGB. idb's screenshots allow for this and its video doesn't. Whites, greys and an orange come out right with a second setting (`p3` in the code), but pure red shows as (197, 9, 0) and pure green as (99, 232, 0). The proper fix is in idb. It would be a small change to propose to them. I haven't contacted them.

## Things that will bite

1. **A client that dies without sending `stop` leaves idb encoding for good.** I measured 6 to 9% of a core in the companion minutes later. A clean stop returns it to 0.0.
2. **An open input stream blocks every other one.** A pane that holds one would block an agent's `shelbi sim tap`.
3. **After a rotation on Xcode 27.2, the input stream fails** with "Simulator display changed during the operation". A new stream works at once, and takes sideways positions.
4. **On Xcode 26.2 the client must turn the picture and the touches itself.** Measured, for a 402 x 874 device: with idb's orientation 3, a touch at sideways (x, y) is sent as (402 - y, x). With orientation 2 it is (y, 874 - x).
5. **The first touch is slow**, up to 1.3 s on the busy hub. Send something harmless when the pane opens.
6. **Paste asks iOS for permission.** The log said "Paste requires user authorization. Prompting...", no prompt appeared, and nothing was pasted. Typing the text works for characters on the keyboard layout. Emoji need another way.
7. **Live pinch isn't in idb's interface.** A touch event carries one point. Option-drag can only send a finished pinch.
8. **The first frame after connecting can have the old shape** when the device is sideways on Xcode 27.2. Follow the size in each keyframe.

## The commands and calls that worked

```sh
xcrun simctl create shelbi-spike-hub "iPhone 17" com.apple.CoreSimulator.SimRuntime.iOS-27-2
xcrun simctl boot <udid>            # opens no window
xcrun simctl bootstatus <udid> -b
idb_companion --udid <udid> --grpc-domain-sock <path>.sock --log-level info --only simulator
```

Then over gRPC on that socket, from `proto/idb.proto` at v1.8.0:

- `video_stream`: send `Start { format: H264 }`, read frames, send `Stop`. Leave `fps` at 0, so frames come only when the screen changes. `scale_factor: 0.5` halves the size. Each message is one whole H.264 frame in Annex B form, with the parameter sets on every keyframe.
- `hid`: one stream held open. A touch is `press { touch { point }, DOWN }`, repeated `DOWN` to move, then `UP`. Positions are in points. Also `text`, `key`, `button { HOME }`, `pinch`, `swipe` and `orientation`.

## Android (not measured)

Neither Mac has `adb`, the emulator or scrcpy. This is from documentation and source only.

| | scrcpy server 5.2 | Emulator gRPC |
|---|---|---|
| Picture | H.264, H.265, AV1, VP8 or VP9, encoded on the device | Whole images, one per new frame |
| Still screen | Android sends frames on change, and scrcpy sets the encoder to repeat the last one after 100 ms | New images only on change |
| Input | Touch and keys, on its control socket | `sendTouch`, `sendKey`, `setClipboard` |
| Real phones | Yes, Android 5 and later | No |
| Stability | The protocol changes between versions, so pin server and client together | Marked experimental in its own file |
| Delay | Its README claims 35 to 70 ms, on real devices | Unknown |
| License | Apache 2.0 | Ships with Google's emulator, under the SDK license |

- The crash the plan mentions is real: `streamScreenshot` with shared memory on Apple Silicon, [issue 537802959](https://issuetracker.google.com/issues/537802959). Google lists the fix under emulator 37.2.12 (October 2026).
- The gRPC file I read is an old public copy (`studio-master-dev`). The installed emulator has the current one.
- I expect the emulator to encode video in software, which would make scrcpy's CPU use there the main thing to measure. I haven't confirmed that.
- Google's emulator page does say the `emulator` tool is deprecated. `android emulator start` is in the new Android CLI.

**To settle it:** install the tools and accept Google's license yourself. The measurements above can then be repeated in about the same way.

## Installing the pieces

| Piece | Version | License | SHA-256 |
|---|---|---|---|
| `idb-companion.macos-arm64.tar.gz` | 1.8.0 (2026-11-30) | MIT | `0c6712efea15926e163160bce2295c02a01dd26b2e488089536e2f18028c4c3a` |
| `scrcpy-server-v5.2` (not downloaded) | 5.2 (2026-12-22) | Apache 2.0 | `24c077cb675b72adfa759e9d46a561585201a999fba172e196de85c71aae7e56` (from GitHub) |

- Download from `https://github.com/facebook/idb/releases/download/v1.8.0/`. It is 32 MB, and 115 MB unpacked. It ran from a plain folder on both Macs, with no Homebrew and no Python.
- Keep the `Resources` folder beside the binary. `sim-video` and `idb-repl` weren't needed.
- **Apple Silicon only**, macOS 15 and later. idb's Homebrew formula asks for Xcode 26.0 or later.
- The binary has only an ad-hoc signature, not a Developer ID. It ran when fetched with `curl`. A browser download would be quarantined, which I didn't test.

## What should change in the plan

1. **`shelbi-sim` is the only client of its companion**, for panes and for `shelbi sim tap` alike. It starts the companion as its own child, always sends `stop`, and replaces a companion left over from a crash.
2. **Add a color step** to the pane's drawing, and decide whether to propose the P3 fix to idb.
3. **Handle rotation per Xcode version**: reopen input on 27, turn picture and touches on 26. Test both.
4. **Paste** becomes "type the text", until the permission prompt is understood. Emoji are an open question for `sim-pane`.
5. **Option-drag pinch** sends a finished pinch, or waits for a change in idb.
6. **Say what is supported**: Apple Silicon, macOS 15, Xcode 26 and later. Offer screenshots otherwise.
7. **Limits**: count 3 to 5 GB for each iOS simulator. The suggested 2 is too many for a 16 GB Mac that is also building, and a 7 GB machine shouldn't run one.
8. **Half size is a good first step down on slow links**: under half the data on both Macs.
9. **Split Android's go or no-go from this one.** `sim-android` starts with its own short measurement.
10. **Keep "always encoded video"**. It costs about 15 to 25 ms over reading directly, well inside the target, and serves other machines too.

## Not tested

- A live pane in Shelbi's app, and delay as seen on a display
- Video over SSH
- More than one simulator or viewer at a time
- iPads, older iOS versions, the lock button, scroll wheel
- Sending touch without idb

## Prototype code

This is spike code: it leaks small objects and stops on errors. The gRPC client needs `tonic`, `tonic-prost`, `prost`, `tokio`, `tokio-stream`, `hyper-util`, `tower`, and idb's `proto/idb.proto`. The build script must turn off tonic's own transport helpers, because idb has a call named `connect` that clashes with theirs:

```rust
fn main() { tonic_prost_build::configure().build_server(false).build_transport(false).compile_protos(&["proto/idb.proto"], &["proto"]).unwrap(); }
```

### Decode H.264 and fix the colors (`vt.rs`)

```rust
//! H.264 Annex B access unit -> CVPixelBuffer in 420f (what gpui's paint_surface takes).
use std::ffi::c_void;
use std::ptr::{null, null_mut};
type P = *const c_void; type M = *mut c_void;
#[repr(C)] #[derive(Clone, Copy)] pub struct CMTime { value: i64, scale: i32, flags: u32, epoch: i64 }
#[repr(C)] struct Callback { f: extern "C" fn(M, M, i32, u32, M, CMTime, CMTime), refcon: M }
#[link(name = "CoreFoundation", kind = "framework")] extern "C" {
  static kCFTypeDictionaryKeyCallBacks: c_void; static kCFTypeDictionaryValueCallBacks: c_void; static kCFBooleanTrue: P;
  fn CFDictionaryCreate(a: P, k: *const P, v: *const P, n: isize, kc: P, vc: P) -> P;
  fn CFNumberCreate(a: P, t: isize, v: P) -> P; fn CFRetain(o: P) -> P; fn CFRelease(o: P); fn CFEqual(a: P, b: P) -> u8; }
#[link(name = "CoreMedia", kind = "framework")] extern "C" {
  fn CMVideoFormatDescriptionCreateFromH264ParameterSets(a: P, n: usize, ps: *const *const u8, sz: *const usize, hl: i32, out: *mut P) -> i32;
  fn CMBlockBufferCreateWithMemoryBlock(a: P, mem: P, len: usize, ba: P, cs: P, off: usize, dl: usize, fl: u32, out: *mut P) -> i32;
  fn CMBlockBufferReplaceDataBytes(s: *const u8, b: P, off: usize, len: usize) -> i32;
  fn CMSampleBufferCreateReady(a: P, b: P, f: P, n: isize, nt: isize, t: P, ns: isize, s: *const usize, out: *mut P) -> i32; }
#[link(name = "CoreVideo", kind = "framework")] extern "C" {
  static kCVPixelBufferPixelFormatTypeKey: P; static kCVPixelBufferIOSurfacePropertiesKey: P; static kCVPixelBufferMetalCompatibilityKey: P;
  static kCVImageBufferYCbCrMatrixKey: P; static kCVImageBufferColorPrimaries_P3_D65: P; static kCVImageBufferTransferFunction_sRGB: P; static kCVImageBufferYCbCrMatrix_ITU_R_601_4: P; static kCVImageBufferYCbCrMatrix_ITU_R_709_2: P;
  fn CVPixelBufferCreate(a: P, w: usize, h: usize, f: u32, at: P, out: *mut M) -> i32;
  fn CVPixelBufferGetPixelFormatType(b: M) -> u32; fn CVPixelBufferGetWidth(b: M) -> usize; fn CVPixelBufferGetHeight(b: M) -> usize;
  fn CVPixelBufferLockBaseAddress(b: M, f: u64) -> i32; fn CVPixelBufferUnlockBaseAddress(b: M, f: u64) -> i32;
  fn CVPixelBufferGetBaseAddressOfPlane(b: M, p: usize) -> *const u8; fn CVPixelBufferGetBytesPerRowOfPlane(b: M, p: usize) -> usize;
  fn CVPixelBufferGetIOSurface(b: M) -> M; fn CVBufferCopyAttachment(b: M, k: P, m: *mut u32) -> P; }
#[link(name = "VideoToolbox", kind = "framework")] extern "C" {
  static kVTPixelTransferPropertyKey_DestinationYCbCrMatrix: P; static kVTPixelTransferPropertyKey_DestinationColorPrimaries: P; static kVTPixelTransferPropertyKey_DestinationTransferFunction: P; static kVTDecompressionPropertyKey_RealTime: P;
  static kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder: P;
  fn VTDecompressionSessionCreate(a: P, f: P, spec: P, attrs: P, cb: *const Callback, out: *mut M) -> i32;
  fn VTDecompressionSessionDecodeFrame(s: M, b: P, fl: u32, src: M, out: *mut u32) -> i32;
  fn VTDecompressionSessionInvalidate(s: M); fn VTSessionSetProperty(s: M, k: P, v: P) -> i32; fn VTSessionCopyProperty(s: M, k: P, a: P, out: *mut P) -> i32;
  fn VTPixelTransferSessionCreate(a: P, out: *mut M) -> i32; fn VTPixelTransferSessionTransferImage(s: M, a: M, b: M) -> i32; }
const F420: u32 = u32::from_be_bytes(*b"420f");
pub struct Pixels(pub M);
unsafe impl Send for Pixels {}
impl Drop for Pixels { fn drop(&mut self) { unsafe { CFRelease(self.0) } } }
impl Pixels {
  pub fn size(&self) -> (usize, usize) { unsafe { (CVPixelBufferGetWidth(self.0), CVPixelBufferGetHeight(self.0)) } }
  pub fn format(&self) -> String { String::from_utf8_lossy(&unsafe { CVPixelBufferGetPixelFormatType(self.0) }.to_be_bytes()).into() }
  pub fn has_iosurface(&self) -> bool { unsafe { !CVPixelBufferGetIOSurface(self.0).is_null() } }
  pub fn matrix(&self) -> &'static str { unsafe { let a = CVBufferCopyAttachment(self.0, kCVImageBufferYCbCrMatrixKey, null_mut());
    if a.is_null() { return "none" } let r = if CFEqual(a, kCVImageBufferYCbCrMatrix_ITU_R_709_2) != 0 { "709" } else if CFEqual(a, kCVImageBufferYCbCrMatrix_ITU_R_601_4) != 0 { "601" } else { "other" }; CFRelease(a); r } }
  /// Y, Cb, Cr at fractions of the picture.
  pub fn at(&self, fx: f64, fy: f64) -> (u8, u8, u8) { unsafe { let (w, h) = self.size(); let (x, y) = ((w as f64 * fx) as usize, (h as f64 * fy) as usize);
    CVPixelBufferLockBaseAddress(self.0, 1);
    let l = *CVPixelBufferGetBaseAddressOfPlane(self.0, 0).add(y * CVPixelBufferGetBytesPerRowOfPlane(self.0, 0) + x);
    let c = CVPixelBufferGetBaseAddressOfPlane(self.0, 1).add(y / 2 * CVPixelBufferGetBytesPerRowOfPlane(self.0, 1) + x / 2 * 2);
    let r = (l, *c, *c.add(1)); CVPixelBufferUnlockBaseAddress(self.0, 1); r } }
  pub fn nv12(&self) -> Vec<u8> { unsafe { let (w, h) = self.size(); let mut v = vec![]; CVPixelBufferLockBaseAddress(self.0, 1);
    for (p, rows) in [(0, h), (1, h / 2)] { let (b, s) = (CVPixelBufferGetBaseAddressOfPlane(self.0, p), CVPixelBufferGetBytesPerRowOfPlane(self.0, p));
      for r in 0..rows { v.extend_from_slice(std::slice::from_raw_parts(b.add(r * s), w)); } } CVPixelBufferUnlockBaseAddress(self.0, 1); v } }
}
extern "C" fn decoded(_: M, src: M, st: i32, _: u32, img: M, _: CMTime, _: CMTime) { unsafe {
  let out = &mut *(src as *mut Result<Pixels, i32>); *out = if st == 0 && !img.is_null() { CFRetain(img); Ok(Pixels(img)) } else { Err(st) }; } }
unsafe fn dict(k: &[P], v: &[P]) -> P { CFDictionaryCreate(null(), k.as_ptr(), v.as_ptr(), k.len() as isize, &kCFTypeDictionaryKeyCallBacks as *const _ as P, &kCFTypeDictionaryValueCallBacks as *const _ as P) }
unsafe fn attrs() -> P { let f = F420 as i32; dict(&[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey],
  &[CFNumberCreate(null(), 3, &f as *const i32 as P), dict(&[], &[]), kCFBooleanTrue]) }
pub struct Decoder { session: M, fmt: P, sets: Vec<Vec<u8>>, transfer: M, pub hardware: bool, pub p3: bool }
unsafe impl Send for Decoder {}
impl Default for Decoder { fn default() -> Self { Decoder { session: null_mut(), fmt: null(), sets: vec![], transfer: null_mut(), hardware: false, p3: false } } }
fn nals(d: &[u8]) -> Vec<&[u8]> { let mut starts = vec![]; let mut i = 0;
  while i + 3 <= d.len() { if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 { starts.push((if i > 0 && d[i - 1] == 0 { i - 1 } else { i }, i + 3)); i += 3 } else { i += 1 } }
  (0..starts.len()).map(|n| &d[starts[n].1..starts.get(n + 1).map_or(d.len(), |s| s.0)]).collect() }
impl Decoder {
  /// One access unit in, one picture out, synchronously. A new SPS/PPS (rotation) makes a new session.
  pub fn decode(&mut self, au: &[u8]) -> Result<Pixels, String> { unsafe {
    let (mut sets, mut data) = (vec![], vec![]);
    for n in nals(au) { if n.is_empty() { continue } match n[0] & 31 { 7 | 8 => sets.push(n.to_vec()), _ => { data.extend((n.len() as u32).to_be_bytes()); data.extend(n) } } }
    if !sets.is_empty() && sets != self.sets {
      if !self.session.is_null() { VTDecompressionSessionInvalidate(self.session); CFRelease(self.session); self.session = null_mut() }
      let (p, s): (Vec<_>, Vec<_>) = sets.iter().map(|s| (s.as_ptr(), s.len())).unzip();
      let r = CMVideoFormatDescriptionCreateFromH264ParameterSets(null(), p.len(), p.as_ptr(), s.as_ptr(), 4, &mut self.fmt); if r != 0 { return Err(format!("format {r}")) }
      let cb = Callback { f: decoded, refcon: null_mut() };
      let r = VTDecompressionSessionCreate(null(), self.fmt, null(), attrs(), &cb, &mut self.session); if r != 0 { return Err(format!("session {r}")) }
      VTSessionSetProperty(self.session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
      let mut hw = null(); VTSessionCopyProperty(self.session, kVTDecompressionPropertyKey_UsingHardwareAcceleratedVideoDecoder, null(), &mut hw as *mut P); self.hardware = hw == kCFBooleanTrue;
      self.sets = sets; }
    if self.session.is_null() { return Err("no keyframe yet".into()) }
    let (mut b, mut sb) = (null(), null()); let len = data.len();
    CMBlockBufferCreateWithMemoryBlock(null(), null(), len, null(), null(), 0, len, 1, &mut b); CMBlockBufferReplaceDataBytes(data.as_ptr(), b, 0, len);
    CMSampleBufferCreateReady(null(), b, self.fmt, 1, 0, null(), 1, &len, &mut sb);
    let mut out: Result<Pixels, i32> = Err(-1);
    let r = VTDecompressionSessionDecodeFrame(self.session, sb, 0, &mut out as *mut _ as M, null_mut()); CFRelease(sb); CFRelease(b);
    if r != 0 { return Err(format!("decode {r}")) } out.map_err(|e| format!("callback {e}")) } }
  /// gpui 0.3.9 always converts with BT.601; the stream is BT.709. Re-matrix on the GPU/media engine.
  pub fn to_601(&mut self, src: &Pixels) -> Result<Pixels, String> { unsafe {
    if self.transfer.is_null() { let r = VTPixelTransferSessionCreate(null(), &mut self.transfer); if r != 0 { return Err(format!("transfer {r}")) }
      VTSessionSetProperty(self.transfer, kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_601_4);
      // idb tags the simulator's pixels as Display P3 and converts them to BT.709 primaries; going back to P3 restores the app's own values.
      if self.p3 { VTSessionSetProperty(self.transfer, kVTPixelTransferPropertyKey_DestinationColorPrimaries, kCVImageBufferColorPrimaries_P3_D65);
      VTSessionSetProperty(self.transfer, kVTPixelTransferPropertyKey_DestinationTransferFunction, kCVImageBufferTransferFunction_sRGB); } }
    let (w, h) = src.size(); let mut o = null_mut(); let r = CVPixelBufferCreate(null(), w, h, F420, attrs(), &mut o); if r != 0 { return Err(format!("buffer {r}")) }
    let o = Pixels(o); let r = VTPixelTransferSessionTransferImage(self.transfer, src.0, o.0); if r != 0 { return Err(format!("transfer {r}")) } Ok(o) } }
}
```

### Stream, tap and type (`main.rs`)

```rust
use hyper_util::rt::TokioIo; use simprobe::Decoder; use std::time::Duration; use tokio::{net::UnixStream, sync::mpsc, time::{sleep, timeout, Instant}};
use tokio_stream::wrappers::ReceiverStream; use tonic::transport::{Channel, Endpoint};
pub mod idb { tonic::include_proto!("idb"); }
use idb::{companion_service_client::CompanionServiceClient as Client, hid_event as h, video_stream_request as v, HidEvent, Point, VideoStreamRequest};
extern "C" { fn clock_gettime_nsec_np(c: i32) -> u64; }
fn now() -> u64 { unsafe { clock_gettime_nsec_np(8) } } // CLOCK_UPTIME_RAW, the clock the test app logs
fn ev(e: h::Event) -> HidEvent { HidEvent { event: Some(e) } }
fn press(a: h::hid_press_action::Action, d: h::HidDirection) -> HidEvent { ev(h::Event::Press(h::HidPress { action: Some(h::HidPressAction { action: Some(a) }), direction: d as i32 })) }
fn touch(x: f64, y: f64, d: h::HidDirection) -> HidEvent { press(h::hid_press_action::Action::Touch(h::HidTouch { point: Some(Point { x, y }) }), d) }
use h::HidDirection::{Down, Up};
async fn video(c: &mut Client<Channel>, scale: f64, fps: u64, bitrate: f64) -> (mpsc::Sender<VideoStreamRequest>, tonic::Streaming<idb::VideoStreamResponse>) {
  let (tx, rx) = mpsc::channel(4);
  tx.send(VideoStreamRequest { control: Some(v::Control::Start(v::Start { format: v::Format::H264 as i32, scale_factor: scale, fps, avg_bitrate: bitrate, ..Default::default() })) }).await.unwrap();
  (tx, c.video_stream(ReceiverStream::new(rx)).await.unwrap().into_inner()) }
fn data(r: idb::VideoStreamResponse) -> Option<Vec<u8>> { match r.output? { idb::video_stream_response::Output::Payload(p) => match p.source? { idb::payload::Source::Data(d) => Some(d), _ => None }, _ => None } }
fn stats(name: &str, v: &mut Vec<f64>) { if v.is_empty() { println!("{name}: none"); return } v.sort_by(|a, b| a.total_cmp(b)); let q = |p: f64| v[((v.len() - 1) as f64 * p) as usize];
  println!("{name}: n={} min {:.1} median {:.1} p90 {:.1} max {:.1} ms", v.len(), v[0], q(0.5), q(0.9), v[v.len() - 1]); }
#[tokio::main] async fn main() {
  let a: Vec<String> = std::env::args().collect(); let sock = a[1].clone(); let num = |i: usize, d: f64| a.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
  let ch = Endpoint::from_static("http://localhost").connect_with_connector(tower::service_fn(move |_| { let s = sock.clone(); async move { UnixStream::connect(s).await.map(TokioIo::new) } })).await.unwrap();
  let mut c = Client::new(ch).max_decoding_message_size(64 << 20); let mut dec = Decoder::default();
  match a[2].as_str() {
    // stream <secs> [scale] [fps] [bitrate] [save.nv12]
    "stream" => { let secs = num(3, 10.0); let t0 = now(); let (tx, mut s) = video(&mut c, num(4, 0.0), num(5, 0.0) as u64, num(6, 0.0)).await;
      let mut file = vec![]; let end = Instant::now() + Duration::from_secs_f64(secs); let (mut n, mut bytes, mut last, mut gaps, mut dt, mut ct, mut sz) = (0, 0, 0u64, vec![], vec![], vec![], (0, 0));
      while let Ok(Ok(Some(m))) = tokio::time::timeout_at(end, s.message()).await { let Some(d) = data(m) else { continue }; let t = now(); if n == 0 { println!("first frame after {:.0} ms, {} bytes", (t - t0) as f64 / 1e6, d.len()) } else { gaps.push((t - last) as f64 / 1e6) } last = t; bytes += d.len(); if a.get(7).is_some() { file.extend((d.len() as u32).to_be_bytes()); file.extend(&d) }
        match dec.decode(&d) { Err(e) => println!("decode error {e}"), Ok(p) => { let t2 = now(); let q = dec.to_601(&p).unwrap(); let t3 = now(); dt.push((t2 - t) as f64 / 1e6); ct.push((t3 - t2) as f64 / 1e6);
          if p.size() != sz { sz = p.size(); println!("{}x{} {} iosurface={} matrix={} hardware={}; converted {} matrix={}", sz.0, sz.1, p.format(), p.has_iosurface(), p.matrix(), dec.hardware, q.format(), q.matrix()); }
          } } n += 1 }
      if let Some(f) = a.get(7) { std::fs::write(f, &file).unwrap() } println!("{n} frames in {secs} s = {:.1} fps, {:.2} Mbit/s", n as f64 / secs, bytes as f64 * 8.0 / secs / 1e6); stats("gap", &mut gaps); stats("decode", &mut dt); stats("709->601", &mut ct);
      tx.send(VideoStreamRequest { control: Some(v::Control::Stop(v::Stop {})) }).await.ok(); sleep(Duration::from_millis(300)).await; }
    // taps <n> [scale]: tap -> changed picture, on one held-open input stream
    "taps" => { let n = num(3, 40.0) as usize; let (tx, mut s) = video(&mut c, num(4, 0.0), 0, 0.0).await; let (htx, hrx) = mpsc::channel(16);
      let mut c2 = c.clone(); let hj = tokio::spawn(async move { c2.hid(ReceiverStream::new(hrx)).await });
      let (ptx, mut prx) = mpsc::unbounded_channel(); tokio::spawn(async move { while let Ok(Some(m)) = s.message().await { if let Some(d) = data(m) { let t = now(); if let Ok(p) = dec.decode(&d) { let _q = dec.to_601(&p); ptx.send((t, now(), p.at(0.5, 0.75).0)).ok(); } } } });
      let mut y = timeout(Duration::from_secs(10), prx.recv()).await.unwrap().unwrap().2; sleep(Duration::from_millis(800)).await; while let Ok(f) = prx.try_recv() { y = f.2 }
      let (mut arrive, mut ready, mut lost) = (vec![], vec![], 0);
      for i in 0..n { let t0 = now(); htx.send(touch(200.0, 600.0, Down)).await.unwrap(); let end = Instant::now() + Duration::from_secs(2); let mut hit = false;
        while let Ok(Some(f)) = tokio::time::timeout_at(end, prx.recv()).await { if (f.2 as i32 - y as i32).abs() > 100 { y = f.2; arrive.push((f.0 - t0) as f64 / 1e6); ready.push((f.1 - t0) as f64 / 1e6); println!("tap {i} sent {t0} frame {}", f.1); hit = true; break } }
        if !hit { lost += 1 } sleep(Duration::from_millis(40)).await; htx.send(touch(200.0, 600.0, Up)).await.unwrap(); sleep(Duration::from_millis(300 + (i as u64 * 37) % 90)).await; while let Ok(f) = prx.try_recv() { y = f.2 } }
      stats("tap to frame received", &mut arrive); stats("tap to frame decoded and ready to paint", &mut ready); println!("lost {lost}"); drop(htx); println!("hid: {:?}", hj.await.unwrap().map(|_| "ok")); tx.send(VideoStreamRequest { control: Some(v::Control::Stop(v::Stop {})) }).await.ok(); sleep(Duration::from_millis(500)).await; }
    // input <step>...: tap:x,y swipe:x1,y1,x2,y2 drag:x1,y1,x2,y2 pinch:x,y,scale home lock text:abc paste key:N orient:N wait:ms
    "input" => { let (htx, hrx) = mpsc::channel(16); let mut c2 = c.clone(); let hj = tokio::spawn(async move { c2.hid(ReceiverStream::new(hrx)).await });
      for s in &a[3..] { let (k, r) = s.split_once(':').unwrap_or((s, "")); let p: Vec<f64> = r.split(',').filter_map(|x| x.parse().ok()).collect(); let ms = |m| sleep(Duration::from_millis(m));
        let button = |b: h::HidButtonType| h::hid_press_action::Action::Button(h::HidButton { button: b as i32 }); println!("{} {s}", now());
        let mut out = vec![]; match k { "tap" => { out.push(touch(p[0], p[1], Down)); out.push(touch(p[0], p[1], Up)) }
          "swipe" => out.push(ev(h::Event::Swipe(h::HidSwipe { start: Some(Point { x: p[0], y: p[1] }), end: Some(Point { x: p[2], y: p[3] }), delta: 10.0, duration: 0.3 }))),
          "drag" => { for i in 0..=30 { let f = i as f64 / 30.0; htx.send(touch(p[0] + (p[2] - p[0]) * f, p[1] + (p[3] - p[1]) * f, Down)).await.unwrap(); ms(16).await } out.push(touch(p[2], p[3], Up)) }
          "pinch" => out.push(ev(h::Event::Pinch(h::HidPinch { center: Some(Point { x: p[0], y: p[1] }), scale: p[2], duration: 0.4, radius: 80.0 }))),
          "home" => { out.push(press(button(h::HidButtonType::Home), Down)); out.push(press(button(h::HidButtonType::Home), Up)) } "lock" => { out.push(press(button(h::HidButtonType::Lock), Down)); out.push(press(button(h::HidButtonType::Lock), Up)) }
          "text" => out.push(ev(h::Event::Text(h::HidText { text: r.into(), layout: String::new() }))), "key" => { let k = h::hid_press_action::Action::Key(h::HidKey { keycode: p[0] as u64 }); out.push(press(k.clone(), Down)); out.push(press(k, Up)) }
          "pasteslow" => { let k = |n: u64| h::hid_press_action::Action::Key(h::HidKey { keycode: n }); for (n, d) in [(227, Down), (25, Down), (25, Up), (227, Up)] { htx.send(press(k(n), d)).await.unwrap(); ms(60).await } }
          "cmd" => { let k = |n: u64| h::hid_press_action::Action::Key(h::HidKey { keycode: n }); for (n, d) in [(227, Down), (p[0] as u64, Down), (p[0] as u64, Up), (227, Up)] { htx.send(press(k(n), d)).await.unwrap(); ms(60).await } }
          "paste" => { let k = |n: u64| h::hid_press_action::Action::Key(h::HidKey { keycode: n }); for (n, d) in [(227, Down), (25, Down), (25, Up), (227, Up)] { out.push(press(k(n), d)) } }
          "orient" => out.push(ev(h::Event::Orientation(h::HidOrientation { orientation: p[0] as i32 }))), "wait" => ms(p[0] as u64).await, _ => panic!("{k}") }
        for e in out { htx.send(e).await.ok(); } }
      drop(htx); println!("{} hid: {:?}", now(), hj.await.unwrap().map(|_| "ok")); }
    _ => panic!() } }
```

### Draw with gpui (`gpuiproof.rs`)

Needs `gpui-pre` and `gpui-pre-platform` 0.3.9 with `test-support` and `runtime_shaders`. Without `runtime_shaders` it asks for the Metal toolchain, which the hub does not have.

```rust
//! Reads an Annex B H.264 file (one length-prefixed access unit after another), decodes the last frame and draws it with
//! gpui's Window::paint_surface in an offscreen window (Metal to a texture; no screen, no focus).
use gpui::*; use std::{ffi::c_void, ptr::NonNull, sync::Arc};
#[path = "../../simprobe/src/vt.rs"] mod vt;
struct Phone(vt::Pixels);
impl Render for Phone { fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
  let raw = unsafe { CFRetain(self.0 .0) } as usize;
  div().size_full().bg(rgb(0x202020)).child(canvas(|_, _, _| (), move |b, _, w, _| {
    // paint_surface takes a CFRetained<CVPixelBuffer>: a non-null pointer that owns one reference.
    w.paint_surface(b, unsafe { std::mem::transmute::<NonNull<c_void>, _>(NonNull::new(raw as *mut c_void).unwrap()) }) }).size_full()) } }
extern "C" { fn CFRetain(o: *mut c_void) -> *mut c_void; }
struct NoAssets; impl AssetSource for NoAssets { fn load(&self, _: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> { Ok(None) } fn list(&self, _: &str) -> Result<Vec<SharedString>> { Ok(vec![]) } }
fn main() { let a: Vec<String> = std::env::args().collect(); let f = std::fs::read(&a[1]).unwrap(); let fix = a.get(3).is_some_and(|s| s != "709");
  let mut d = vt::Decoder::default(); d.p3 = a.get(3).is_some_and(|s| s == "p3"); let (mut i, mut last) = (0, None);
  while i + 4 <= f.len() { let n = u32::from_be_bytes(f[i..i + 4].try_into().unwrap()) as usize; last = Some(d.decode(&f[i + 4..i + 4 + n]).unwrap()); i += 4 + n }
  let mut p = last.unwrap(); if fix { p = d.to_601(&p).unwrap() } let (w, h) = p.size(); println!("{w}x{h} {} iosurface={} matrix={}", p.format(), p.has_iosurface(), p.matrix());
  for k in 0..7 { print!("{:?} ", p.at(0.5, (200. + 70. * k as f64 + 35.) / 874.)) } println!("<- Y Cb Cr per band");
  let mut cx = VisualTestAppContext::with_asset_source(gpui_platform::current_platform(false), Arc::new(NoAssets));
  let win: AnyWindowHandle = cx.open_offscreen_window(size(px(w as f32 / 3.), px(h as f32 / 3.)), |_, cx| cx.new(|_| Phone(p))).unwrap().into();
  cx.run_until_parked(); let img = cx.capture_screenshot(win).unwrap(); img.save(&a[2]).unwrap(); println!("drew {}x{}", img.width(), img.height());
  for k in 0..7 { let y = ((200. + 70. * k as f32 + 35.) / 874. * img.height() as f32) as u32; println!("band {k}: {:?}", &img.get_pixel(img.width() / 2, y).0[..3]); } }
```

### Read the screen directly (`direct.m`)

```objc
// direct <udid> <secs> [convert]: the simulator's screen straight from CoreSimulator, no idb.
#import <Foundation/Foundation.h>
#import <CoreVideo/CoreVideo.h>
#import <IOSurface/IOSurface.h>
#import <VideoToolbox/VideoToolbox.h>
#import <dlfcn.h>
@interface NSObject (Sim)
+ (id)sharedServiceContextForDeveloperDir:(id)d error:(NSError **)e; - (id)defaultDeviceSetWithError:(NSError **)e; - (NSArray *)devices; - (NSUUID *)UDID;
- (id)io; - (NSArray *)ioPorts; - (id)descriptor; - (unsigned short)displayClass; - (id)framebufferSurface;
- (void)registerScreenCallbacksWithUUID:(NSUUID *)u callbackQueue:(dispatch_queue_t)q frameCallback:(void (^)(void))f surfacesChangedCallback:(void (^)(id, id))s propertiesChangedCallback:(void (^)(id))p;
- (void)registerCallbackWithUUID:(NSUUID *)u damageRectanglesCallback:(void (^)(NSArray *))b; - (void)registerCallbackWithUUID:(NSUUID *)u ioSurfacesChangeCallback:(void (^)(id, id))b;
@end
static uint64_t now(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }
int main(int c, char **v) { @autoreleasepool {
  dlopen("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator", RTLD_NOW); NSError *e = nil; BOOL convert = c > 3;
  FILE *p = popen("xcode-select -p", "r"); char dev[512] = {0}; fgets(dev, 511, p); pclose(p); dev[strcspn(dev, "\n")] = 0;
  id ctx = [NSClassFromString(@"SimServiceContext") sharedServiceContextForDeveloperDir:@(dev) error:&e], dv = nil;
  for (id d in [[ctx defaultDeviceSetWithError:&e] devices]) if ([[d UDID].UUIDString isEqual:@(v[1])]) dv = d;
  if (!dv) { NSLog(@"no device %@", e); return 1; }
  id screen = nil; for (id port in [[dv io] ioPorts]) @try { id d = [port descriptor]; if ([d framebufferSurface] && [[d performSelector:@selector(state)] displayClass] == 0) { screen = d; break; } } @catch (id x) {}
  if (!screen) { NSLog(@"no screen"); return 1; }
  __block id surf = [screen framebufferSurface]; __block long frames = 0; __block int last = -1; __block double ms = 0; __block VTPixelTransferSessionRef tr = NULL; __block CVPixelBufferRef out = NULL;
  IOSurfaceRef s0 = (__bridge IOSurfaceRef)surf; printf("surface %zux%zu\n", IOSurfaceGetWidth(s0), IOSurfaceGetHeight(s0));
  dispatch_queue_t q = dispatch_queue_create("f", 0);
  void (^frame)(void) = ^{ uint64_t t = now(); IOSurfaceRef s = (__bridge IOSurfaceRef)surf; if (!s) return; frames++;
    size_t w = IOSurfaceGetWidth(s), h = IOSurfaceGetHeight(s); IOSurfaceLock(s, kIOSurfaceLockReadOnly, NULL);
    int g = ((uint8_t *)IOSurfaceGetBaseAddress(s))[h * 3 / 4 * IOSurfaceGetBytesPerRow(s) + w / 2 * 4 + 1]; IOSurfaceUnlock(s, kIOSurfaceLockReadOnly, NULL);
    if (convert) { CVPixelBufferRef in = NULL; CVPixelBufferCreateWithIOSurface(NULL, s, NULL, &in);
      CVBufferRemoveAllAttachments(in); // the pixels are sRGB, whatever the surface is tagged
      CVBufferSetAttachment(in, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, 1); CVBufferSetAttachment(in, kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_sRGB, 1);
      if (!tr) { VTPixelTransferSessionCreate(NULL, &tr); VTSessionSetProperty(tr, kVTPixelTransferPropertyKey_DestinationYCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_601_4);
        VTSessionSetProperty(tr, kVTPixelTransferPropertyKey_DestinationColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2); VTSessionSetProperty(tr, kVTPixelTransferPropertyKey_DestinationTransferFunction, kCVImageBufferTransferFunction_sRGB);
        CVPixelBufferCreate(NULL, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, (__bridge CFDictionaryRef)@{(id)kCVPixelBufferIOSurfacePropertiesKey: @{}, (id)kCVPixelBufferMetalCompatibilityKey: @YES}, &out); }
      VTPixelTransferSessionTransferImage(tr, in, out); CVPixelBufferRelease(in); }
    uint64_t t2 = now(); ms += (t2 - t) / 1e6; if (last >= 0 && abs(g - last) > 100) printf("flip %llu %llu\n", t, t2); last = g; };
  @try { [screen registerScreenCallbacksWithUUID:[NSUUID UUID] callbackQueue:q frameCallback:frame surfacesChangedCallback:^(id a, id b) { if (a) surf = a; dispatch_async(q, frame); } propertiesChangedCallback:^(id x) {}]; printf("SimScreen callbacks\n"); }
  @catch (id x) { NSUUID *u = [NSUUID UUID]; [screen registerCallbackWithUUID:u ioSurfacesChangeCallback:^(id a, id b) { if (a) surf = a; }]; [screen registerCallbackWithUUID:u damageRectanglesCallback:^(NSArray *r) { dispatch_async(q, frame); }]; printf("damage callbacks\n"); }
  dispatch_async(q, frame); struct timespec a, b; clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &a); [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:atof(v[2])]]; clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &b);
  double cpu = (b.tv_sec - a.tv_sec) + (b.tv_nsec - a.tv_nsec) / 1e9; printf("%ld frames, %.1f fps, %.1f%% of a core, %.2f ms a frame\n", frames, frames / atof(v[2]), 100 * cpu / atof(v[2]), ms / MAX(frames, 1));
  if (out) { CVPixelBufferLockBaseAddress(out, 1); size_t w = CVPixelBufferGetWidth(out), h = CVPixelBufferGetHeight(out); for (int k = 0; k < 7; k++) { size_t y = (200 + 70 * k + 35) * h / 874;
    uint8_t *l = CVPixelBufferGetBaseAddressOfPlane(out, 0), *cc = CVPixelBufferGetBaseAddressOfPlane(out, 1); cc += y / 2 * CVPixelBufferGetBytesPerRowOfPlane(out, 1) + w / 4 * 2;
    double Y = l[y * CVPixelBufferGetBytesPerRowOfPlane(out, 0) + w / 2], B = cc[0] - 127.5, R = cc[1] - 127.5; printf("band %d gpui would show %.0f %.0f %.0f\n", k, Y + 1.402 * R, Y - .3441 * B - .7141 * R, Y + 1.772 * B); } }
} }
```
