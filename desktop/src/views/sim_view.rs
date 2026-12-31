//! A simulator pane's body: the device's live screen, and the mouse and keys
//! on it (`shelbi_app::sim_pane` decides what each does; this draws and
//! listens).
//!
//! ```text
//! ╭─ iPhone 17 ─────────── ⌂ ⟳ ⎙ ■ ⋮ ╮   the header is the window's
//! │        ╭───────────────╮          │   (`panes::render`)
//! │        │ 9:41      ▂▄▆ │          │
//! │        │  the app      │          │   fitted, in proportion, centered
//! │        ╰───────────────╯          │
//! │   Pasted, except 🙂: the device…  │   a notice, for a few seconds
//! ╰───────────────────────────────────╯
//! ```
//!
//! - **Its link** is the host's socket ([`SimLink`]), found through
//!   [`Simulators::find`] off the UI thread, or for one on another machine a
//!   stream through that machine's relay ([`Simulators::attach`]), which says
//!   what it has had so the relay can pace it. When that connection drops the
//!   pane keeps the last picture, says it is reconnecting, and tries again
//!   until the machine answers: the simulator runs on there. Pictures are decoded on the
//!   link's own thread ([`Decoder`]) and only the newest frame is kept; the UI
//!   hears a wake-up and draws it. Nothing else runs while nothing comes.
//! - **Watching**: the pane watches while it is drawn, at the scale it is
//!   drawn at, and stops once pictures go undrawn ([`WatchGate`]): a hidden
//!   pane gets nothing, and decodes nothing.
//! - **Where the video can't play** (not macOS, or the host can't send it),
//!   the host sends PNG pictures instead, drawn as images.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, img, prelude::*, px, Bounds, Context, EventEmitter, FocusHandle, FontWeight, Image, ImageFormat,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, ScrollWheelEvent,
    SharedString, Task, Window,
};
use shelbi_app::panes::SimPane;
use shelbi_app::sim_pane::link::{LinkEvent, SimLink};
use shelbi_app::sim_pane::{
    self as model, fit, route_key, Area, Heard, KeyRoute, Mods, Phase, ScrollPhase, SimPaneModel, CLIENT,
};
use shelbi_proto::sim::{ClientMessage, Codec, SimButton, SimStatus, SimTextSize};

use crate::platform::sim_video::{Decoder, Frame};
use crate::sims::{AttachFailed, Found, Simulators};
use crate::theme::style::{self, ButtonKind, ButtonSize};
use crate::theme::Theme;

/// How long a just-started simulator's host may take to listen.
const HOST_UP: Duration = Duration::from_secs(30);
/// How often the pane looks while its host comes up.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// How often a pane on another machine tries again while it can't be reached.
const RECONNECT_EVERY: Duration = Duration::from_secs(2);
/// How often a test's pane looks for what its link's thread left.
#[cfg(test)]
pub const TEST_LOOK: Duration = Duration::from_millis(10);
/// How often a pane with something timed (a lifting wheel, a notice) ticks.
const TICK: Duration = Duration::from_millis(50);
/// Whether this system plays the live video. Elsewhere the pane asks for a
/// screenshot every [`model::SCREENSHOT_EVERY`] while it is drawn.
pub(crate) const PLAYS_VIDEO: bool = cfg!(target_os = "macos");

/// What the pane tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimViewEvent {
    /// A press on it: its pane takes the focus.
    Pressed,
    /// Start Again: a new simulator of the same device, in this pane.
    StartAgain,
    /// Close Pane, from its ended card.
    Close,
}

/// What the link's thread leaves for the UI.
#[derive(Default)]
struct Inbox {
    /// What the host said, pictures' bytes left out once decoded.
    events: Vec<LinkEvent>,
    /// The newest decoded frame and its size in pixels.
    frame: Option<(Frame, (u32, u32))>,
    /// Why the newest picture didn't decode.
    undecoded: Option<String>,
}

/// Where the picture was drawn last, at paint: in window points, as the
/// mouse's events are, and the pane's own top left, which an element placed
/// in the pane is offset from.
#[derive(Debug, Clone, Copy)]
struct Drawn {
    picture: Area,
    pane: (f64, f64),
}

impl Drawn {
    /// The picture's place in the pane.
    fn in_pane(&self) -> Area {
        Area::new(self.picture.x - self.pane.0, self.picture.y - self.pane.1, self.picture.w, self.picture.h)
    }
}

/// The decoder's settings, from the host's status.
#[derive(Default, Clone, Copy)]
struct Turn {
    turn: u16,
    p3: bool,
}

pub struct SimView {
    pub(crate) pane: SimPane,
    /// The project it is shown in: where its simulator is, with the pane's
    /// machine.
    project: String,
    model: SimPaneModel,
    sims: Arc<dyn Simulators>,
    link: Option<SimLink>,
    inbox: Arc<Mutex<Inbox>>,
    frame: Option<(Frame, (u32, u32))>,
    /// A PNG picture, where the video can't play.
    still: Option<(Arc<Image>, (u32, u32))>,
    /// Where the picture was drawn last.
    drawn: Arc<Mutex<Option<Drawn>>>,
    focus: FocusHandle,
    /// The last touch or key sent, for the delay probe.
    probe: Option<Instant>,
    _wake: Option<Task<()>>,
    ticking: Option<Task<()>>,
    looking: Option<Task<()>>,
    /// Where the video can't play: when it was last drawn, and the task that
    /// asks for screenshots while it is.
    drawn_at: Option<Instant>,
    polling: Option<Task<()>>,
}

impl EventEmitter<SimViewEvent> for SimView {}

impl SimView {
    pub fn new(pane: SimPane, project: String, sims: Arc<dyn Simulators>, cx: &mut Context<Self>) -> Self {
        let mut view = SimView {
            pane,
            project,
            model: SimPaneModel::default(),
            sims,
            link: None,
            inbox: Arc::new(Mutex::new(Inbox::default())),
            frame: None,
            still: None,
            drawn: Arc::new(Mutex::new(None)),
            focus: cx.focus_handle(),
            probe: None,
            _wake: None,
            ticking: None,
            looking: None,
            drawn_at: None,
            polling: None,
        };
        view.connect(cx);
        view
    }

    /// A pane whose simulator is being made: it says it is starting, until
    /// [`SimView::retarget`] names it.
    pub fn starting(pane: SimPane, project: String, sims: Arc<dyn Simulators>, cx: &mut Context<Self>) -> Self {
        let mut view = SimView::new_idle(pane, project, sims, cx);
        view.model.phase = Phase::Starting;
        view
    }

    /// Start Again: wait for the new one, as [`SimView::starting`] does.
    /// The old link's last words (its `Lost` as it is dropped) go to its own
    /// inbox, which nobody reads any more.
    pub fn wait_for_start(&mut self, pane: SimPane, cx: &mut Context<Self>) {
        self.pane = pane;
        self.model = SimPaneModel::default();
        self.model.phase = Phase::Starting;
        self.link = None;
        self.inbox = Arc::new(Mutex::new(Inbox::default()));
        self._wake = None;
        self.looking = None;
        self.frame = None;
        self.still = None;
        cx.notify();
    }

    /// It couldn't be started: say why, with Start Again.
    pub fn fail(&mut self, why: String, cx: &mut Context<Self>) {
        self.model.phase = Phase::Failed(why);
        cx.notify();
    }

    fn new_idle(pane: SimPane, project: String, sims: Arc<dyn Simulators>, cx: &mut Context<Self>) -> Self {
        SimView {
            pane,
            project,
            model: SimPaneModel::default(),
            sims,
            link: None,
            inbox: Arc::new(Mutex::new(Inbox::default())),
            frame: None,
            still: None,
            drawn: Arc::new(Mutex::new(None)),
            focus: cx.focus_handle(),
            probe: None,
            _wake: None,
            ticking: None,
            looking: None,
            drawn_at: None,
            polling: None,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// What the pane is doing (tests).
    #[cfg(all(test, unix))]
    pub(crate) fn phase(&self) -> &Phase {
        &self.model.phase
    }

    pub fn takes_input(&self) -> bool {
        self.model.takes_input()
    }

    pub fn has_screen(&self) -> bool {
        self.model.screen().is_some()
    }

    /// Point the pane at another simulator (Start Again's), and connect.
    pub fn retarget(&mut self, pane: SimPane, cx: &mut Context<Self>) {
        self.pane = pane;
        self.model = SimPaneModel::default();
        self.link = None;
        self.frame = None;
        self.still = None;
        self.connect(cx);
        cx.notify();
    }

    /// Where its simulator is.
    fn sim(&self) -> shelbi_app::sim_remote::SimRef {
        shelbi_app::sim_remote::SimOn::new(&self.project, self.pane.machine.clone()).sim(&self.pane.id)
    }

    /// Look for the simulator off the UI thread, waiting for a host just
    /// launched, then link to it. One on a machine that can't be reached now
    /// is tried again while the pane says it is reconnecting.
    fn connect(&mut self, cx: &mut Context<Self>) {
        let (sims, sim) = (self.sims.clone(), self.sim());
        let (inbox, wake) = self.wake_loop(cx);
        let work = cx.background_executor().spawn(async move {
            let until = Instant::now() + HOST_UP;
            let name = sim.name();
            loop {
                match sims.find(&sim) {
                    Found::Here { sock } => return link_to(&sock, inbox, wake).into(),
                    Found::There => match sims.attach(&sim) {
                        Ok(transport) => return link_over(transport, inbox, wake).into(),
                        Err(AttachFailed::Unreachable(why)) => return Looked::Unreachable(why),
                        Err(AttachFailed::Refused(why)) => return Looked::Gone(why),
                        Err(AttachFailed::Starting) if Instant::now() >= until => {
                            return Looked::Gone(format!("{name}'s host didn't come up."));
                        }
                        Err(AttachFailed::Starting) => std::thread::sleep(LOOK_EVERY),
                    },
                    Found::Gone(why) => return Looked::Gone(why),
                    Found::Starting if Instant::now() >= until => {
                        return Looked::Gone(format!("{name}'s host didn't come up."));
                    }
                    Found::Starting => std::thread::sleep(LOOK_EVERY),
                }
            }
        });
        self.looking = Some(cx.spawn(async move |this, cx| {
            let linked = work.await;
            let _ = this.update(cx, |this, cx| {
                this.looking = None;
                match linked {
                    Looked::Up(link) => this.link = Some(link),
                    Looked::Unreachable(why) => {
                        tracing::info!(simulator = %this.sim().key(), %why, "simulator's machine not reached; trying again");
                        this.reconnect(cx);
                    }
                    Looked::Gone(why) => this.model.ended(why),
                }
                cx.notify();
            });
        }));
    }

    /// The connection to the machine the simulator runs on dropped, or can't
    /// be made now: keep the last picture, say so, and try again shortly.
    fn reconnect(&mut self, cx: &mut Context<Self>) {
        let Some(machine) = self.pane.machine.clone().or_else(|| self.far_host()) else {
            return;
        };
        self.link = None;
        self.model.reconnecting(&machine);
        if !self.model.is_reconnecting() {
            return;
        }
        self.looking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RECONNECT_EVERY).await;
            let _ = this.update(cx, |this, cx| {
                if this.model.is_reconnecting() {
                    this.connect(cx);
                }
            });
        }));
    }

    /// The host of a remote tab, whose simulators are its: they reconnect as
    /// another machine's do.
    fn far_host(&self) -> Option<String> {
        self.sims.far_host()
    }

    /// The channel the link's thread wakes the UI with, and the task that
    /// listens to it. Under test the task looks on the test's clock instead:
    /// gpui's test scheduler refuses a wake-up from another thread.
    fn wake_loop(&mut self, cx: &mut Context<Self>) -> (Arc<Mutex<Inbox>>, async_channel::Sender<()>) {
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        self.inbox = inbox.clone();
        let (tx, rx) = async_channel::bounded::<()>(1);
        #[cfg(not(test))]
        {
            self._wake = Some(cx.spawn(async move |this, cx| {
                while rx.recv().await.is_ok() {
                    if this.update(cx, |this, cx| this.drain(cx)).is_err() {
                        break;
                    }
                }
            }));
        }
        #[cfg(test)]
        {
            let _ = rx;
            let looked = inbox.clone();
            self._wake = Some(cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(TEST_LOOK).await;
                let any = {
                    let inbox = looked.lock().unwrap_or_else(|e| e.into_inner());
                    !inbox.events.is_empty() || inbox.frame.is_some()
                };
                if any && this.update(cx, |this, cx| this.drain(cx)).is_err() {
                    break;
                }
            }));
        }
        (inbox, tx)
    }

    /// Take what the link's thread left.
    fn drain(&mut self, cx: &mut Context<Self>) {
        let (events, frame, undecoded) = {
            let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut inbox.events), inbox.frame.take(), inbox.undecoded.take())
        };
        let now = Instant::now();
        for event in events {
            // A dropped link to another machine: the simulator runs on there,
            // unless it was being stopped, when it has ended, as a local one.
            if let LinkEvent::Lost(why) = &event {
                let far = self.pane.machine.is_some() || self.far_host().is_some();
                if self.link.is_some() && far && self.model.phase != Phase::Stopping {
                    tracing::info!(simulator = %self.sim().key(), %why, "simulator link dropped; reconnecting");
                    self.reconnect(cx);
                    continue;
                }
            }
            match self.model.hear(event, now) {
                Heard::Nothing => {}
                Heard::Picture(picture) => {
                    if picture.codec == Codec::Png {
                        self.show_png(picture.bytes);
                    }
                }
                Heard::Shown(png) => self.show_png(png),
                Heard::Screenshot(png) => self.save_screenshot(png, cx),
            }
        }
        if let Some(frame) = frame {
            if let Some(sent) = self.probe.take() {
                tracing::info!(target: "sim_delay", millis = sent.elapsed().as_millis() as u64, "input to decoded picture");
            }
            self.frame = Some(frame);
        }
        if let Some(why) = undecoded {
            tracing::debug!(%why, "a simulator picture didn't decode");
        }
        for message in self.model.tick(now) {
            self.send(message);
        }
        self.keep_ticking(cx);
        cx.notify();
    }

    fn show_png(&mut self, png: Vec<u8>) {
        let turn = self.model.screen().map_or(0, |s| s.turn);
        let Some((png, size)) = upright_png(png, turn) else { return };
        self.still = Some((Arc::new(Image::from_bytes(ImageFormat::Png, png)), size));
    }

    fn send(&mut self, message: ClientMessage) {
        if matches!(message, ClientMessage::Input { .. }) {
            self.probe = Some(Instant::now());
        }
        if let Some(link) = &self.link {
            link.send(message);
        }
    }

    fn send_some(&mut self, message: Option<ClientMessage>, cx: &mut Context<Self>) {
        if let Some(message) = message {
            self.send(message);
        }
        self.keep_ticking(cx);
        cx.notify();
    }

    /// Tick while something is timed: a wheel's finger to lift, a notice to
    /// take down.
    fn keep_ticking(&mut self, cx: &mut Context<Self>) {
        let wants = self.model.wheel_down() || self.model.notice.is_some();
        if !wants {
            self.ticking = None;
            return;
        }
        if self.ticking.is_some() {
            return;
        }
        self.ticking = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            let more = this.update(cx, |this, cx| {
                let now = Instant::now();
                for message in this.model.tick(now) {
                    this.send(message);
                }
                if this.model.notice.as_ref().is_some_and(|n| n.until <= now) {
                    this.model.notice = None;
                    cx.notify();
                }
                let more = this.model.wheel_down() || this.model.notice.is_some();
                if !more {
                    this.ticking = None;
                }
                more
            });
            if !matches!(more, Ok(true)) {
                break;
            }
        }));
    }

    /// Ask for a screenshot every [`model::SCREENSHOT_EVERY`] while the pane
    /// is drawn; stop once it hasn't been for longer than that.
    fn poll(&mut self, cx: &mut Context<Self>) {
        if self.polling.is_some() {
            return;
        }
        self.polling = Some(cx.spawn(async move |this, cx| loop {
            let more = this.update(cx, |this, _| {
                let drawn = this.drawn_at.is_some_and(|at| at.elapsed() <= model::SCREENSHOT_EVERY + model::UNDRAWN);
                if drawn {
                    let m = this.model.picture_please();
                    this.send(m);
                } else {
                    this.polling = None;
                }
                drawn
            });
            if !matches!(more, Ok(true)) {
                break;
            }
            cx.background_executor().timer(model::SCREENSHOT_EVERY).await;
        }));
    }

    // ----- the header's ---------------------------------------------------

    pub fn press_button(&mut self, button: SimButton, cx: &mut Context<Self>) {
        let m = self.model.button(button);
        self.send_some(m, cx);
    }

    pub fn rotate(&mut self, right: bool, cx: &mut Context<Self>) {
        let m = self.model.rotate(right);
        self.send_some(m, cx);
    }

    pub fn screenshot(&mut self, cx: &mut Context<Self>) {
        let m = self.model.screenshot();
        self.send_some(Some(m), cx);
    }

    pub fn appearance(&mut self, dark: bool, cx: &mut Context<Self>) {
        let m = self.model.appearance(dark);
        self.send_some(m, cx);
    }

    pub fn text_size(&mut self, size: SimTextSize, cx: &mut Context<Self>) {
        let m = self.model.text_size(size);
        self.send_some(m, cx);
    }

    /// Stop the simulator. The pane shows it ending when the host lets go.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let (sims, sim) = (self.sims.clone(), self.sim());
        let work = cx.background_executor().spawn(async move { sims.stop(&sim) });
        cx.spawn(async move |this, cx| {
            if let Err(why) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.model.note(why, true, Instant::now());
                    this.keep_ticking(cx);
                    cx.notify();
                });
            }
        })
        .detach();
        self.model.phase = Phase::Stopping;
        cx.notify();
    }

    pub fn open_in_simulator(&mut self, cx: &mut Context<Self>) {
        let (sims, sim) = (self.sims.clone(), self.sim());
        let work = cx.background_executor().spawn(async move { sims.open_in_simulator(&sim) });
        cx.spawn(async move |this, cx| {
            if let Err(why) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.model.note(why, true, Instant::now());
                    this.keep_ticking(cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save_screenshot(&mut self, png: Vec<u8>, cx: &mut Context<Self>) {
        let name = screenshot_name(&self.pane.device);
        let work = cx.background_executor().spawn(async move {
            let dir = screenshot_dir();
            let path = dir.join(&name);
            std::fs::write(&path, png).map(|_| path).map_err(|e| format!("Couldn't save the screenshot: {e}"))
        });
        cx.spawn(async move |this, cx| {
            let saved = work.await;
            let _ = this.update(cx, |this, cx| {
                let now = Instant::now();
                match saved {
                    Ok(path) => this.model.note(format!("Saved {}", path.display()), false, now),
                    Err(why) => this.model.note(why, true, now),
                }
                this.keep_ticking(cx);
                cx.notify();
            });
        })
        .detach();
    }

    // ----- the mouse and keys ----------------------------------------------

    /// Where the picture was drawn last, in window points.
    fn picture(&self) -> Option<Area> {
        self.drawn.lock().unwrap_or_else(|e| e.into_inner()).map(|d| d.picture)
    }

    /// Where the picture was drawn last, in window points (tests).
    #[cfg(all(test, unix))]
    pub(crate) fn picture_at(&self) -> Option<Area> {
        self.picture()
    }

    fn at(p: gpui::Point<Pixels>) -> (f64, f64) {
        (p.x.as_f32() as f64, p.y.as_f32() as f64)
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SimViewEvent::Pressed);
        window.focus(&self.focus, cx);
        let Some(picture) = self.picture() else { return };
        let m = self.model.press(picture, Self::at(e.position), e.modifiers.alt);
        self.send_some(m, cx);
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(picture) = self.picture() else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            // Let go where the pane couldn't hear it.
            let m = self.model.cancel();
            if m.is_some() {
                self.send_some(m, cx);
            }
            return;
        }
        let m = self.model.drag(picture, Self::at(e.position));
        let pinching = self.model.pinch_fingers().is_some();
        if m.is_some() || pinching {
            self.send_some(m, cx);
        }
    }

    fn mouse_up(&mut self, e: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(picture) = self.picture() else { return };
        let m = self.model.release(picture, Self::at(e.position));
        self.send_some(m, cx);
    }

    fn scroll(&mut self, e: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picture) = self.picture() else { return };
        let delta = e.delta.pixel_delta(window.line_height());
        let phase = match (&e.delta, e.touch_phase) {
            (gpui::ScrollDelta::Lines(_), _) => ScrollPhase::Wheel,
            (_, gpui::TouchPhase::Started) => ScrollPhase::Started,
            (_, gpui::TouchPhase::Moved) => ScrollPhase::Moved,
            (_, gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled) => ScrollPhase::Ended,
        };
        let delta = (delta.x.as_f32() as f64, delta.y.as_f32() as f64);
        let out = self.model.scroll(picture, Self::at(e.position), delta, phase, Instant::now());
        for message in out {
            self.send(message);
        }
        self.keep_ticking(cx);
        cx.stop_propagation();
    }

    fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let mods = Mods {
            shift: k.modifiers.shift,
            alt: k.modifiers.alt,
            control: k.modifiers.control,
            command: k.modifiers.platform,
        };
        match route_key(&k.key, k.key_char.as_deref(), mods) {
            KeyRoute::App => {}
            KeyRoute::Device(input) => {
                if self.model.takes_input() {
                    let m = self.model.key(input);
                    self.send_some(m, cx);
                    cx.stop_propagation();
                }
            }
            KeyRoute::Paste => {
                if self.model.takes_input() {
                    let text = cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default();
                    let m = self.model.paste(&text);
                    self.send_some(m, cx);
                    cx.stop_propagation();
                }
            }
        }
    }

    // ----- drawing -----------------------------------------------------------

    /// The picture's size as shown, in its pixels, and whether there is one.
    fn shown_size(&self) -> Option<(u32, u32)> {
        match (&self.frame, &self.still) {
            (Some((_, size)), _) => Some(*size),
            (None, Some((_, size))) if size.0 > 0 => Some(*size),
            _ => None,
        }
    }

    fn state_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let device = self.pane.start_again();
        let (title, detail, again) = match &self.model.phase {
            Phase::Connecting => (format!("Connecting to {}…", self.pane.device), None, false),
            Phase::Starting => (format!("Starting {device}…"), Some("The device takes a little while to boot.".to_string()), false),
            Phase::Running if self.shown_size().is_none() => (format!("Waiting for {}'s screen…", self.pane.device), None, false),
            Phase::Running => return None,
            Phase::Stopping => (format!("Stopping {}…", self.pane.device), None, false),
            Phase::Failed(why) => (format!("{device} didn't start"), Some(why.clone()), true),
            Phase::Ended(why) => (format!("{device} has ended"), Some(why.clone()), true),
            // Over the last picture, when there is one.
            Phase::Reconnecting(what) if self.shown_size().is_some() => {
                return Some(reconnecting_bar(what.clone(), theme));
            }
            Phase::Reconnecting(what) => (what.clone(), Some("The simulator keeps running there.".to_string()), false),
        };
        let key = self.pane.id.clone();
        let buttons = again.then(|| {
            let start = style::button(
                format!("sim-start-again-{key}"),
                model::START_AGAIN,
                ButtonKind::Primary,
                ButtonSize::Small,
                false,
                theme,
            )
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SimViewEvent::StartAgain)));
            let close = style::button(format!("sim-close-{key}"), "Close Pane", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SimViewEvent::Close)));
            div().flex().flex_row().gap_2().pt_2().child(start).child(close)
        });
        let selector = match &self.model.phase {
            Phase::Failed(_) => "sim-failed",
            Phase::Ended(_) => "sim-ended",
            _ => "sim-waiting",
        };
        Some(
            div()
                .debug_selector(move || selector.to_string())
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .child(div().text_color(theme.text_loud).font_weight(FontWeight::SEMIBOLD).child(title))
                .children(detail.map(|d| div().text_color(theme.muted).text_center().max_w(px(420.0)).child(d)))
                .children(buttons)
                .into_any_element(),
        )
    }
}

impl Render for SimView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let now = Instant::now();
        // Drawn: watch, at the scale it was drawn at last; or where the video
        // can't play, ask for screenshots.
        if !PLAYS_VIDEO && self.model.screen().is_some() && self.link.is_some() {
            self.drawn_at = Some(now);
            self.poll(cx);
        } else if let (Some(screen), true) = (self.model.screen(), self.link.is_some()) {
            let drawn_w = self.picture().map_or(screen.width, |a| a.w);
            let scale = model::needed_scale(drawn_w, window.scale_factor() as f64, &screen);
            if let Some(m) = self.model.gate.drawn(now, scale) {
                self.send(m);
            }
        }
        let size = self.shown_size();
        let screen = self.model.screen();
        let platform = self.pane.platform();
        let frame = self.frame.as_ref().map(|(f, _)| f.clone());
        let still = self.still.as_ref().map(|(i, _)| i.clone());
        let drawn = self.drawn.clone();
        let fingers = self.model.pinch_fingers();
        let shows = size.is_some() && matches!(self.model.phase, Phase::Running | Phase::Stopping | Phase::Reconnecting(_));
        // Where the picture goes is known at paint: it is kept for the mouse.
        let place = {
            let drawn = drawn.clone();
            move |bounds: Bounds<Pixels>| {
                let area = Area::new(
                    bounds.origin.x.as_f32() as f64,
                    bounds.origin.y.as_f32() as f64,
                    bounds.size.width.as_f32() as f64,
                    bounds.size.height.as_f32() as f64,
                );
                let at = size.and_then(|(w, h)| fit(area, w as f64, h as f64));
                *drawn.lock().unwrap_or_else(|e| e.into_inner()) = at.map(|picture| Drawn { picture, pane: (area.x, area.y) });
                at
            }
        };
        let picture = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if !shows {
                    return;
                }
                let Some(at) = place(bounds) else { return };
                let rect = Bounds::new(
                    gpui::point(px(at.x as f32), px(at.y as f32)),
                    gpui::size(px(at.w as f32), px(at.h as f32)),
                );
                let radius = screen.map_or(0.0, |s| model::corner_radius(platform, at.w, &s));
                if let Some(frame) = &frame {
                    frame.paint(rect, px(radius as f32), window);
                }
                if let Some(fingers) = fingers.zip(screen) {
                    let ([a, b], s) = fingers;
                    for (x, y) in [a, b] {
                        let (cx, cy) = (at.x + x / s.width * at.w, at.y + y / s.height * at.h);
                        let dot = Bounds::new(gpui::point(px(cx as f32 - 10.0), px(cy as f32 - 10.0)), gpui::size(px(20.0), px(20.0)));
                        window.paint_quad(gpui::fill(dot, gpui::hsla(0.0, 0.0, 0.5, 0.5)).corner_radii(px(10.0)));
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        // A PNG is drawn as an image over the same place, which is the pane's
        // own: the canvas's is the window's.
        let still_key = format!("sim-still-{}", self.pane.id);
        let still_el = still.filter(|_| shows && self.frame.is_none()).and_then(|image| {
            let at = self.drawn.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.in_pane();
            Some(
                img(image)
                    .debug_selector(move || still_key)
                    .absolute()
                    .left(px(at.x as f32))
                    .top(px(at.y as f32))
                    .w(px(at.w as f32))
                    .h(px(at.h as f32))
                    .object_fit(ObjectFit::Contain),
            )
        });
        let notice = self.model.notice_at(now).cloned().map(|n| {
            div()
                .debug_selector(|| "sim-notice".into())
                .absolute()
                .bottom(px(16.0))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded(px(8.0))
                        .bg(theme.background)
                        .text_sm()
                        .text_color(if n.error { theme.error } else { theme.text_loud })
                        .child(n.text),
                )
        });
        let limited = self
            .model
            .why_limited()
            .filter(|_| shows)
            .map(|why| SharedString::from(why.to_string()))
            .map(|why| div().absolute().top(px(8.0)).left_0().right_0().flex().justify_center().text_xs().text_color(theme.muted).child(why));
        let card = self.state_card(&theme, cx);
        let key = format!("sim-{}", self.pane.id);
        div()
            .id(SharedString::from(key.clone()))
            .debug_selector(move || key)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_scroll_wheel(cx.listener(Self::scroll))
            .child(picture)
            .children(still_el)
            .children(limited)
            .children(notice)
            .children(card)
    }
}

/// What looking for the simulator came to.
enum Looked {
    Up(SimLink),
    /// Its machine can't be reached now: try again.
    Unreachable(String),
    Gone(String),
}

impl From<Result<SimLink, String>> for Looked {
    fn from(linked: Result<SimLink, String>) -> Self {
        linked.map_or_else(Looked::Gone, Looked::Up)
    }
}

/// The bar over the last picture while the pane reconnects.
fn reconnecting_bar(what: String, theme: &Theme) -> gpui::AnyElement {
    div()
        .debug_selector(|| "sim-reconnecting".to_string())
        .absolute()
        .top(px(8.0))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(div().px_3().py_1().rounded(px(8.0)).bg(theme.background).text_sm().text_color(theme.muted).child(what))
        .into_any_element()
}

/// Link to the host at `sock`. Pictures are decoded here, on the link's
/// thread; the UI is woken for what's left in `inbox`.
fn link_to(sock: &std::path::Path, inbox: Arc<Mutex<Inbox>>, wake: async_channel::Sender<()>) -> Result<SimLink, String> {
    let on = hear_into(inbox, wake);
    SimLink::connect(sock, CLIENT, on)
}

/// Link to a host on another machine over `transport`, a relay's stream to
/// it, which paces what it sends by what the link says it has had.
fn link_over(
    transport: Box<dyn shelbi_client::Transport>,
    inbox: Arc<Mutex<Inbox>>,
    wake: async_channel::Sender<()>,
) -> Result<SimLink, String> {
    SimLink::over(transport, CLIENT, hear_into(inbox, wake), true)
}

/// What the link's thread does with what the host says: decode pictures,
/// keep the newest, and wake the UI.
fn hear_into(inbox: Arc<Mutex<Inbox>>, wake: async_channel::Sender<()>) -> Box<dyn Fn(LinkEvent) + Send> {
    let decoder = Mutex::new(Decoder::new());
    let turn = Mutex::new(Turn::default());
    let on = move |event: LinkEvent| {
        let event = match event {
            LinkEvent::Status(status) => {
                let now = Turn { turn: status.screen.map_or(0, |s| s.turn), p3: p3(&status) };
                let was = std::mem::replace(&mut *turn.lock().unwrap_or_else(|e| e.into_inner()), now);
                // Turned with nothing moving on screen: no picture comes, so
                // the last one turns.
                if was.turn != now.turn {
                    if let Some(again) = decoder.lock().unwrap_or_else(|e| e.into_inner()).again(now.turn) {
                        let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                        match again {
                            Ok(frame) => inbox.frame = Some(frame),
                            Err(why) => inbox.undecoded = Some(why),
                        }
                    }
                }
                LinkEvent::Status(status)
            }
            LinkEvent::Picture(mut picture) if picture.codec == Codec::H264 => {
                let t = *turn.lock().unwrap_or_else(|e| e.into_inner());
                let decoded = decoder.lock().unwrap_or_else(|e| e.into_inner()).decode(&picture.bytes, t.turn, t.p3);
                let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                match decoded {
                    Ok(frame) => inbox.frame = Some(frame),
                    Err(why) => inbox.undecoded = Some(why),
                }
                picture.bytes = Vec::new();
                drop(inbox);
                LinkEvent::Picture(picture)
            }
            other => other,
        };
        inbox.lock().unwrap_or_else(|e| e.into_inner()).events.push(event);
        let _ = wake.try_send(());
    };
    Box::new(on)
}

/// Whether the host's tools tag the screen Display P3 (Xcode 27 and later),
/// so the color step goes back to P3 primaries.
fn p3(status: &SimStatus) -> bool {
    let major = status
        .tools
        .as_deref()
        .and_then(|t| t.strip_prefix("Xcode "))
        .and_then(|v| v.split('.').next())
        .and_then(|m| m.parse::<u32>().ok());
    major.is_some_and(|m| m >= 27)
}

/// A PNG turned `turn` degrees clockwise, as shown, and its size then.
pub(crate) fn upright_png(png: Vec<u8>, turn: u16) -> Option<(Vec<u8>, (u32, u32))> {
    let read = image::ImageReader::new(std::io::Cursor::new(&png)).with_guessed_format().ok()?;
    if turn.is_multiple_of(360) {
        let size = read.into_dimensions().ok()?;
        return Some((png, size));
    }
    let picture = read.decode().ok()?;
    let picture = match turn % 360 {
        90 => picture.rotate90(),
        180 => picture.rotate180(),
        _ => picture.rotate270(),
    };
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some((out.into_inner(), (picture.width(), picture.height())))
}

/// What a screenshot of `device` is called: `iPhone 17 2026-12-29 at
/// 21.40.03.png`, as Apple's Simulator names them.
pub(crate) fn screenshot_name(device: &str) -> String {
    format!("{device} {}.png", chrono::Local::now().format("%Y-%m-%d at %H.%M.%S"))
}

/// Where screenshots go: the Desktop, as Apple's Simulator saves them, else
/// home.
pub(crate) fn screenshot_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_SHOTS.with(|dir| dir.borrow().clone()) {
        return dir;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let desktop = home.join("Desktop");
    if desktop.is_dir() { desktop } else { home }
}

#[cfg(test)]
thread_local! {
    /// Where this test's screenshots go: not to the Desktop of whoever runs it.
    pub(crate) static TEST_SHOTS: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(tools: Option<&str>) -> SimStatus {
        SimStatus {
            id: "s1".into(),
            device: "iPhone 17".into(),
            os: "iOS 26.3".into(),
            phase: shelbi_proto::sim::SimPhase::Running,
            reason: None,
            screen: None,
            view: Default::default(),
            tools: tools.map(str::to_string),
        }
    }

    #[test]
    fn only_xcode_27_and_later_gets_the_p3_step() {
        assert!(!p3(&status(None)));
        assert!(!p3(&status(Some("Xcode 26.2"))));
        assert!(!p3(&status(Some("Android emulator 37.3.10"))));
        assert!(p3(&status(Some("Xcode 27.2"))));
        assert!(p3(&status(Some("Xcode 28.0"))));
    }

    #[test]
    fn a_screenshot_is_turned_as_the_picture_is() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(10, 20).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        assert_eq!(upright_png(png.clone(), 0).unwrap().1, (10, 20));
        assert_eq!(upright_png(png.clone(), 90).unwrap().1, (20, 10));
        assert_eq!(upright_png(png, 180).unwrap().1, (10, 20));
    }
}
