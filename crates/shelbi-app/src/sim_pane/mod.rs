//! A simulator pane, toolkit-free: what it shows, and what the mouse and keys
//! do to the device. The desktop draws it (`desktop/src/sim_pane/`); the TUI
//! doesn't draw simulators, and lists them instead.
//!
//! ```text
//! ╭─ iPhone 17 ─────────── ⌂ ⟳ ⎙ ✕ ╮
//! │        ╭───────────────╮        │
//! │        │ 9:41      ▂▄▆ │        │
//! │        │  the app      │        │
//! │        ╰───────────────╯        │
//! ╰──────────────────────────────────╯
//! ```
//!
//! An Android device has Back, Home and Recents (◁ ○ □) in place of ⌂.
//!
//! [`SimPaneModel`] takes what the host says ([`link::LinkEvent`]) and what
//! the user does, and answers with the messages to send it
//! ([`ClientMessage`]). The client owns the [`link::SimLink`] and the clock.
//!
//! - **The picture** is the device's screen, as big as fits the pane in its
//!   own proportions ([`fit`]). Its size is taken from each picture, not the
//!   status: the first one after connecting can have the old shape.
//! - **Mouse.** A press on the picture puts a finger down there, a drag moves
//!   it (a swipe), a release lifts it: a click is a tap. Option-drag pinches
//!   about the screen's middle, as in Apple's Simulator. On Android its two
//!   fingers move as the mouse does; on iOS it is sent as one finished pinch
//!   when the button comes up (idb takes no live pinch). The wheel and the
//!   trackpad drag a finger too, lifted when the scrolling stops.
//! - **Keys.** Typed text goes to the device; Return, Delete, Tab, Escape,
//!   the arrows and the like as keys. Chords with Command or Control stay
//!   Shelbi's, except paste (⌘V), which types the clipboard's text: iOS asks
//!   permission for a real paste and never shows the prompt. What an iOS
//!   device's keyboard can't type (emoji) is left out, and the pane says so.
//! - **Nothing captured when nobody looks** ([`WatchGate`]): the pane watches
//!   while it is drawn, and stops once pictures arrive that aren't drawn
//!   (its page or tab went, the window was hidden).

pub mod link;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use shelbi_proto::sim::{
    ClientMessage, Codec, Image, Picture, SimButton, SimInput, SimOrientation, SimPhase, SimScreen, SimStatus, SimTextSize,
    TouchPhase,
};
use shelbi_state::simulators::SimPlatform;

use link::LinkEvent;

/// What a pane tells its host it is (`client` in the hello).
pub const CLIENT: &str = "desktop";

/// The header's buttons, and the menu's rows.
pub const BACK: &str = "Back";
pub const HOME: &str = "Home";
pub const RECENTS: &str = "Recents";
pub const ROTATE: &str = "Rotate";
pub const ROTATE_RIGHT: &str = "Rotate Right";
pub const SCREENSHOT: &str = "Take Screenshot";
pub const STOP: &str = "Stop Simulator";
pub const LIGHT: &str = "Light Appearance";
pub const DARK: &str = "Dark Appearance";
pub const TEXT_SIZE: &str = "Text Size";
pub const OPEN_IN_SIMULATOR: &str = "Open in Simulator";
pub const START_AGAIN: &str = "Start Again";
pub const TRY_AGAIN: &str = "Try Again";

/// Space kept between the picture and the pane's edges, in points.
pub const MARGIN: f64 = 12.0;
/// How long a note under the picture stays.
pub const NOTICE_FOR: Duration = Duration::from_secs(6);
/// A wheel's finger is lifted once the wheel has been still this long.
pub const SCROLL_LIFT: Duration = Duration::from_millis(150);
/// How long pictures may go undrawn before the pane stops watching.
pub const UNDRAWN: Duration = Duration::from_millis(750);
/// How often a client that can't play the video asks for a screenshot.
pub const SCREENSHOT_EVERY: Duration = Duration::from_secs(1);
/// How long an Option-drag pinch takes on the device.
const PINCH_MILLIS: u32 = 400;

/// A rectangle, in points.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Area {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Area { x, y, w, h }
    }

    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && y >= self.y && x <= self.x + self.w && y <= self.y + self.h
    }
}

/// The picture's place in `area`: as big as fits inside [`MARGIN`], in the
/// proportions `width` by `height`, centered. `None` when nothing fits.
pub fn fit(area: Area, width: f64, height: f64) -> Option<Area> {
    let (w, h) = (area.w - 2.0 * MARGIN, area.h - 2.0 * MARGIN);
    if w <= 1.0 || h <= 1.0 || width <= 0.0 || height <= 0.0 || !(width / height).is_finite() {
        return None;
    }
    let scale = (w / width).min(h / height);
    let (pw, ph) = (width * scale, height * scale);
    Some(Area::new(area.x + (area.w - pw) / 2.0, area.y + (area.h - ph) / 2.0, pw, ph))
}

/// The corner radius of a picture drawn `drawn` points wide of a screen
/// `screen` points wide: an iPhone's screen corners are about a ninth of its
/// width. An iPad's are slight, and so are an Android device's, whose own
/// screen is square: it draws its clock close to the corner.
pub fn corner_radius(platform: SimPlatform, drawn: f64, screen: &SimScreen) -> f64 {
    let slight = platform == SimPlatform::Android || screen.width.min(screen.height) > 700.0;
    let ratio = if slight { 0.03 } else { 0.11 };
    drawn.min(drawn * screen.height.max(1.0) / screen.width.max(1.0)) * ratio
}

/// The scale of the device's pixels a picture drawn `drawn` points wide at
/// `pixels_per_point` needs to be sharp: a step of a quarter, up to the
/// device's own.
pub fn needed_scale(drawn: f64, pixels_per_point: f64, screen: &SimScreen) -> f64 {
    let device = screen.width * screen.scale;
    if device <= 0.0 {
        return 1.0;
    }
    let want = (drawn * pixels_per_point / device).clamp(0.25, 1.0);
    (want * 4.0).ceil() / 4.0
}

/// What the pane is doing, as it draws it.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// Looking for the simulator's host.
    Connecting,
    /// Its device is starting.
    Starting,
    /// Running: the picture shows.
    Running,
    /// Being stopped.
    Stopping,
    /// It failed, and why.
    Failed(String),
    /// It is gone: stopped, or its host ended. A new one can be started.
    Ended(String),
    /// The connection to the machine it runs on dropped: what the pane says
    /// (`Reconnecting to mac2…`) while it connects again. The simulator runs
    /// on there, and its last picture stays.
    Reconnecting(String),
}

/// A note under the picture: what was left out of a paste, a refusal, where a
/// screenshot went.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    pub text: String,
    pub error: bool,
    pub until: Instant,
}

/// What an answer is to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Asked {
    /// A finger put down, or a pinch: a refusal of it is shown.
    Touch,
    /// A finger moved or lifted: a refusal of it follows one of its down.
    Moved,
    Typing { paste: bool },
    Rotate(SimOrientation),
    Setting,
    Other,
    Screenshot,
}

/// A finger the mouse holds down.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Gesture {
    /// A finger at this point of the device.
    Finger((f64, f64)),
    /// Option is held: two fingers mirrored about the middle, the moving one
    /// started at `from` and is at `at`.
    Pinch { from: (f64, f64), at: (f64, f64) },
}

/// A wheel's finger.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Wheel {
    at: (f64, f64),
    last: Instant,
}

/// How a scroll event goes, where the system says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollPhase {
    /// Fingers touched the trackpad.
    Started,
    Moved,
    /// They left it. What comes after is the system's own momentum: the device
    /// has its own, so that is passed over.
    Ended,
    /// A wheel: no phases. Lifted once it is still.
    Wheel,
}

/// Where a key goes.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyRoute {
    Device(SimInput),
    /// ⌘V: the client reads its clipboard, and calls [`SimPaneModel::paste`].
    Paste,
    /// Shelbi's: let it go on.
    App,
}

/// The modifiers held with a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
    pub command: bool,
}

/// Where the key `key` (gpui's name: `a`, `enter`, `left`), typing
/// `typed`, goes.
pub fn route_key(key: &str, typed: Option<&str>, mods: Mods) -> KeyRoute {
    if mods.command {
        return if key == "v" && !mods.shift && !mods.alt && !mods.control { KeyRoute::Paste } else { KeyRoute::App };
    }
    if mods.control {
        return KeyRoute::App;
    }
    if let Some(code) = named_key(key) {
        let mut codes = Vec::new();
        if mods.shift {
            codes.push(LEFT_SHIFT);
        }
        if mods.alt {
            codes.push(LEFT_ALT);
        }
        codes.push(code);
        return KeyRoute::Device(SimInput::Keys { codes });
    }
    match typed.filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) {
        Some(text) => KeyRoute::Device(SimInput::Text { text: text.to_string() }),
        None => KeyRoute::App,
    }
}

const LEFT_SHIFT: u32 = 225;
const LEFT_ALT: u32 = 226;

/// A key the device takes by its USB HID usage, not as text.
fn named_key(key: &str) -> Option<u32> {
    Some(match key {
        "enter" => 40,
        "escape" => 41,
        "backspace" => 42,
        "tab" => 43,
        "delete" => 76,
        "right" => 79,
        "left" => 80,
        "down" => 81,
        "up" => 82,
        "home" => 74,
        "pageup" => 75,
        "end" => 77,
        "pagedown" => 78,
        f if f.starts_with('f') => match f[1..].parse::<u32>() {
            Ok(n @ 1..=12) => 57 + n,
            _ => return None,
        },
        _ => return None,
    })
}

/// Whether the pane is watching the live screen. It watches while it is drawn,
/// and stops when pictures arrive and aren't: a pane that is no longer drawn
/// never hears that it isn't, but pictures still come to it.
#[derive(Debug, Clone, Default)]
pub struct WatchGate {
    watching: Option<f64>,
    drawn: Option<Instant>,
    /// The first picture since it was last drawn.
    undrawn_since: Option<Instant>,
}

impl WatchGate {
    /// It was drawn, at `scale` of the device's pixels: what to send.
    pub fn drawn(&mut self, now: Instant, scale: f64) -> Option<ClientMessage> {
        self.drawn = Some(now);
        self.undrawn_since = None;
        match self.watching {
            Some(watching) if watching >= scale => None,
            _ => {
                self.watching = Some(scale);
                Some(ClientMessage::Watch { scale })
            }
        }
    }

    /// A picture came.
    pub fn picture(&mut self, now: Instant) {
        if self.undrawn_since.is_none() {
            self.undrawn_since = Some(now);
        }
    }

    /// Unwatch when pictures have gone undrawn for [`UNDRAWN`].
    pub fn tick(&mut self, now: Instant) -> Option<ClientMessage> {
        let since = self.undrawn_since?;
        if self.watching.is_some() && now.duration_since(since) >= UNDRAWN {
            self.watching = None;
            self.undrawn_since = None;
            return Some(ClientMessage::Unwatch);
        }
        None
    }

    pub fn is_watching(&self) -> bool {
        self.watching.is_some()
    }

    /// The link was lost: a new one starts unwatched.
    pub fn reset(&mut self) {
        *self = WatchGate::default();
    }
}

/// See the module docs.
#[derive(Debug, Clone)]
pub struct SimPaneModel {
    pub phase: Phase,
    status: Option<SimStatus>,
    /// How the device is held, as this pane last turned it. Before that it is
    /// read off the screen's shape.
    held: Option<SimOrientation>,
    gesture: Option<Gesture>,
    wheel: Option<Wheel>,
    /// The trackpad lifted its fingers: momentum follows, and is passed over.
    coasting: bool,
    seq: u64,
    asked: HashMap<u64, Asked>,
    pub notice: Option<Notice>,
    pub gate: WatchGate,
    /// The size of the last picture, in its pixels, turned as shown.
    pub picture_size: Option<(f64, f64)>,
    /// When the last picture came, by the host's clock: for the delay probe.
    pub last_picture_millis: u64,
}

impl Default for SimPaneModel {
    fn default() -> Self {
        SimPaneModel {
            phase: Phase::Connecting,
            status: None,
            held: None,
            gesture: None,
            wheel: None,
            coasting: false,
            seq: 0,
            asked: HashMap::new(),
            notice: None,
            gate: WatchGate::default(),
            picture_size: None,
            last_picture_millis: 0,
        }
    }
}

/// What came of something the host said, for the client to act on.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    Nothing,
    /// A picture to decode and draw.
    Picture(Picture),
    /// A screenshot the user asked for, to save.
    Screenshot(Vec<u8>),
    /// A picture the client asked for to show, where it can't play the video.
    Shown(Vec<u8>),
}

impl SimPaneModel {
    pub fn status(&self) -> Option<&SimStatus> {
        self.status.as_ref()
    }

    /// The screen to touch: the device's, while it runs.
    pub fn screen(&self) -> Option<SimScreen> {
        self.status.as_ref().filter(|_| self.phase == Phase::Running)?.screen
    }

    /// Whether the device takes touches and keys.
    pub fn takes_input(&self) -> bool {
        self.screen().is_some() && self.status.as_ref().is_some_and(|s| s.view.input)
    }

    /// Why there is no live video or touch, when there isn't.
    pub fn why_limited(&self) -> Option<&str> {
        let status = self.status.as_ref()?;
        (!status.view.video || !status.view.input).then_some(status.view.why.as_deref()).flatten()
    }

    /// How the device is held, as best known.
    pub fn held(&self) -> SimOrientation {
        self.held.unwrap_or_else(|| match self.screen() {
            Some(s) if s.width > s.height => SimOrientation::LandscapeLeft,
            _ => SimOrientation::Portrait,
        })
    }

    /// Something the host said.
    pub fn hear(&mut self, event: LinkEvent, now: Instant) -> Heard {
        match event {
            LinkEvent::Status(status) => {
                self.phase = match status.phase {
                    SimPhase::Starting => Phase::Starting,
                    SimPhase::Running if status.screen.is_some() => Phase::Running,
                    SimPhase::Running => Phase::Starting,
                    SimPhase::Stopping => Phase::Stopping,
                    SimPhase::Failed => Phase::Failed(status.reason.clone().unwrap_or_else(|| "it failed".into())),
                };
                self.status = Some(status);
                Heard::Nothing
            }
            LinkEvent::Picture(picture) => {
                self.gate.picture(now);
                self.last_picture_millis = picture.millis;
                match picture.codec {
                    Codec::H264 | Codec::Png => Heard::Picture(picture),
                }
            }
            LinkEvent::Image(Image { seq, png }) => match self.asked.remove(&seq) {
                Some(Asked::Screenshot) => Heard::Screenshot(png),
                _ => Heard::Shown(png),
            },
            LinkEvent::Done { seq, skipped } => {
                match self.asked.remove(&seq) {
                    Some(Asked::Typing { paste }) if !skipped.is_empty() => {
                        let what = if paste { "Pasted" } else { "Typed" };
                        self.note(format!("{what}, except {skipped}: the device's keyboard can't type it."), false, now);
                    }
                    Some(Asked::Rotate(to)) => self.held = Some(to),
                    _ => {}
                }
                Heard::Nothing
            }
            LinkEvent::Refused { seq, error } => {
                // A finger lost mid-drag said so on its down.
                if self.asked.remove(&seq) != Some(Asked::Moved) {
                    self.note(error, true, now);
                }
                Heard::Nothing
            }
            LinkEvent::Lost(why) => {
                self.gate.reset();
                self.gesture = None;
                self.wheel = None;
                self.asked.clear();
                self.phase = match &self.phase {
                    Phase::Failed(why) => Phase::Failed(why.clone()),
                    _ => Phase::Ended(why),
                };
                Heard::Nothing
            }
        }
    }

    /// The connection to `machine`, which runs it, dropped: connect again,
    /// keeping its last picture. What was in flight is forgotten: a finger
    /// down is lifted by its host.
    pub fn reconnecting(&mut self, machine: &str) {
        self.gate.reset();
        self.gesture = None;
        self.wheel = None;
        self.asked.clear();
        if !matches!(self.phase, Phase::Failed(_) | Phase::Ended(_) | Phase::Stopping) {
            self.phase = Phase::Reconnecting(format!("Reconnecting to {machine}\u{2026}"));
        }
    }

    /// Whether it is connecting again to the machine it runs on.
    pub fn is_reconnecting(&self) -> bool {
        matches!(self.phase, Phase::Reconnecting(_))
    }

    /// It was found to have ended before a link was made: not in the store, or
    /// its host gone.
    pub fn ended(&mut self, why: impl Into<String>) {
        self.gate.reset();
        self.phase = Phase::Ended(why.into());
    }

    /// Show `text` under the picture until [`NOTICE_FOR`] has passed.
    pub fn note(&mut self, text: impl Into<String>, error: bool, now: Instant) {
        self.notice = Some(Notice { text: text.into(), error, until: now + NOTICE_FOR });
    }

    /// The notice to show now.
    pub fn notice_at(&self, now: Instant) -> Option<&Notice> {
        self.notice.as_ref().filter(|n| n.until > now)
    }

    fn ask(&mut self, input: SimInput, asked: Asked) -> ClientMessage {
        self.seq += 1;
        self.asked.insert(self.seq, asked);
        ClientMessage::Input { seq: self.seq, input }
    }

    /// A screenshot to save.
    pub fn screenshot(&mut self) -> ClientMessage {
        self.seq += 1;
        self.asked.insert(self.seq, Asked::Screenshot);
        ClientMessage::Screenshot { seq: self.seq }
    }

    /// A picture to show, for a client that can't play the video.
    pub fn picture_please(&mut self) -> ClientMessage {
        self.seq += 1;
        ClientMessage::Screenshot { seq: self.seq }
    }

    /// Which platform's device it is, once its host has said.
    fn platform(&self) -> SimPlatform {
        SimPlatform::of(self.status.as_ref().map_or("", |s| &s.os))
    }

    /// Press one of the header's hardware buttons.
    pub fn button(&mut self, button: SimButton) -> Option<ClientMessage> {
        self.takes_input().then(|| self.ask(SimInput::Button { button }, Asked::Other))
    }

    /// Turn it a quarter to the left, or with `right` to the right. An Android
    /// device isn't held upside down: its turn there goes one further.
    pub fn rotate(&mut self, right: bool) -> Option<ClientMessage> {
        if !self.takes_input() {
            return None;
        }
        let turn = |held: SimOrientation| if right { held.right() } else { held.left() };
        let mut to = turn(self.held());
        if to == SimOrientation::PortraitUpsideDown && self.platform() == SimPlatform::Android {
            to = turn(to);
        }
        Some(self.ask(SimInput::Rotate { to }, Asked::Rotate(to)))
    }

    pub fn appearance(&mut self, dark: bool) -> Option<ClientMessage> {
        self.screen().map(|_| self.ask(SimInput::Appearance { dark }, Asked::Setting))
    }

    pub fn text_size(&mut self, size: SimTextSize) -> Option<ClientMessage> {
        self.screen().map(|_| self.ask(SimInput::TextSize { size }, Asked::Setting))
    }

    /// A key, routed ([`route_key`]): the message, when it goes to the device.
    pub fn key(&mut self, input: SimInput) -> Option<ClientMessage> {
        if !self.takes_input() {
            return None;
        }
        let asked = if matches!(input, SimInput::Text { .. }) { Asked::Typing { paste: false } } else { Asked::Other };
        Some(self.ask(input, asked))
    }

    /// ⌘V: type `text`.
    pub fn paste(&mut self, text: &str) -> Option<ClientMessage> {
        if !self.takes_input() || text.is_empty() {
            return None;
        }
        Some(self.ask(SimInput::Text { text: text.to_string() }, Asked::Typing { paste: true }))
    }

    /// The point of the device under `at`, on the picture drawn at `picture`.
    fn on_device(&self, picture: Area, at: (f64, f64)) -> Option<(f64, f64)> {
        let screen = self.screen()?;
        if picture.w <= 0.0 || picture.h <= 0.0 {
            return None;
        }
        Some(((at.0 - picture.x) / picture.w * screen.width, (at.1 - picture.y) / picture.h * screen.height))
    }

    /// The middle of the device's screen.
    fn middle(&self) -> Option<(f64, f64)> {
        self.screen().map(|s| (s.width / 2.0, s.height / 2.0))
    }

    /// The mouse went down at `at`, over the picture drawn at `picture`; with
    /// `option`, a pinch starts.
    pub fn press(&mut self, picture: Area, at: (f64, f64), option: bool) -> Option<ClientMessage> {
        if !self.takes_input() || !picture.contains(at) {
            return None;
        }
        let point = self.on_device(picture, at)?;
        self.lift_wheel();
        if option {
            self.gesture = Some(Gesture::Pinch { from: point, at: point });
            return self.live_pinch(TouchPhase::Down, Asked::Touch);
        }
        self.gesture = Some(Gesture::Finger(point));
        Some(self.ask(SimInput::Touch { phase: TouchPhase::Down, x: point.0, y: point.1 }, Asked::Touch))
    }

    /// The mouse moved to `at` with its button down.
    pub fn drag(&mut self, picture: Area, at: (f64, f64)) -> Option<ClientMessage> {
        let point = self.on_device(picture, at)?;
        match self.gesture.as_mut()? {
            Gesture::Finger(was) => {
                // Less than a tenth of a point is no move.
                if (was.0 - point.0).abs() < 0.1 && (was.1 - point.1).abs() < 0.1 {
                    return None;
                }
                *was = point;
                Some(self.ask(SimInput::Touch { phase: TouchPhase::Move, x: point.0, y: point.1 }, Asked::Moved))
            }
            Gesture::Pinch { at: moving, .. } => {
                *moving = point;
                self.live_pinch(TouchPhase::Move, Asked::Moved)
            }
        }
    }

    /// The mouse came up at `at`.
    pub fn release(&mut self, picture: Area, at: (f64, f64)) -> Option<ClientMessage> {
        let point = self.on_device(picture, at);
        if let (Some(Gesture::Pinch { at: moving, .. }), Some(point)) = (self.gesture.as_mut(), point) {
            *moving = point;
        }
        if let Some(lifted) = self.live_pinch(TouchPhase::Up, Asked::Moved) {
            self.gesture = None;
            return Some(lifted);
        }
        match self.gesture.take()? {
            Gesture::Finger(was) => {
                let (x, y) = point.unwrap_or(was);
                Some(self.ask(SimInput::Touch { phase: TouchPhase::Up, x, y }, Asked::Moved))
            }
            Gesture::Pinch { from, at: to } => {
                let middle = self.middle()?;
                let far = |p: (f64, f64)| ((p.0 - middle.0).powi(2) + (p.1 - middle.1).powi(2)).sqrt();
                let (start, end) = (far(from), far(to));
                if start < 4.0 || (end - start).abs() < 4.0 {
                    return None;
                }
                let scale = (end / start).clamp(0.1, 10.0);
                let (x, y) = middle;
                Some(self.ask(SimInput::Pinch { x, y, scale, millis: PINCH_MILLIS }, Asked::Touch))
            }
        }
    }

    /// A pinch's two fingers as they are, for a device that takes them live.
    fn live_pinch(&mut self, phase: TouchPhase, asked: Asked) -> Option<ClientMessage> {
        if self.platform() != SimPlatform::Android {
            return None;
        }
        let at = self.pinch_fingers()?;
        Some(self.ask(SimInput::TwoTouch { phase, at }, asked))
    }

    /// The two fingers of a pinch under way, in the device's points, to draw.
    pub fn pinch_fingers(&self) -> Option<[(f64, f64); 2]> {
        let Some(Gesture::Pinch { at, .. }) = self.gesture else { return None };
        let middle = self.middle()?;
        Some([at, (2.0 * middle.0 - at.0, 2.0 * middle.1 - at.1)])
    }

    /// The mouse went away with its button down (the window lost it): lift
    /// the finger where it is.
    pub fn cancel(&mut self) -> Option<ClientMessage> {
        let lifted = self.live_pinch(TouchPhase::Up, Asked::Moved);
        match self.gesture.take()? {
            Gesture::Finger((x, y)) => Some(self.ask(SimInput::Touch { phase: TouchPhase::Up, x, y }, Asked::Moved)),
            Gesture::Pinch { .. } => lifted,
        }
    }

    /// The wheel or trackpad scrolled by `delta` points (content moving down
    /// and right when positive) with the pointer at `at`.
    pub fn scroll(
        &mut self,
        picture: Area,
        at: (f64, f64),
        delta: (f64, f64),
        phase: ScrollPhase,
        now: Instant,
    ) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        match phase {
            ScrollPhase::Started => self.coasting = false,
            ScrollPhase::Ended => {
                self.coasting = true;
                out.extend(self.lift_wheel());
                return out;
            }
            ScrollPhase::Moved if self.coasting => return out,
            ScrollPhase::Moved | ScrollPhase::Wheel => {}
        }
        if self.gesture.is_some() || !self.takes_input() {
            return out;
        }
        let Some(screen) = self.screen() else { return out };
        let (sx, sy) = (screen.width / picture.w.max(1.0), screen.height / picture.h.max(1.0));
        let wheel = match self.wheel {
            Some(wheel) => wheel,
            None => {
                if !picture.contains(at) {
                    return out;
                }
                let Some(point) = self.on_device(picture, at) else { return out };
                out.push(self.ask(SimInput::Touch { phase: TouchPhase::Down, x: point.0, y: point.1 }, Asked::Touch));
                Wheel { at: point, last: now }
            }
        };
        let to = (
            (wheel.at.0 + delta.0 * sx).clamp(0.0, screen.width),
            (wheel.at.1 + delta.1 * sy).clamp(0.0, screen.height),
        );
        self.wheel = Some(Wheel { at: to, last: now });
        if to != wheel.at {
            out.push(self.ask(SimInput::Touch { phase: TouchPhase::Move, x: to.0, y: to.1 }, Asked::Moved));
        }
        out
    }

    /// Lift a wheel's finger that has been still for [`SCROLL_LIFT`].
    pub fn tick(&mut self, now: Instant) -> Vec<ClientMessage> {
        let mut out = Vec::new();
        if self.wheel.is_some_and(|w| now.duration_since(w.last) >= SCROLL_LIFT) {
            out.extend(self.lift_wheel());
        }
        out.extend(self.gate.tick(now));
        out
    }

    /// Whether a wheel's finger is down, so the client keeps ticking.
    pub fn wheel_down(&self) -> bool {
        self.wheel.is_some()
    }

    fn lift_wheel(&mut self) -> Option<ClientMessage> {
        let Wheel { at: (x, y), .. } = self.wheel.take()?;
        Some(self.ask(SimInput::Touch { phase: TouchPhase::Up, x, y }, Asked::Moved))
    }
}

#[cfg(test)]
mod tests;
