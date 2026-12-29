# Simulator panes spike

**Go for iOS, on `idb_companion` 1.8.0.** It streams H.264 with no window open and takes touch, typing, Home and rotation on both Xcode 27.2 and 26.2. The delay from a tap to a frame ready to draw is about 30 ms, against a target of 100 ms. It uses no CPU when nobody watches.

**Go for Android too, on the emulator's own gRPC interface.** It was measured later the same day, on the hub only. A tap takes about 50 ms to a frame ready to draw, and watching a moving screen uses under half the CPU of scrcpy, which was the expected choice. Linux is not proven. See [Android](#android).

Run on 2026-12-29 for `sim-spike`. Plan: `Plans/simulator-panes.md`.

## Recommendation

| | Build on | Why |
|---|---|---|
| iOS | `idb_companion`, run and owned by `shelbi-sim` | Everything asked for works on both Xcode versions. Meta tracks Apple's changes, including the new touch path in Xcode 27. MIT licensed |
| Android | The emulator's gRPC interface, encoded to H.264 by `shelbi-sim` | Under half the CPU of scrcpy and a full 60 fps, because the emulator can only encode video in software. No `adb` needed for the screen or input. Marked experimental by Google |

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

## Android

**Go, on the emulator's own gRPC interface, not scrcpy.** Both ways work with no window open and stay well under 100 ms. gRPC uses under half the CPU, runs at a full 60 fps and is slightly quicker. scrcpy was the expected choice. It lost because Android's emulator has no hardware video encoder, so scrcpy compresses its video in software inside the guest.

Run on 2026-12-29 for `sim-android-spike`, on the hub (M4, 32 GB) only: emulator 37.3.10, Android 17 (`android-37.0`, Google Play, arm64), a 1080 x 2400 phone with 4 cores. The load average was between 4 and 12, except where noted.

### Which to build on

| | gRPC with shared memory | scrcpy server 5.2 |
|---|---|---|
| CPU to watch a moving screen | About one core | About 2.5 cores |
| Frames per second, full size | 60 | 44 to 49 |
| Tap to picture | 50 to 55 ms | 54 to 64 ms |
| Who makes the H.264 | `shelbi-sim`, with the Mac's hardware encoder | The guest, in software |
| Needs `adb` for the screen and input | No | Yes |
| Real phones | No | Yes |
| Risk | Google calls the interface experimental. The input calls used here are marked deprecated in favor of a `v2` service whose `.proto` doesn't ship with this emulator | The protocol changes between versions, so pin server and client together |

Keep scrcpy in mind for real phones, which the plan has under "Later", and maybe for Linux (see "Not tested on Android").

### Start it with `-gpu host`

This matters more than the choice above. With no window, the default (`auto`) picks a **software** renderer. A moving screen then used about **6 cores with nobody watching**, and reached only 24 fps (measured at a load average of about 25, a good part of it this emulator). With `-gpu host` the same screen used about half a core at 60 fps. Every number below is with `-gpu host`.

The emulator warns that hardware OpenGL is deprecated on macOS and suggests software rendering. I saw no drawing faults, but I only ran the test app, the launcher and Recents.

### Delay from tap to picture

The same kind of test app and the same clock as iOS: from the touch being sent to a frame decoded, color-corrected and ready to paint. Six runs of 25 taps each unless noted, and no taps were lost.

| | Median of each run | Slowest tenth starts at | Worst |
|---|---|---|---|
| gRPC, shared memory, H.264 | 50 to 55 ms | 57 to 64 ms | 82 ms |
| gRPC, images in the messages, H.264 | 52 to 57 ms | 59 to 66 ms | 108 ms |
| scrcpy | 54 to 64 ms | 65 to 80 ms | 95 ms |
| gRPC, shared memory, H.264, half size (3 runs) | 38 to 40 ms | 44 to 46 ms | 60 ms |
| scrcpy, half size | 41 to 46 ms | 51 to 53 ms | 78 ms |
| gRPC, shared memory, no video at all (3 runs) | 32 to 35 ms | 38 to 40 ms | 42 ms |

- The last row is mostly Android itself. Encoding and decoding add about 18 ms at full size.
- iOS was 26 to 35 ms. Android is slower, and still fine to use.
- The first tap on a new connection took 82 ms at worst, not the 1.3 s seen on iOS.
- The first picture on a new connection took 0.7 to 0.8 s with gRPC and H.264, and 0.4 to 0.8 s with scrcpy. The raw image arrives in 30 ms, so the time goes to starting the encoder and decoder. `shelbi-sim` can keep an encoder ready.

### CPU

Percent of one core, from CPU time used over 6 seconds.

| | Emulator | Host side (probe) | Video encoder | Video decoder |
|---|---|---|---|---|
| Nobody watching, still | 8 to 19 | none | 0 | 0 |
| Nobody watching, moving | 50 to 61 | none | 0 | 0 |
| Watching, still: gRPC | 9 | 0.1 | 0.6 | 0 |
| Watching, still: scrcpy | 8 to 9 | 0 | none | 0 |
| **Watching, moving: gRPC** (60 fps, 2 Mbit/s) | 122 | 29 | 7 | 4 |
| Watching, moving: gRPC, images in the messages (60 fps) | 187 | 71 | 10 | 5 |
| **Watching, moving: scrcpy** (44 to 49 fps, 9 to 10 Mbit/s) | 290 to 300 | 7 | none | 4 |
| Watching, moving: scrcpy held to 30 fps | 217 | 3 | none | 2 |
| Watching, moving, half size: gRPC (60 fps) | 70 to 79 | 12 | 6 | 3 |
| Watching, moving, half size: scrcpy (61 fps) | 139 to 194 | 4 | none | 3 |

- Watching costs nothing extra on a still screen, both ways.
- The emulator is never at zero, even idle. That is Android running, and it is there with or without a pane.
- "Host side" includes decoding, which the pane would do and not `shelbi-sim`. Copying pixels into the encoder is 3 ms of each frame and could be made faster.
- The two ways don't aim at the same quality, so compare the Mbit/s loosely. Both were asked for 8 Mbit/s.
- The encoder and decoder are shared by every app, as on iOS.

### Memory

| | |
|---|---|
| One emulator, everything included | **About 4.1 GB**: what the Mac got back when it was killed |
| What macOS reports for the process | 7.6 GB. It appears to count Android's own 4 GB twice |
| Extra while streaming with gRPC at full size | Encoder about 160 MB, decoder about 80 MB, probe 27 MB |
| Disk for one device | 2.3 GB, plus 3.0 GB if snapshots are on |

**This Android can't run in less than 4 GB.** I set 2 GB, in the device and with `-memory 2048`, and the emulator raised both to 4 GB ("Increasing RAM size to 4096MB").

### What works

| | gRPC | scrcpy |
|---|---|---|
| Picture and input with no window | Yes | Yes |
| Tap, drag | Yes | Yes |
| **Live pinch, two fingers** | Yes | Yes |
| Typing | ASCII only. `ö` is dropped | Yes, including `ö`. Emoji not tried as typing |
| **Paste, including emoji and Japanese** | Yes: set the clipboard, then send the Paste key | Yes, in one message |
| Delete, Enter, arrows | Delete and Left tried, both work | Same |
| Back, Home, Recents | Yes | Yes |
| Rotation | Yes, by turning the device's sensor | Yes, but with auto-rotate on, the screen turned back by itself within 2.5 s |
| Scroll wheel | Dropped for phones, per its `.proto`. Send a drag | Yes |
| Two viewers at once | Yes, 57 fps each | Not tried |

- **Touches after rotating.** scrcpy takes positions in the picture as shown. gRPC always wants upright positions, so `shelbi-sim` converts them. For a point (X, Y) in the sideways picture of a 1080 x 2400 phone: at 90° send (1080 - Y, X), at 270° send (Y, 2400 - X). I derived these from where upright touches landed.
- **Use only 0°, 90° and 270°.** At 180° the picture turned upright and the app didn't.

### H.264: who encodes, and does it decode

- **scrcpy: software.** The guest lists only software encoders, for every format (`c2.android.avc.encoder` for H.264).
- **gRPC sends images, not video.** VideoToolbox on the Mac turns them into H.264 in 12 ms a frame at full size and 4 ms at half. The encoder was made with "hardware required" set.
- **Both streams decode in the iOS decoder above, unchanged**, in hardware, in 2 to 3 ms, into the same format gpui already drew for iOS. I didn't repeat the gpui drawing test.
- **Colors** need the same BT.601 step as iOS. After it, all seven test colors were right to within 5 of 255 both ways. There is no Display P3 problem here.

### The crash on Apple Silicon

**Gone on 37.3.10.** The bug ([537802959](https://issuetracker.google.com/issues/537802959)) was `streamScreenshot` with shared memory. I ran 24 short streams, two at a time and at two sizes, then viewers killed mid-stream, turns to 90° and 270°, both pixel formats, and the shared file deleted while in use. The emulator never crashed and frames kept coming. Google lists the fix under 37.2.12, so require that version or later.

The emulator can write a new frame while the old one is being read, so a torn frame is possible. I didn't look for one.

### Starting, stopping and crashing

| | |
|---|---|
| First start of a new device | 36 s |
| Later full starts | 6 to 15 s |
| Start from a snapshot | 4 s, but stopping then takes 8 s and the snapshot takes 3.0 GB |
| Stop, no snapshot | 1 to 2 s, with `adb emu kill` or a normal `kill` |

**To stop a device for good:** stop it, then delete `<name>.avd` and `<name>.ini`.

**After a crash** (`kill -9`), its helper processes went too. What stayed:

- `hardware-qemu.ini.lock` and `multiinstance.lock` in the device's folder. They didn't stop the next start.
- `~/Library/Caches/TemporaryItems/avd/running/pid_<pid>.ini`, which holds the old password. The next start removed it, **along with everything else in that folder**, so keep the shared picture file somewhere else.
- A file written just before the crash was still there.

**If `shelbi-sim` crashes**, the emulator keeps running on its own. `-idle-grpc-timeout 20` fixes that: the emulator shut itself down 28 s after the last viewer left. `shelbi-sim` must then make a small call every few seconds, because I didn't prove that an open stream with no new frames counts as activity.

**If a viewer dies**, both ways stop sending by themselves. There is no equivalent of idb's endless encoding. scrcpy's server also exits and deletes itself from the device.

### Things that will bite on Android

1. **`-grpc <port>` alone opens the emulator to the whole network with no password.** It listened on every interface. Always add `-grpc-use-token`: it then listens on this Mac only and asks for a password, which is in the `pid_<pid>.ini` file above, readable only by the user.
2. **Always send the newest frame, never a queue.** My first version encoded and decoded in one thread, and frames waited about 48 ms. With only the newest one waiting, that fell to 16 ms.
3. **The shared picture file must be in a folder the emulator allows**: the user's temporary folder, `/tmp`, or its own `running` folder. Anywhere else is refused, with a clear message.
4. **Android Studio's normal install has no `avdmanager` and no `android` command.** I made the device by writing its two small files by hand.
5. **`adb` starts a server that outlives everything**, and Android Studio shares it. Never stop the one on port 5037. I used my own, with `ANDROID_ADB_SERVER_PORT`.

### The commands and calls that worked on Android

```sh
export ANDROID_HOME=~/Library/Android/sdk ANDROID_AVD_HOME=<own folder>   # keeps the user's devices out of it
# <own folder>/<name>.ini:
#   path=<own folder>/<name>.avd
#   target=android-37.0
# <own folder>/<name>.avd/config.ini, the lines that matter:
#   abi.type=arm64-v8a   hw.cpu.arch=arm64   hw.cpu.ncore=4   hw.ramSize=4096   hw.keyboard=yes
#   hw.lcd.width=1080   hw.lcd.height=2400   hw.lcd.density=420   hw.gpu.enabled=yes
#   image.sysdir.1=system-images/android-37.0/google_apis_playstore/arm64-v8a/
#   tag.id=google_apis_playstore   PlayStore.enabled=true   disk.dataPartition.size=6G
emulator -avd <name> -port 5640 -no-window -gpu host -no-audio -no-boot-anim -no-snapshot \
  -no-metrics -crash-report-mode never -grpc 8640 -grpc-use-token -idle-grpc-timeout 20
adb -s emulator-5640 shell getprop sys.boot_completed    # 1 when ready
adb -s emulator-5640 install -r app.apk
adb -s emulator-5640 emu kill
```

Then over gRPC on `127.0.0.1:8640`, from the `emulator_controller.proto` in the emulator's own `lib` folder (Apache 2.0, so it can be copied into the repo). Every call carries `authorization: Bearer <grpc.token>`.

- `streamScreenshot`: `format: RGBA8888`, `transport { channel: MMAP, handle: "file:///..." }`, with the file already made at width x height x 4 bytes. A message arrives when the screen changes. Set `width` and `height` for a smaller picture.
- `streamInputEvent`: one stream held open. `touch_event` in upright pixels with `pressure` above 0 to press or move and 0 to lift, and a different `identifier` per finger. `key_event` with `eventType: keypress` and `key` of `GoBack`, `GoHome`, `AppSwitch`, `Backspace` or `Paste`, or with `text`.
- `setClipboard`, then the `Paste` key.
- `setPhysicalModel`: `target: ROTATION`, `value: [0, 0, 90]`, `interpolation: STEP`.

And scrcpy, for real phones later:

```sh
adb push scrcpy-server-v5.2 /data/local/tmp/scrcpy.jar
adb forward tcp:27100 localabstract:scrcpy_0000abcd
adb shell CLASSPATH=/data/local/tmp/scrcpy.jar app_process / com.genymobile.scrcpy.Server 5.2 \
  scid=0000abcd audio=false tunnel_forward=true       # max_size=1200 for half size
```

Its SHA-256 was `24c077cb675b72adfa759e9d46a561585201a999fba172e196de85c71aae7e56`, matching both GitHub and the release's own list.

### What should change in `sim-android`

1. **Build on the emulator's gRPC interface with shared memory**, not scrcpy. `shelbi-sim` encodes the H.264 with VideoToolbox, always taking the newest frame.
2. **Always start with `-gpu host` and `-grpc-use-token`.** Add a test for each: one costs five cores, the other opens the device to the network.
3. **Use `-idle-grpc-timeout`** and a regular small call, so a crash never leaves an emulator running.
4. **Require emulator 37.2.12 or later**, and say so when it is older.
5. **Make devices by writing their files**, since `avdmanager` may not be there. Keep Shelbi's in their own folder, so cleanup can't touch the user's.
6. **Count 4 GB of memory and 2.3 GB of disk for each**, and leave snapshots off. The plan's limits (1 on a 16 GB Mac, 2 above) still fit.
7. **Paste uses the clipboard**, unlike iOS. Send typed characters outside ASCII the same way. This replaces what was on the device's clipboard.
8. **Option-drag can be a live pinch here.** iOS can only send a finished one.
9. **`shelbi-sim` converts touches after a turn**, and offers only 0°, 90° and 270°.
10. **Split Linux into its own short measurement first.** It has no VideoToolbox, so something else must make the video.
11. **Remove "scrcpy is expected"** from the issue, and scrcpy as the expected choice from the plan.

### Not tested on Android

- **Linux.** Neither `-gpu host` without a display nor a video encoder there. scrcpy would work without one, at the CPU cost above.
- Any other Mac, an older Android version, a tablet, or a real phone
- A real app: heavy 3D or video could behave differently with `-gpu host`
- A live pane in Shelbi's app, video over SSH, more than one emulator at a time
- The `android emulator` command, which isn't installed here

## Installing the pieces

| Piece | Version | License | SHA-256 |
|---|---|---|---|
| `idb-companion.macos-arm64.tar.gz` | 1.8.0 (2026-11-30) | MIT | `0c6712efea15926e163160bce2295c02a01dd26b2e488089536e2f18028c4c3a` |
| `scrcpy-server-v5.2` (not chosen) | 5.2 (2026-12-22) | Apache 2.0 | `24c077cb675b72adfa759e9d46a561585201a999fba172e196de85c71aae7e56` (downloaded and checked) |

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

## Android prototype code

Spike code, like the above. It uses `vt.rs` from the iOS part unchanged, the same crates, and the emulator's own `emulator_controller.proto`, built with the same `build.rs` line.

### Encode images to H.264 (`enc.rs`)

```rust
//! RGBA/RGB pixels -> H.264 Annex B with VideoToolbox (what shelbi-sim would do with the emulator's own images).
use std::ffi::c_void; use std::ptr::{null, null_mut};
type P = *const c_void; type M = *mut c_void;
#[repr(C)] #[derive(Clone, Copy)] pub struct CMTime { value: i64, scale: i32, flags: u32, epoch: i64 }
#[link(name = "CoreFoundation", kind = "framework")] extern "C" { static kCFBooleanTrue: P; static kCFBooleanFalse: P; static kCFTypeDictionaryKeyCallBacks: c_void; static kCFTypeDictionaryValueCallBacks: c_void;
  fn CFDictionaryCreate(a: P, k: *const P, v: *const P, n: isize, kc: P, vc: P) -> P; fn CFNumberCreate(a: P, t: isize, v: P) -> P; fn CFRelease(o: P); fn CFShow(o: P); }
#[link(name = "CoreVideo", kind = "framework")] extern "C" { fn CVPixelBufferCreate(a: P, w: usize, h: usize, f: u32, at: P, out: *mut M) -> i32; fn CVPixelBufferLockBaseAddress(b: M, f: u64) -> i32; fn CVPixelBufferUnlockBaseAddress(b: M, f: u64) -> i32;
  fn CVPixelBufferGetBaseAddress(b: M) -> *mut u8; fn CVPixelBufferGetBytesPerRow(b: M) -> usize; static kCVPixelBufferIOSurfacePropertiesKey: P; static kCVImageBufferYCbCrMatrix_ITU_R_709_2: P; static kCVImageBufferColorPrimaries_ITU_R_709_2: P; static kCVImageBufferTransferFunction_ITU_R_709_2: P; }
#[link(name = "CoreMedia", kind = "framework")] extern "C" { fn CMSampleBufferGetDataBuffer(s: P) -> P; fn CMSampleBufferGetFormatDescription(s: P) -> P; fn CMBlockBufferGetDataLength(b: P) -> usize; fn CMBlockBufferCopyDataBytes(b: P, o: usize, l: usize, d: *mut u8) -> i32;
  fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(f: P, i: usize, p: *mut *const u8, s: *mut usize, n: *mut usize, h: *mut i32) -> i32; }
#[link(name = "VideoToolbox", kind = "framework")] extern "C" { fn VTCompressionSessionCreate(a: P, w: i32, h: i32, c: u32, spec: P, at: P, da: P, cb: extern "C" fn(M, M, i32, u32, P), r: M, out: *mut M) -> i32;
  fn VTCompressionSessionEncodeFrame(s: M, b: M, t: CMTime, d: CMTime, p: P, src: M, f: *mut u32) -> i32; fn VTCompressionSessionCompleteFrames(s: M, t: CMTime) -> i32; fn VTCompressionSessionInvalidate(s: M);
  fn VTSessionSetProperty(s: M, k: P, v: P) -> i32; fn VTSessionCopyProperty(s: M, k: P, a: P, out: *mut P) -> i32;
  static kVTCompressionPropertyKey_RealTime: P; static kVTCompressionPropertyKey_AllowFrameReordering: P; static kVTCompressionPropertyKey_AverageBitRate: P; static kVTCompressionPropertyKey_YCbCrMatrix: P; static kVTCompressionPropertyKey_ColorPrimaries: P; static kVTCompressionPropertyKey_TransferFunction: P;
  static kVTCompressionPropertyKey_ExpectedFrameRate: P; static kVTVideoEncoderSpecification_EnableLowLatencyRateControl: P; static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: P; static kVTCompressionPropertyKey_EncoderID: P; static kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder: P; }
extern "C" fn done(_: M, src: M, st: i32, _: u32, sb: P) { unsafe { let out = &mut *(src as *mut Vec<u8>); if st != 0 || sb.is_null() { return }
  let b = CMSampleBufferGetDataBuffer(sb); let n = CMBlockBufferGetDataLength(b); let mut d = vec![0u8; n]; CMBlockBufferCopyDataBytes(b, 0, n, d.as_mut_ptr()); let f = CMSampleBufferGetFormatDescription(sb);
  let mut i = 0; let mut key = false; let mut body = vec![]; while i + 4 <= n { let l = u32::from_be_bytes(d[i..i + 4].try_into().unwrap()) as usize; if d[i + 4] & 31 == 5 { key = true } body.extend([0, 0, 0, 1]); body.extend(&d[i + 4..i + 4 + l]); i += 4 + l }
  if key { for k in 0..2 { let (mut p, mut s) = (null(), 0); CMVideoFormatDescriptionGetH264ParameterSetAtIndex(f, k, &mut p, &mut s, null_mut(), null_mut()); out.extend([0, 0, 0, 1]); out.extend(std::slice::from_raw_parts(p, s)); } } out.extend(body); } }
pub static COPY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub struct Encoder { s: M, buf: M, w: usize, h: usize, n: i64, pub hardware: bool }
unsafe impl Send for Encoder {}
unsafe fn num(i: i32) -> P { CFNumberCreate(null(), 3, &i as *const i32 as P) }
unsafe fn dict(k: &[P], v: &[P]) -> P { CFDictionaryCreate(null(), k.as_ptr(), v.as_ptr(), k.len() as isize, &kCFTypeDictionaryKeyCallBacks as *const _ as P, &kCFTypeDictionaryValueCallBacks as *const _ as P) }
impl Encoder {
  pub fn new(w: usize, h: usize) -> Self { unsafe { let mut s = null_mut(); let spec = dict(&[kVTVideoEncoderSpecification_EnableLowLatencyRateControl, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder], &[kCFBooleanTrue, kCFBooleanTrue]);
    let r = VTCompressionSessionCreate(null(), w as i32, h as i32, u32::from_be_bytes(*b"avc1"), spec, null(), null(), done, null_mut(), &mut s); assert_eq!(r, 0, "encoder");
    VTSessionSetProperty(s, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue); VTSessionSetProperty(s, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse); VTSessionSetProperty(s, kVTCompressionPropertyKey_AverageBitRate, num(8_000_000)); VTSessionSetProperty(s, kVTCompressionPropertyKey_ExpectedFrameRate, num(60));
    VTSessionSetProperty(s, kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2); VTSessionSetProperty(s, kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2); VTSessionSetProperty(s, kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2);
    let mut hw = null(); let r = VTSessionCopyProperty(s, kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, null(), &mut hw as *mut P); let mut id: P = null(); let r2 = VTSessionCopyProperty(s, kVTCompressionPropertyKey_EncoderID, null(), &mut id as *mut P); let mut buf = null_mut(); CVPixelBufferCreate(null(), w, h, u32::from_be_bytes(*b"BGRA"), dict(&[kCVPixelBufferIOSurfacePropertiesKey], &[dict(&[], &[])]), &mut buf); Encoder { s, buf, w, h, n: 0, hardware: hw == kCFBooleanTrue } } }
  pub fn size(&self) -> (usize, usize) { (self.w, self.h) }
  /// bpp 3 (RGB) or 4 (RGBA); waits for the encoded frame.
  pub fn encode(&mut self, px: &[u8], bpp: usize) -> Vec<u8> { unsafe { let t0 = crate::now(); CVPixelBufferLockBaseAddress(self.buf, 0); let (b, st) = (CVPixelBufferGetBaseAddress(self.buf), CVPixelBufferGetBytesPerRow(self.buf));
    for y in 0..self.h { let d = std::slice::from_raw_parts_mut(b.add(y * st), self.w * 4); let s = &px[y * self.w * bpp..(y + 1) * self.w * bpp]; for (o, i) in d.chunks_exact_mut(4).zip(s.chunks_exact(bpp)) { o[0] = i[2]; o[1] = i[1]; o[2] = i[0]; o[3] = 255 } }
    CVPixelBufferUnlockBaseAddress(self.buf, 0); COPY.fetch_add(crate::now() - t0, std::sync::atomic::Ordering::Relaxed); let mut out: Vec<u8> = vec![]; self.n += 1; let t = CMTime { value: self.n * 16, scale: 1000, flags: 1, epoch: 0 }; let inv = CMTime { value: 0, scale: 0, flags: 0, epoch: 0 };
    let r = VTCompressionSessionEncodeFrame(self.s, self.buf, t, inv, null(), &mut out as *mut _ as M, null_mut()); assert_eq!(r, 0, "encode"); VTCompressionSessionCompleteFrames(self.s, inv); out } } }
impl Drop for Encoder { fn drop(&mut self) { unsafe { VTCompressionSessionInvalidate(self.s); CFRelease(self.s); CFRelease(self.buf) } } }
```

### Both ways: watch, tap and type (`main.rs`)

```rust
//! droidprobe <source> <command> ...   source: scrcpy[,key=value...] | grpc | grpc-mmap | grpc-h264 | grpc-mmap-h264, with an optional /2 for half size
//! env: SERIAL, SCRCPY (server file), GRPC (host:port), TOKEN
use droidprobe::Decoder; use std::{io::{Read, Write}, net::TcpStream, process::{Child, Command, Stdio}, sync::mpsc::*, time::{Duration, Instant}};
mod enc; pub mod emu { tonic::include_proto!("android.emulation.control"); }
use emu::{emulator_controller_client::EmulatorControllerClient as Client, input_event::Type as It, *}; use tonic::{metadata::MetadataValue, transport::{Channel, Endpoint}, Request};
extern "C" { fn clock_gettime_nsec_np(c: i32) -> u64; fn mmap(a: *mut u8, l: usize, p: i32, f: i32, fd: i32, o: i64) -> *mut u8; }
fn now() -> u64 { unsafe { clock_gettime_nsec_np(8) } }
fn env(k: &str, d: &str) -> String { std::env::var(k).unwrap_or(d.into()) }
fn adb(a: &[&str]) -> Command { let mut c = Command::new("adb"); c.args(["-s", &env("SERIAL", "emulator-5640")]).args(a); c }
fn ms(m: u64) { std::thread::sleep(Duration::from_millis(m)) }
/// got: arrived at the host; ready: decoded (or, for raw images, copied out); y: brightness at (1/2, 3/4)
struct Frame { got: u64, ready: u64, y: u8, w: usize, h: usize, bytes: usize, enc: f64, dec: f64, au: Vec<u8>, note: String }
enum In { Down(f64, f64, u64), Move(f64, f64, u64), Up(f64, f64, u64), Key(&'static str, u32), Text(String), Clip(String, bool), Rotate, Scroll(f64, f64, f64), Raw(Vec<u8>) }
struct Dev { frames: Receiver<Frame>, input: Sender<In>, server: Option<Child>, size: (usize, usize), _rt: Option<tokio::runtime::Runtime> }
impl Drop for Dev { fn drop(&mut self) { if let Some(c) = &mut self.server { ms(300); c.kill().ok(); c.wait().ok(); } } }
fn scrcpy(opts: &str) -> Dev { let scid = now() as u32 & 0x7fffffff; let name = format!("scrcpy_{scid:08x}"); let port = 27000 + scid % 900; let t0 = now();
  adb(&["push", &env("SCRCPY", "dl/scrcpy-server-v5.2"), "/data/local/tmp/shelbi-scrcpy.jar"]).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
  adb(&["forward", &format!("tcp:{port}"), &format!("localabstract:{name}")]).stdout(Stdio::null()).status().unwrap();
  let extra = opts.replace(',', " "); let cmd = format!("CLASSPATH=/data/local/tmp/shelbi-scrcpy.jar app_process / com.genymobile.scrcpy.Server 5.2 scid={scid:08x} log_level=debug audio=false tunnel_forward=true {extra}");
  let log = std::fs::File::create("out/scrcpy-server.log").unwrap(); let child = adb(&["shell", &cmd]).stdin(Stdio::null()).stdout(log.try_clone().unwrap()).stderr(log).spawn().unwrap();
  let mut v; loop { v = TcpStream::connect(("127.0.0.1", port as u16)).unwrap(); let mut b = [0]; v.set_read_timeout(Some(Duration::from_secs(5))).ok(); if matches!(v.read(&mut b), Ok(1)) { break } ms(20); assert!(now() - t0 < 15_000_000_000, "scrcpy server didn't start") }
  v.set_read_timeout(None).ok(); v.set_nodelay(true).ok(); let c = TcpStream::connect(("127.0.0.1", port as u16)).unwrap(); c.set_nodelay(true).ok(); adb(&["forward", "--remove", &format!("tcp:{port}")]).status().ok();
  let (tx, frames) = channel(); let (itx, irx) = channel::<In>(); let sz = std::sync::Arc::new(std::sync::Mutex::new((0usize, 0usize))); let sz2 = sz.clone();
  std::thread::spawn(move || { let mut hd = [0u8; 64 + 4]; if v.read_exact(&mut hd).is_err() { return } eprintln!("device {:?} codec {:?}, connected after {:.0} ms", String::from_utf8_lossy(&hd[..64]).trim_end_matches('\0'), String::from_utf8_lossy(&hd[64..]), (now() - t0) as f64 / 1e6);
    let mut dec = Decoder::default(); let mut cfg = vec![]; let mut note = String::new(); loop { let mut h = [0u8; 12]; if v.read_exact(&mut h).is_err() { return }
      if h[0] & 0x80 != 0 { let w = u32::from_be_bytes(h[4..8].try_into().unwrap()) as usize; let hh = u32::from_be_bytes(h[8..].try_into().unwrap()) as usize; *sz2.lock().unwrap() = (w, hh); note = format!("session {w}x{hh}"); continue }
      let n = u32::from_be_bytes(h[8..].try_into().unwrap()) as usize; let mut d = vec![0; n]; if v.read_exact(&mut d).is_err() { return } let got = now();
      if h[0] & 0x40 != 0 { cfg = d; continue } let mut au = std::mem::take(&mut cfg); au.extend(d);
      match dec.decode(&au) { Ok(p) => { let t = now(); let q = dec.to_601(&p).unwrap(); let ready = now(); let (w, hh) = p.size(); if note.starts_with("session") { note += &format!(", decoded {w}x{hh} {} matrix={} hardware={}", p.format(), p.matrix(), dec.hardware) }
        if tx.send(Frame { got, ready, y: q.at(0.5, 0.75).0, w, h: hh, bytes: au.len(), enc: 0.0, dec: (t - got) as f64 / 1e6, au, note: std::mem::take(&mut note) }).is_err() { return } } Err(e) => eprintln!("decode error: {e}") } } });
  std::thread::spawn(move || { let mut c = c; let mut r = c.try_clone().unwrap(); std::thread::spawn(move || { let mut b = [0; 4096]; while let Ok(n) = r.read(&mut b) { if n == 0 { break } eprintln!("device message: type {} {:?}", b[0], String::from_utf8_lossy(&b[1..n])); } });
    for i in irx { let s = *sz.lock().unwrap(); let pos = |m: &mut Vec<u8>, x: f64, y: f64| { m.extend(((x * s.0 as f64) as i32).to_be_bytes()); m.extend(((y * s.1 as f64) as i32).to_be_bytes()); m.extend((s.0 as u16).to_be_bytes()); m.extend((s.1 as u16).to_be_bytes()) };
      let touch = |a: u8, x, y, id: u64| { let mut m = vec![2, a]; m.extend(id.to_be_bytes()); pos(&mut m, x, y); m.extend(if a == 1 { [0, 0] } else { [255, 255] }); m.extend([0; 8]); m };
      let m = match i { In::Down(x, y, id) => touch(0, x, y, id), In::Move(x, y, id) => touch(2, x, y, id), In::Up(x, y, id) => touch(1, x, y, id),
        In::Key(_, k) => { let mut m = vec![]; for a in [0u8, 1] { m.extend([0, a]); m.extend(k.to_be_bytes()); m.extend([0; 8]) } m } In::Text(t) => { let mut m = vec![1]; m.extend((t.len() as u32).to_be_bytes()); m.extend(t.as_bytes()); m }
        In::Clip(t, paste) => { let mut m = vec![9]; m.extend(7u64.to_be_bytes()); m.push(paste as u8); m.extend((t.len() as u32).to_be_bytes()); m.extend(t.as_bytes()); m } In::Rotate => vec![11],
        In::Scroll(x, y, v) => { let mut m = vec![3]; pos(&mut m, x, y); m.extend([0, 0]); m.extend(((v / 16.0 * 32767.0) as i16).to_be_bytes()); m.extend([0; 4]); m } In::Raw(m) => m };
      if c.write_all(&m).is_err() { return } } });
  Dev { frames, input: itx, server: Some(child), size: (0, 0), _rt: None } }
fn auth<T>(t: T) -> Request<T> { let mut r = Request::new(t); if let Ok(k) = std::env::var("TOKEN") { r.metadata_mut().insert("authorization", MetadataValue::try_from(format!("Bearer {k}")).unwrap()); } r }
fn grpc(src: &str, half: bool) -> Dev { let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap(); let (h264, shm) = (src.contains("h264"), src.contains("mmap")); let bpp = if src.contains("rgb888") { 3 } else { 4 };
  let mut c = rt.block_on(async { let ch: Channel = Endpoint::from_shared(format!("http://{}", env("GRPC", "127.0.0.1:8640"))).unwrap().tcp_nodelay(true).initial_stream_window_size(32 << 20).initial_connection_window_size(64 << 20).connect().await.unwrap(); Client::new(ch).max_decoding_message_size(64 << 20) });
  let (dw, dh) = (1080usize, 2400usize); let path = std::path::PathBuf::from(env("SHM", "/none")); let len = dw * dh * 4; let mut map: usize = 0;
  if shm { let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap(); f.set_len(len as u64).unwrap(); use std::os::fd::AsRawFd; let p = unsafe { mmap(std::ptr::null_mut(), len, 3, 1, f.as_raw_fd(), 0) }; assert!(p as isize != -1); map = p as usize }
  let fmt = ImageFormat { format: if bpp == 3 { image_format::ImgFormat::Rgb888 } else { image_format::ImgFormat::Rgba8888 } as i32, width: if half { dw as u32 / 2 } else { 0 }, height: if half { dh as u32 / 2 } else { 0 }, transport: shm.then(|| ImageTransport { channel: 1, handle: format!("file://{}", path.display()) }), ..Default::default() };
  let (tx, frames) = channel(); let mut c1 = c.clone(); let slot: std::sync::Arc<(std::sync::Mutex<Option<(u64, Image)>>, std::sync::Condvar)> = Default::default(); let rslot = slot.clone(); // only the newest image waits
  rt.spawn(async move { let mut s = match c1.stream_screenshot(auth(fmt)).await { Ok(s) => s.into_inner(), Err(e) => { eprintln!("streamScreenshot: {e}"); return } }; loop { match s.message().await { Ok(Some(m)) => { let t = now(); *rslot.0.lock().unwrap() = Some((t, m)); rslot.1.notify_one(); } Ok(None) => { eprintln!("stream ended"); return } Err(e) => { eprintln!("stream error: {e}"); return } } } });
  let (dtx, drx) = channel::<Frame>(); let tx2 = tx.clone();
  std::thread::spawn(move || { let mut dec = Decoder::default(); for mut f in drx { let t = now(); let p = dec.decode(&f.au).unwrap(); let t2 = now(); let q = dec.to_601(&p).unwrap(); f.y = q.at(0.5, 0.75).0; f.ready = now(); f.dec = (t2 - t) as f64 / 1e6; if !f.note.is_empty() { f.note += &format!(", decoded {:?} {} matrix={} hardware={}", p.size(), p.format(), p.matrix(), dec.hardware) } if tx2.send(f).is_err() { return } } });
  std::thread::spawn(move || { let mut en: Option<enc::Encoder> = None; let mut last = (0, 0); let mut seq = 0; loop { let (got, m) = { let mut g = slot.0.lock().unwrap(); while g.is_none() { g = slot.1.wait(g).unwrap() } g.take().unwrap() }; let f = m.format.unwrap(); let (w, h) = (f.width as usize, f.height as usize); if w == 0 { eprintln!("empty image"); continue }
      let px: &[u8] = if shm { unsafe { std::slice::from_raw_parts(map as *const u8, w * h * bpp) } } else { &m.image }; let mut note = String::new(); if (w, h) != last { last = (w, h); note = format!("image {w}x{h}, {} bytes inline, rotation {:?}", m.image.len(), f.rotation.map(|r| r.rotation)) } if m.seq > seq + 1 && seq > 0 { note += &format!(" skipped {}", m.seq - seq - 1) } seq = m.seq;
      if h264 { if en.as_ref().map(|e| e.size()) != Some((w, h)) { en = Some(enc::Encoder::new(w, h)) } let t = now(); let au = en.as_mut().unwrap().encode(px, bpp); let e = (now() - t) as f64 / 1e6; if dtx.send(Frame { got, ready: 0, y: 0, w, h, bytes: au.len(), enc: e, dec: 0.0, au, note }).is_err() { return } }
      else { let y = px[(h * 3 / 4 * w + w / 2) * bpp + 1]; if tx.send(Frame { got, ready: now(), y, w, h, bytes: w * h * bpp, enc: 0.0, dec: 0.0, au: vec![], note }).is_err() { return } } } });
  let (itx, irx) = channel::<In>(); let (etx, erx) = tokio::sync::mpsc::unbounded_channel::<InputEvent>(); let mut c2 = c.clone(); rt.spawn(async move { let r = c2.stream_input_event(auth(tokio_stream::wrappers::UnboundedReceiverStream::new(erx))).await; if let Err(e) = r { eprintln!("input stream: {e}") } });
  let h = rt.handle().clone(); std::thread::spawn(move || { let mut rot = 0; for i in irx { let t = |x: f64, y: f64, id: u64, p: i32| It::TouchEvent(TouchEvent { touches: vec![Touch { x: (x * dw as f64) as i32, y: (y * dh as f64) as i32, identifier: (id % 10) as i32, pressure: p, ..Default::default() }], display: 0 });
      let e = match i { In::Down(x, y, id) | In::Move(x, y, id) => t(x, y, id, 512), In::Up(x, y, id) => t(x, y, id, 0), In::Key(k, _) => It::KeyEvent(KeyboardEvent { event_type: 2, key: k.into(), ..Default::default() }), In::Text(s) => It::KeyEvent(KeyboardEvent { text: s, ..Default::default() }),
        In::Clip(s, _) => { let r = h.block_on(c.set_clipboard(auth(ClipData { text: s }))); eprintln!("setClipboard {:?}", r.map(|_| "ok")); continue }
        In::Rotate => { rot = (rot + 90) % 360; let v = PhysicalModelValue { target: 1, status: 0, value: Some(ParameterValue { data: vec![0.0, 0.0, rot as f32] }), interpolation: 1 }; let r = h.block_on(c.set_physical_model(auth(v))); eprintln!("setPhysicalModel {rot}: {:?}", r.map(|_| "ok")); continue }
        In::Scroll(_, _, v) => It::WheelEvent(WheelEvent { dx: 0, dy: (v * 120.0) as i32, display: 0 }), In::Raw(m) => { let v = PhysicalModelValue { target: 1, status: 0, value: Some(ParameterValue { data: vec![0.0, 0.0, String::from_utf8(m).unwrap().parse().unwrap()] }), interpolation: 1 }; let r = h.block_on(c.set_physical_model(auth(v))); eprintln!("setPhysicalModel {:?}", r.map(|_| "ok")); continue } }; etx.send(InputEvent { r#type: Some(e) }).ok(); } });
  Dev { frames, input: itx, server: None, size: (dw, dh), _rt: Some(rt) } }
fn stats(name: &str, v: &mut Vec<f64>) { if v.is_empty() { println!("{name}: none"); return } v.sort_by(|a, b| a.total_cmp(b)); let q = |p: f64| v[((v.len() - 1) as f64 * p) as usize]; println!("{name}: n={} min {:.1} median {:.1} p90 {:.1} max {:.1} ms", v.len(), v[0], q(0.5), q(0.9), v[v.len() - 1]); }
fn main() { let a: Vec<String> = std::env::args().collect(); let num = |i: usize, d: f64| a.get(i).and_then(|s| s.parse().ok()).unwrap_or(d); let t0 = now();
  if a[1] == "bars" { let f = std::fs::read(&a[2]).unwrap(); let mut d = Decoder::default(); let (mut i, mut last) = (0, None); while i + 4 <= f.len() { let n = u32::from_be_bytes(f[i..i + 4].try_into().unwrap()) as usize; last = Some(d.decode(&f[i + 4..i + 4 + n]).unwrap()); i += 4 + n }
    let p = last.unwrap(); let q = d.to_601(&p).unwrap(); for k in 0..7 { let c = |(y, b, r): (u8, u8, u8)| { let (y, b, r) = (y as f64, b as f64 - 128.0, r as f64 - 128.0); format!("({:.0}, {:.0}, {:.0})", (y + 1.402 * r).clamp(0.0, 255.0), (y - 0.3441 * b - 0.7141 * r).clamp(0.0, 255.0), (y + 1.772 * b).clamp(0.0, 255.0)) }; let at = (0.5, (700.0 + 200.0 * k as f64) / 2400.0); println!("band {k}: as it arrives {} after the color step {}", c(p.at(at.0, at.1)), c(q.at(at.0, at.1))); } return }
  let (src, half) = a[1].strip_suffix("/2").map_or((a[1].as_str(), false), |s| (s, true));
  let mut dev = if let Some(o) = src.strip_prefix("scrcpy") { let mut o = o.trim_start_matches(',').to_string(); if half { o += ",max_size=1200" } scrcpy(&o) } else { grpc(src, half) };
  match a[2].as_str() {
    "stream" => { let secs = num(3, 10.0); let mut end = Instant::now() + Duration::from_secs(20); let (mut n, mut bytes, mut last, mut gaps, mut en, mut de, mut rd, mut keep) = (0, 0, 0u64, vec![], vec![], vec![], vec![], vec![]);
      while let Ok(f) = dev.frames.recv_timeout(end.saturating_duration_since(Instant::now())) { if n == 0 { println!("first frame after {:.0} ms, {} bytes", (f.ready - t0) as f64 / 1e6, f.bytes); end = Instant::now() + Duration::from_secs_f64(secs) } else { gaps.push((f.got - last) as f64 / 1e6) } last = f.got;
        if !f.note.is_empty() && !f.note.starts_with(" skipped") { println!("{}", f.note) } n += 1; bytes += f.bytes; en.push(f.enc); de.push(f.dec); rd.push((f.ready - f.got) as f64 / 1e6); if a.get(4).is_some() { keep.extend((f.au.len() as u32).to_be_bytes()); keep.extend(&f.au) } }
      println!("{n} frames in {secs} s = {:.1} fps, {:.2} Mbit/s", n as f64 / secs, bytes as f64 * 8.0 / secs / 1e6); stats("gap", &mut gaps); stats("host encode", &mut en); stats("decode", &mut de); stats("arrived to ready", &mut rd); println!("copy to encoder: {:.1} ms a frame", enc::COPY.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e6 / n.max(1) as f64); if let Some(p) = a.get(4) { std::fs::write(p, keep).unwrap() } }
    "taps" => { let n = num(3, 40.0) as usize; let mut y = dev.frames.recv_timeout(Duration::from_secs(10)).expect("no first frame").y; ms(1200); while let Ok(f) = dev.frames.try_recv() { y = f.y } let (mut arrive, mut ready, mut lost) = (vec![], vec![], 0);
      for i in 0..n { let t = now(); dev.input.send(In::Down(0.5, 0.6, 1)).unwrap(); let end = Instant::now() + Duration::from_secs(2); let mut hit = false; while let Ok(f) = dev.frames.recv_timeout(end.saturating_duration_since(Instant::now())) { if (f.y as i32 - y as i32).abs() > 100 { y = f.y; arrive.push((f.got - t) as f64 / 1e6); ready.push((f.ready - t) as f64 / 1e6); println!("tap {i} {:.1}", (f.ready - t) as f64 / 1e6); hit = true; break } }
        if !hit { lost += 1 } ms(40); dev.input.send(In::Up(0.5, 0.6, 1)).unwrap(); ms(300 + (i as u64 * 37) % 90); while let Ok(f) = dev.frames.try_recv() { y = f.y } }
      stats("tap to frame arrived", &mut arrive); stats("tap to frame decoded and ready to paint", &mut ready); println!("lost {lost}"); }
    // steps: tap:x,y drag:x1,y1,x2,y2 pinch text:abc paste:abc clip:abc key:Back rotate scroll:x,y,v wait:ms ; positions are fractions of the picture
    "input" => { dev.frames.recv_timeout(Duration::from_secs(10)).expect("no first frame"); ms(300); for s in &a[3..] { let (k, r) = s.split_once(':').unwrap_or((s, "")); let p: Vec<f64> = r.split(',').filter_map(|x| x.parse().ok()).collect(); let go = |i| dev.input.send(i).unwrap();
        match k { "tap" => { go(In::Down(p[0], p[1], 1)); ms(40); go(In::Up(p[0], p[1], 1)) } "drag" => { go(In::Down(p[0], p[1], 1)); for i in 1..=20 { let f = i as f64 / 20.0; ms(16); go(In::Move(p[0] + (p[2] - p[0]) * f, p[1] + (p[3] - p[1]) * f, 1)) } go(In::Up(p[2], p[3], 1)) }
          "pinch" => { go(In::Down(0.45, 0.6, 1)); go(In::Down(0.55, 0.6, 2)); for i in 1..=10 { let f = i as f64 * 0.02; ms(16); go(In::Move(0.45 - f, 0.6, 1)); go(In::Move(0.55 + f, 0.6, 2)) } go(In::Up(0.25, 0.6, 1)); go(In::Up(0.75, 0.6, 2)) }
          "text" => go(In::Text(r.into())), "clip" => go(In::Clip(r.into(), false)), "paste" => go(In::Clip(r.into(), true)), "rotate" => go(In::Rotate), "tilt" => go(In::Raw(r.as_bytes().to_vec())), "scroll" => go(In::Scroll(p[0], p[1], p[2])), "wait" => ms(p[0] as u64),
          "key" => go(match r { "Back" => In::Key("GoBack", 4), "Home" => In::Key("GoHome", 3), "Recents" => In::Key("AppSwitch", 187), "Delete" => In::Key("Backspace", 67), "Enter" => In::Key("Enter", 66), "Left" => In::Key("ArrowLeft", 21), "Paste" => In::Key("Paste", 279), _ => panic!("{r}") }), _ => panic!("{k}") }
        ms(5); while let Ok(f) = dev.frames.try_recv() { if !f.note.is_empty() && !f.note.starts_with(" skipped") { println!("after {s}: {}", f.note) } } } ms(300); while let Ok(f) = dev.frames.try_recv() { if !f.note.is_empty() && !f.note.starts_with(" skipped") { println!("end: {}", f.note) } } }
    _ => panic!() } dev.size = dev.size; }
```

### CPU and memory (`usage.py`)

```python
"""usage.py <label> <secs> <emulator pid>: CPU (percent of one core, from CPU time used) and memory footprint."""
import ctypes, subprocess, sys, time, os
lib = ctypes.CDLL("/usr/lib/libproc.dylib"); sysl = ctypes.CDLL(None)
class TB(ctypes.Structure): _fields_ = [("n", ctypes.c_uint32), ("d", ctypes.c_uint32)]
tb = TB(); sysl.mach_timebase_info(ctypes.byref(tb))
class RU(ctypes.Structure): _fields_ = [("uuid", ctypes.c_uint8 * 16), ("user", ctypes.c_uint64), ("sys", ctypes.c_uint64), ("a", ctypes.c_uint64 * 3), ("wired", ctypes.c_uint64), ("rss", ctypes.c_uint64), ("foot", ctypes.c_uint64), ("rest", ctypes.c_uint64 * 40)]
def ru(p):
    r = RU(); return (0, 0) if lib.proc_pid_rusage(p, 4, ctypes.byref(r)) else ((r.user + r.sys) * tb.n / tb.d / 1e9, r.foot)
def ps(): return [l.split(None, 3) for l in subprocess.run(["ps", "-Axo", "pid=,ppid=,cputime=,command="], capture_output=True, text=True).stdout.splitlines()]
def secs(t):
    s = 0.0
    for x in t.replace("-", ":").split(":"): s = s * 60 + float(x)
    return s
label, n, emu = sys.argv[1], float(sys.argv[2]), int(sys.argv[3])
rows = ps(); g = {"emulator": [emu]}
for name, f in {"netsimd": lambda r: "netsimd" in r[3] and int(r[1]) == emu, "crashpad": lambda r: "monitor-pid=%d" % emu in r[3], "adb server": lambda r: "tcp:5137 fork-server" in r[3], "probe (+ adb shell)": lambda r: "droidprobe" in r[3].split(" ")[0] or "scrcpy.Server" in r[3],
  "VTEncoder (all users)": lambda r: "VTEncoderXPC" in r[3].split(" ")[0], "VTDecoder (all users)": lambda r: "VTDecoderXPC" in r[3].split(" ")[0], "videocodecd": lambda r: "videocodecd" in r[3].split(" ")[0]}.items():
    p = [int(r[0]) for r in rows if f(r)]
    if p: g[name] = p
c0 = {int(r[0]): secs(r[2]) for r in rows}; a = {p: ru(p) for v in g.values() for p in v}; t0 = time.time(); time.sleep(n); b = {p: ru(p) for p in a}; dt = time.time() - t0; c1 = {int(r[0]): secs(r[2]) for r in ps()}
print(f"== {label} ({dt:.1f} s, load {os.getloadavg()[0]:.0f})")
for k, v in g.items():
    own = all(a[p][1] for p in v); use = sum(max(0, b[p][0] - a[p][0]) for p in v) if own else sum(max(0, c1.get(p, 0) - c0.get(p, 0)) for p in v)
    print(f"  {k:24} {100 * use / dt:6.1f}%  {sum(b[p][1] for p in v) / 1048576:7.0f} MB  {len(v)} proc")
```

### The test app (`Pad.java`)

```java
package dev.shelbi.spike.pad;
import android.app.Activity; import android.content.res.Configuration; import android.graphics.*; import android.os.*; import android.text.*; import android.util.Log;
import android.view.*; import android.widget.*;
/** Touch pad: flips black/white on touch down, logs what arrives, shows typed text. Extra "mode": move, bars or type. */
public class Pad extends Activity {
  static void log(String s) { Log.i("SpikePad", SystemClock.uptimeMillis() + " " + s); }
  class Board extends View {
    boolean on; String mode; int n; Bitmap img;
    Board(String m) { super(Pad.this); mode = m; if (m.equals("move")) { img = Bitmap.createBitmap(1080, 2400, Bitmap.Config.ARGB_8888); Canvas c = new Canvas(img); Paint p = new Paint();
      for (int y = 0; y < 45; y++) for (int x = 0; x < 20; x++) { p.setColor(Color.HSVToColor(new float[]{((x * 7 + y * 3) % 45) * 8f, .8f, .9f})); c.drawRect(x * 54, y * 54, x * 54 + 51, y * 54 + 51, p); } } }
    @Override protected void onDraw(Canvas c) { c.drawColor(on ? Color.WHITE : Color.BLACK);
      if (mode.equals("move")) { n++; c.drawBitmap(img, 0, Math.abs((n * 16) % 1600 - 800) - 400, null); postInvalidateOnAnimation(); }
      if (mode.equals("bars")) { int[] k = {0xffff0000, 0xff00ff00, 0xff0000ff, 0xffffffff, 0xff000000, 0xff808080, 0xffff8000}; Paint p = new Paint(); for (int i = 0; i < 7; i++) { p.setColor(k[i]); c.drawRect(0, 600 + i * 200, getWidth(), 800 + i * 200, p); } } }
    @Override public boolean onTouchEvent(MotionEvent e) { int a = e.getActionMasked(); String w = a == 0 ? "down" : a == 1 ? "up" : a == 2 ? "move" : a == 3 ? "cancel" : a == 5 ? "down2" : a == 6 ? "up2" : "a" + a;
      if (a == 0) { on = !on; invalidate(); } StringBuilder b = new StringBuilder(w + " " + e.getPointerCount()); for (int i = 0; i < e.getPointerCount(); i++) b.append(" " + (int) e.getX(i) + "," + (int) e.getY(i)); log(b.toString()); return true; }
    @Override public boolean onGenericMotionEvent(MotionEvent e) { log("generic " + e.getActionMasked() + " v" + e.getAxisValue(MotionEvent.AXIS_VSCROLL)); return true; }
    @Override protected void onSizeChanged(int w, int h, int a, int b) { log("size " + w + "x" + h); }
  }
  void show(android.content.Intent i) { String m = i.getStringExtra("mode"); if (m == null) m = "pad"; FrameLayout f = new FrameLayout(this); f.addView(new Board(m));
    if (m.equals("type")) { EditText t = new EditText(this); t.setBackgroundColor(Color.YELLOW); t.setTextColor(Color.BLACK); t.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
      FrameLayout.LayoutParams p = new FrameLayout.LayoutParams(900, 160); p.leftMargin = 90; p.topMargin = 300; f.addView(t, p); t.requestFocus();
      t.addTextChangedListener(new TextWatcher() { public void beforeTextChanged(CharSequence s, int a, int b, int c) {} public void onTextChanged(CharSequence s, int a, int b, int c) {} public void afterTextChanged(Editable s) { log("text " + s); } }); }
    setContentView(f); log("appear " + m); }
  @Override protected void onCreate(Bundle b) { super.onCreate(b); getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON); show(getIntent()); }
  @Override protected void onNewIntent(android.content.Intent i) { super.onNewIntent(i); show(i); }
  @Override public void onConfigurationChanged(Configuration c) { super.onConfigurationChanged(c); log("orientation " + (c.orientation == 2 ? "landscape" : "portrait") + " rotation " + getDisplay().getRotation()); }
  @Override public boolean dispatchKeyEvent(KeyEvent e) { log("key " + KeyEvent.keyCodeToString(e.getKeyCode()) + " " + (e.getAction() == 0 ? "down" : "up")); return super.dispatchKeyEvent(e); }
  @Override public void onPause() { super.onPause(); log("pause finishing=" + isFinishing()); }
  @Override public void onResume() { super.onResume(); log("resume"); }
}
```

### Build the test app without Gradle (`app.sh`)

```sh
#!/bin/zsh
# build the test app with no Gradle: javac, d8, aapt2, zipalign, apksigner
export JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"; export PATH="$JAVA_HOME/bin:$PATH"; BT=$SDK/build-tools/36.0.0; J=$SDK/platforms/android-37.0/android.jar; cd $W/app; set -e
javac -Xlint:-options -source 11 -target 11 -cp $J -d out/classes $(find src -name '*.java'); $BT/d8 --lib $J --min-api 30 --output out $(find out/classes -name '*.class')
$BT/aapt2 link -o out/u.apk -I $J --manifest AndroidManifest.xml; (cd out && zip -q u.apk classes.dex); $BT/zipalign -f 4 out/u.apk out/a.apk
[ -f out/k.jks ] || keytool -genkeypair -keystore out/k.jks -storepass spikespike -keypass spikespike -alias s -keyalg RSA -validity 100 -dname CN=spike
$BT/apksigner sign --ks out/k.jks --ks-pass pass:spikespike --out out/pad.apk out/a.apk 2>/dev/null
```

## Found while building the pane (`sim-pane`)

## Found while building the pane (`sim-pane`)

Measured on mac2 (M2, 16 GB, macOS 26.4, Xcode 26.2, iOS 26.3, idb_companion
1.8.0) with a device made for the test, through the pane's own link, model and
decoder (`desktop/src/platform/sim_video.rs`, the `live_simulator` test, which
runs against any host: `SHELBI_LIVE_SIM_SOCK=<sock> cargo test live_simulator --
--ignored --nocapture`).

- **Delay.** From sending a touch-down, on a still screen, to the next decoded
  picture: 22, 38, 41 and 49 ms, and 217 ms for the first touch after
  connecting (idb opening its input stream). Drawing adds a frame. Under the
  100 ms target except the first touch.
- **Rotation on Xcode 26 needs the last picture turned again.** The status
  says `turn: 90` and the new sides, but no picture comes, because the
  picture only comes when the screen changes and an iPhone's home screen
  doesn't rotate. The decoder keeps the last picture after the color step and
  turns it again when `turn` changes (`Decoder::again`). Both turns tested.
  Xcode 27.2 is not tested here (it is on the hub, which this worktree can't
  reach for a window).
- **The first picture after connecting** wasn't seen in the old shape here.
  The pane turns it by the status's `turn` either way.
- **Colors.** The BT.709 to BT.601 step is in. On Xcode 27 and later (read
  from the status's `tools`) the step also goes back to Display P3 primaries.
  Not looked at on Xcode 27.2: the saturated reds and greens there are still
  expected to be a little off until idb allows for P3.
- **Pinch** is one finished pinch on release, about the screen's middle, the
  scale from how far the pointer moved from the middle. Done on the device.
- **Paste** types the text. `ok🙂` was typed as `ok`, and the host's answer
  named the emoji, which the pane says.
- **Watching.** After `Unwatch`, no picture came in 2 s. The pane watches while
  it is drawn and unwatches 750 ms after pictures stop being drawn, so a hidden
  pane decodes nothing.
- **Light, dark and text size** go through the host (`simctl ui`), not the
  client, so they work without touch.
