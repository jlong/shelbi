//! The **simulator protocol**: what a client (a pane, the CLI) and the
//! `shelbi-sim` process that owns one simulator say to each other over that
//! process's local socket.
//!
//! Frames are laid out as the session protocol's are (a `u32` big-endian
//! length counting the type byte and the payload, the type byte, the payload)
//! but are a protocol of their own, with its own type bytes:
//!
//! - [`ClientMessage`] and [`HostMessage`] are JSON.
//! - [`Picture`] is raw: the live screen, sent only to a client that asked to
//!   [`Watch`](ClientMessage::Watch). `[codec u8][flags u8][millis u64 BE][bytes]`.
//! - [`Image`] is raw: the answer to a [`Screenshot`](ClientMessage::Screenshot).
//!   `[seq u64 BE][PNG]`.
//!
//! Both ends open with a hello. A side that meets a JSON `kind` it doesn't know
//! reads it as `Unknown` and ignores it, and [`decode`] skips a frame type it
//! doesn't know, so either end can be the newer one: a simulator keeps the
//! binary it started with.
//!
//! Positions are in the device's points on the screen **as shown**: after the
//! turn [`SimScreen::turn`] asks for, with the origin at the top left. The host
//! converts them for the device.

use serde::{Deserialize, Serialize};

use crate::error::ProtoError;
use crate::frame::MAX_FRAME_LEN;

/// The version of this protocol a hello carries.
pub const SIM_PROTOCOL_VERSION: u16 = 1;

const LEN_PREFIX: usize = 4;
const CLIENT: u8 = 0x01;
const HOST: u8 = 0x02;
const PICTURE: u8 = 0x03;
const IMAGE: u8 = 0x04;

const PICTURE_HEADER: usize = 10;
const KEYFRAME: u8 = 1;

/// What a client asks of a simulator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientMessage {
    /// The first message: who is asking (`desktop`, `cli`), for the log.
    Hello { version: u16, client: String },
    /// Send the live screen from now on, starting with a picture that needs no
    /// earlier one. `scale` is the size wanted, 1.0 being the device's own
    /// pixels: the host sends at least that. Again with another scale changes it.
    Watch {
        #[serde(default = "full_size")]
        scale: f64,
    },
    /// Send no more of the live screen. The host captures only while someone
    /// watches.
    Unwatch,
    /// Touch, type or press. Answered by [`HostMessage::Done`] or
    /// [`HostMessage::Refused`] with the same `seq`.
    Input { seq: u64, input: SimInput },
    /// One picture of the screen, answered by an [`Image`] with the same `seq`.
    Screenshot { seq: u64 },
    /// How many [`Picture`]s and [`Image`]s the client has had on this
    /// connection, all told. A client watching through a relay sends it as
    /// each arrives, and the relay paces what it sends to it
    /// (`shelbi_client::relay::sims`); the relay keeps it, and a host ignores
    /// one.
    Seen { pictures: u64 },
    /// A message from a newer client.
    #[serde(other)]
    Unknown,
}

fn full_size() -> f64 {
    1.0
}

/// What the host says to a client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostMessage {
    /// The answer to a client's hello.
    Hello { version: u16, status: SimStatus },
    /// Something in the status changed.
    Status { status: SimStatus },
    /// The device took input `seq`. For a [`SimInput::Text`], `skipped` has
    /// the characters it couldn't type, which were left out.
    Done {
        seq: u64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        skipped: String,
    },
    /// Request `seq` failed, and why.
    Refused { seq: u64, error: String },
    /// A message from a newer host.
    #[serde(other)]
    Unknown,
}

/// A simulator as its host knows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SimStatus {
    /// Its id in the store: `s3`.
    pub id: String,
    /// The device's name: `iPhone 17`.
    pub device: String,
    /// Its system: `iOS 27.2`.
    pub os: String,
    pub phase: SimPhase,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The screen's size and how it is turned, once the device is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<SimScreen>,
    #[serde(default)]
    pub view: SimView,
    /// The tools that run it, for a client that has to know: `Xcode 27.2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimPhase {
    #[default]
    Starting,
    Running,
    Stopping,
    Failed,
}

/// The screen as it is to be shown.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SimScreen {
    /// Points across and down, after the turn.
    pub width: f64,
    pub height: f64,
    /// Pixels to a point.
    pub scale: f64,
    /// Degrees clockwise (0, 90, 180, 270) a client turns each [`Picture`] and
    /// [`Image`] by before showing it. Not 0 only where the tools send the
    /// picture upright whichever way the device is held (Xcode 26).
    #[serde(default)]
    pub turn: u16,
}

/// What can be done with a simulator's screen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimView {
    /// Live video. Without it a watcher gets a [`Codec::Png`] now and then.
    pub video: bool,
    /// Touch and typing.
    pub input: bool,
    /// Why not, when either is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// Something done to the device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum SimInput {
    /// A finger followed live. Between a `down` and its `up`, everyone else's
    /// input waits; a client that goes away has its finger lifted.
    Touch { phase: TouchPhase, x: f64, y: f64 },
    /// Two fingers followed live, as one is by `Touch`: a pinch, a turn, a drag
    /// with two. Android only.
    TwoTouch { phase: TouchPhase, at: [(f64, f64); 2] },
    Tap { x: f64, y: f64 },
    Swipe { from: (f64, f64), to: (f64, f64), millis: u32 },
    /// Two fingers around a point: `scale` above 1 spreads them.
    Pinch { x: f64, y: f64, scale: f64, millis: u32 },
    /// Typed as a hardware keyboard would. A character that isn't on the
    /// device's keyboard is left out, and named in the answer.
    Text { text: String },
    /// Keys held together, by USB HID usage: `[227, 4]` is Cmd+A.
    Keys { codes: Vec<u32> },
    Button { button: SimButton },
    /// Hold the device another way. Done when the screen has turned, or the app
    /// on it hasn't within a few seconds. Input behind it waits.
    Rotate { to: SimOrientation },
    /// Show the device's system in its dark appearance, or its light one. Works
    /// without touch too: it is a setting, not a gesture.
    Appearance { dark: bool },
    /// The size of text the device's apps are asked to use (Dynamic Type).
    /// Also a setting.
    TextSize { size: SimTextSize },
    /// Something a newer client can do.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchPhase {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimButton {
    Home,
    Lock,
    /// iOS only.
    Siri,
    VolumeUp,
    VolumeDown,
    /// Android only, as [`Recents`](Self::Recents) is.
    Back,
    /// The apps that were open.
    Recents,
}

impl SimButton {
    /// As a sentence names it: `Volume Up`.
    pub fn label(self) -> &'static str {
        match self {
            SimButton::Home => "Home",
            SimButton::Lock => "Lock",
            SimButton::Siri => "Siri",
            SimButton::VolumeUp => "Volume Up",
            SimButton::VolumeDown => "Volume Down",
            SimButton::Back => "Back",
            SimButton::Recents => "Recents",
        }
    }
}

/// Which way the device is held, named as iOS does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimOrientation {
    #[default]
    Portrait,
    PortraitUpsideDown,
    LandscapeLeft,
    LandscapeRight,
}

impl SimOrientation {
    pub fn is_landscape(self) -> bool {
        matches!(self, SimOrientation::LandscapeLeft | SimOrientation::LandscapeRight)
    }

    /// The way it is held after turning it a quarter to the left, as Apple's
    /// Simulator's Rotate Left does: portrait, then the home side to the right,
    /// upside down, the home side to the left.
    pub fn left(self) -> SimOrientation {
        match self {
            SimOrientation::Portrait => SimOrientation::LandscapeLeft,
            SimOrientation::LandscapeLeft => SimOrientation::PortraitUpsideDown,
            SimOrientation::PortraitUpsideDown => SimOrientation::LandscapeRight,
            SimOrientation::LandscapeRight => SimOrientation::Portrait,
        }
    }

    /// The other way round from [`Self::left`].
    pub fn right(self) -> SimOrientation {
        match self {
            SimOrientation::Portrait => SimOrientation::LandscapeRight,
            SimOrientation::LandscapeRight => SimOrientation::PortraitUpsideDown,
            SimOrientation::PortraitUpsideDown => SimOrientation::LandscapeLeft,
            SimOrientation::LandscapeLeft => SimOrientation::Portrait,
        }
    }
}

/// The text sizes iOS offers, smallest first, named as `simctl ui
/// content_size` names them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SimTextSize {
    ExtraSmall,
    Small,
    Medium,
    /// What a new device has.
    #[default]
    Large,
    ExtraLarge,
    ExtraExtraLarge,
    ExtraExtraExtraLarge,
    AccessibilityMedium,
    AccessibilityLarge,
    AccessibilityExtraLarge,
    AccessibilityExtraExtraLarge,
    AccessibilityExtraExtraExtraLarge,
}

impl SimTextSize {
    pub const ALL: [SimTextSize; 12] = [
        SimTextSize::ExtraSmall,
        SimTextSize::Small,
        SimTextSize::Medium,
        SimTextSize::Large,
        SimTextSize::ExtraLarge,
        SimTextSize::ExtraExtraLarge,
        SimTextSize::ExtraExtraExtraLarge,
        SimTextSize::AccessibilityMedium,
        SimTextSize::AccessibilityLarge,
        SimTextSize::AccessibilityExtraLarge,
        SimTextSize::AccessibilityExtraExtraLarge,
        SimTextSize::AccessibilityExtraExtraExtraLarge,
    ];

    /// `simctl ui <udid> content_size`'s name for it.
    pub fn simctl(self) -> &'static str {
        match self {
            SimTextSize::ExtraSmall => "extra-small",
            SimTextSize::Small => "small",
            SimTextSize::Medium => "medium",
            SimTextSize::Large => "large",
            SimTextSize::ExtraLarge => "extra-large",
            SimTextSize::ExtraExtraLarge => "extra-extra-large",
            SimTextSize::ExtraExtraExtraLarge => "extra-extra-extra-large",
            SimTextSize::AccessibilityMedium => "accessibility-medium",
            SimTextSize::AccessibilityLarge => "accessibility-large",
            SimTextSize::AccessibilityExtraLarge => "accessibility-extra-large",
            SimTextSize::AccessibilityExtraExtraLarge => "accessibility-extra-extra-large",
            SimTextSize::AccessibilityExtraExtraExtraLarge => "accessibility-extra-extra-extra-large",
        }
    }

    /// The ones an Android device tells apart: its Settings has seven sizes.
    pub const ANDROID: [SimTextSize; 7] = [
        SimTextSize::Small,
        SimTextSize::Large,
        SimTextSize::ExtraLarge,
        SimTextSize::ExtraExtraLarge,
        SimTextSize::ExtraExtraExtraLarge,
        SimTextSize::AccessibilityLarge,
        SimTextSize::AccessibilityExtraExtraExtraLarge,
    ];

    /// Android's `font_scale` for it: the nearest it has. A new device has 1.0.
    pub fn android(self) -> &'static str {
        match self {
            SimTextSize::ExtraSmall | SimTextSize::Small | SimTextSize::Medium => "0.85",
            SimTextSize::Large => "1.0",
            SimTextSize::ExtraLarge => "1.15",
            SimTextSize::ExtraExtraLarge => "1.3",
            SimTextSize::ExtraExtraExtraLarge | SimTextSize::AccessibilityMedium => "1.5",
            SimTextSize::AccessibilityLarge | SimTextSize::AccessibilityExtraLarge => "1.8",
            SimTextSize::AccessibilityExtraExtraLarge | SimTextSize::AccessibilityExtraExtraExtraLarge => "2.0",
        }
    }

    /// As a menu shows it for an Android device, whose sizes have no names.
    pub fn android_label(self) -> &'static str {
        match self.android() {
            "0.85" => "85%",
            "1.0" => "100% (Default)",
            "1.15" => "115%",
            "1.3" => "130%",
            "1.5" => "150%",
            "1.8" => "180%",
            _ => "200%",
        }
    }

    /// As a menu shows it: `Extra Large`, `Accessibility XXL`.
    pub fn label(self) -> &'static str {
        match self {
            SimTextSize::ExtraSmall => "Extra Small",
            SimTextSize::Small => "Small",
            SimTextSize::Medium => "Medium",
            SimTextSize::Large => "Large (Default)",
            SimTextSize::ExtraLarge => "Extra Large",
            SimTextSize::ExtraExtraLarge => "XX Large",
            SimTextSize::ExtraExtraExtraLarge => "XXX Large",
            SimTextSize::AccessibilityMedium => "Accessibility Medium",
            SimTextSize::AccessibilityLarge => "Accessibility Large",
            SimTextSize::AccessibilityExtraLarge => "Accessibility XL",
            SimTextSize::AccessibilityExtraExtraLarge => "Accessibility XXL",
            SimTextSize::AccessibilityExtraExtraExtraLarge => "Accessibility XXXL",
        }
    }
}

/// How a [`Picture`]'s bytes are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    /// One whole H.264 frame in Annex B form, its parameter sets on every
    /// keyframe. The size can change at a keyframe (a rotation), so read it
    /// there.
    H264 = 1,
    /// A whole PNG.
    Png = 2,
}

/// One picture of the live screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub codec: Codec,
    /// Whether it can be decoded with no earlier picture.
    pub keyframe: bool,
    /// Milliseconds since the host started, when it had the picture.
    pub millis: u64,
    pub bytes: Vec<u8>,
}

/// A screenshot: a PNG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub seq: u64,
    pub png: Vec<u8>,
}

/// Any frame of the protocol.
#[derive(Debug, Clone, PartialEq)]
pub enum SimFrame {
    Client(ClientMessage),
    Host(HostMessage),
    Picture(Picture),
    Image(Image),
}

impl SimFrame {
    /// The whole frame, length prefix and all.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let (kind, payload) = match self {
            SimFrame::Client(m) => (CLIENT, serde_json::to_vec(m)?),
            SimFrame::Host(m) => (HOST, serde_json::to_vec(m)?),
            SimFrame::Picture(p) => {
                let mut out = Vec::with_capacity(PICTURE_HEADER + p.bytes.len());
                out.push(p.codec as u8);
                out.push(if p.keyframe { KEYFRAME } else { 0 });
                out.extend(p.millis.to_be_bytes());
                out.extend(&p.bytes);
                (PICTURE, out)
            }
            SimFrame::Image(i) => {
                let mut out = i.seq.to_be_bytes().to_vec();
                out.extend(&i.png);
                (IMAGE, out)
            }
        };
        let len = payload.len() + 1;
        if len > MAX_FRAME_LEN {
            return Err(ProtoError::FrameTooLarge(len));
        }
        let mut out = Vec::with_capacity(LEN_PREFIX + len);
        out.extend((len as u32).to_be_bytes());
        out.push(kind);
        out.extend(payload);
        Ok(out)
    }
}

/// Read one frame from the front of `buf`: the frame, and how many bytes it
/// took. `Ok(None)` when `buf` holds no whole frame yet. A frame of a type this
/// build doesn't know is `(None, taken)`.
#[allow(clippy::type_complexity)]
pub fn decode(buf: &[u8]) -> Result<Option<(Option<SimFrame>, usize)>, ProtoError> {
    let Some(prefix) = buf.first_chunk::<LEN_PREFIX>() else {
        return Ok(None);
    };
    let len = u32::from_be_bytes(*prefix) as usize;
    if len > MAX_FRAME_LEN {
        return Err(ProtoError::FrameTooLarge(len));
    }
    if len == 0 {
        return Err(ProtoError::MalformedPayload { kind: "simulator" });
    }
    let end = LEN_PREFIX + len;
    let Some(body) = buf.get(LEN_PREFIX..end) else {
        return Ok(None);
    };
    let payload = &body[1..];
    let frame = match body[0] {
        CLIENT => Some(SimFrame::Client(serde_json::from_slice(payload)?)),
        HOST => Some(SimFrame::Host(serde_json::from_slice(payload)?)),
        PICTURE => decode_picture(payload)?.map(SimFrame::Picture),
        IMAGE => {
            let (seq, png) = payload.split_first_chunk::<8>().ok_or(ProtoError::MalformedPayload { kind: "image" })?;
            Some(SimFrame::Image(Image { seq: u64::from_be_bytes(*seq), png: png.to_vec() }))
        }
        _ => None,
    };
    Ok(Some((frame, end)))
}

/// `None` for a codec this build doesn't know.
fn decode_picture(payload: &[u8]) -> Result<Option<Picture>, ProtoError> {
    let (header, bytes) = payload
        .split_first_chunk::<PICTURE_HEADER>()
        .ok_or(ProtoError::MalformedPayload { kind: "picture" })?;
    let codec = match header[0] {
        1 => Codec::H264,
        2 => Codec::Png,
        _ => return Ok(None),
    };
    let millis = u64::from_be_bytes(header[2..].try_into().expect("eight bytes"));
    Ok(Some(Picture { codec, keyframe: header[1] & KEYFRAME != 0, millis, bytes: bytes.to_vec() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames() -> Vec<SimFrame> {
        let status = SimStatus {
            id: "s3".into(),
            device: "iPhone 17".into(),
            os: "iOS 27.2".into(),
            phase: SimPhase::Running,
            screen: Some(SimScreen { width: 402.0, height: 874.0, scale: 3.0, turn: 0 }),
            view: SimView { video: true, input: true, why: None },
            ..Default::default()
        };
        vec![
            SimFrame::Client(ClientMessage::Hello { version: 1, client: "cli".into() }),
            SimFrame::Client(ClientMessage::Watch { scale: 0.5 }),
            SimFrame::Client(ClientMessage::Unwatch),
            SimFrame::Client(ClientMessage::Seen { pictures: 41 }),
            SimFrame::Client(ClientMessage::Input {
                seq: 7,
                input: SimInput::Swipe { from: (1.0, 2.0), to: (3.0, 4.5), millis: 300 },
            }),
            SimFrame::Client(ClientMessage::Input { seq: 8, input: SimInput::Appearance { dark: true } }),
            SimFrame::Client(ClientMessage::Input {
                seq: 9,
                input: SimInput::TextSize { size: SimTextSize::AccessibilityExtraLarge },
            }),
            SimFrame::Host(HostMessage::Hello { version: 1, status }),
            SimFrame::Host(HostMessage::Refused { seq: 7, error: "no".into() }),
            SimFrame::Picture(Picture { codec: Codec::H264, keyframe: true, millis: 12, bytes: vec![0, 0, 0, 1] }),
            SimFrame::Image(Image { seq: 9, png: vec![137, 80] }),
        ]
    }

    #[test]
    fn frames_survive_the_wire_whatever_way_they_are_cut() {
        let wire: Vec<u8> = frames().iter().flat_map(|f| f.encode().unwrap()).collect();
        let (mut buf, mut out) = (Vec::new(), Vec::new());
        for byte in wire {
            buf.push(byte);
            while let Some((frame, taken)) = decode(&buf).unwrap() {
                out.push(frame.unwrap());
                buf.drain(..taken);
            }
        }
        assert_eq!(out, frames());
        assert!(buf.is_empty());
    }

    #[test]
    fn what_a_newer_side_says_is_ignored_not_an_error() {
        let wire = |kind: u8, payload: &[u8]| {
            let mut out = (payload.len() as u32 + 1).to_be_bytes().to_vec();
            out.push(kind);
            out.extend(payload);
            out
        };
        let one = |bytes: Vec<u8>| decode(&bytes).unwrap().unwrap().0;
        assert_eq!(one(wire(0x7f, b"later")), None);
        assert_eq!(one(wire(PICTURE, &[9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1])), None, "a codec from later");
        assert_eq!(one(wire(CLIENT, br#"{"kind":"fold","angle":3}"#)), Some(SimFrame::Client(ClientMessage::Unknown)));
        assert_eq!(
            one(wire(CLIENT, br#"{"kind":"input","seq":1,"input":{"do":"shake"}}"#)),
            Some(SimFrame::Client(ClientMessage::Input { seq: 1, input: SimInput::Unknown }))
        );
        assert_eq!(one(wire(CLIENT, br#"{"kind":"watch"}"#)), Some(SimFrame::Client(ClientMessage::Watch { scale: 1.0 })));
    }

    #[test]
    fn a_text_size_goes_by_simctls_name_and_four_lefts_come_back_round() {
        let wire = serde_json::to_string(&SimInput::TextSize { size: SimTextSize::ExtraExtraLarge }).unwrap();
        assert_eq!(wire, r#"{"do":"text_size","size":"extra-extra-large"}"#);
        for size in SimTextSize::ALL {
            assert_eq!(serde_json::to_value(size).unwrap(), size.simctl(), "{size:?}");
        }
        for start in [SimOrientation::Portrait, SimOrientation::LandscapeLeft] {
            assert_eq!(start.left().left().left().left(), start);
            assert_eq!(start.left().right(), start);
            assert_ne!(start.left().is_landscape(), start.is_landscape());
        }
    }

    #[test]
    fn a_broken_length_is_an_error() {
        assert!(decode(&[0, 0, 0, 0, 1]).is_err());
        assert!(decode(&u32::MAX.to_be_bytes()).is_err());
        assert!(decode(&[0, 0]).unwrap().is_none());
    }
}
