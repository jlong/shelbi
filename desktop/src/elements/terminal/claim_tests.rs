//! `desktop-reclaim-size-on-activate`: a pane claims the session's sizing
//! (the session applies the most recently active client's size) when its
//! window becomes active or it comes into view, focused or not, so a session
//! another client sized (the TUI in a terminal the user typed in, then
//! cmd-tabbed away from) fills the pane without a keypress. A pane whose
//! session is already at its size claims nothing.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{
    div, prelude::*, px, Context, Entity, IntoElement, Render, TestAppContext, VisualTestContext,
    Window, WindowAppearance,
};
use shelbi_app::theme::ThemePreference;
use shelbi_client::SessionEvent;
use shelbi_term::Size;

use super::session::{Connected, SessionIo};
use super::{ResizeHold, TerminalElement, TerminalPane};
use crate::theme::Theme;

/// What the fake session's input side saw.
#[derive(Default)]
struct Wire {
    resizes: Vec<Size>,
    claims: u32,
}

struct FakeIo(Arc<Mutex<Wire>>);

impl SessionIo for FakeIo {
    fn input(&self, _: Vec<u8>) {}
    fn paste(&self, _: String, _: bool) {}
    fn resize(&self, size: Size) {
        self.0.lock().unwrap().resizes.push(size);
    }
    fn claim(&self) {
        self.0.lock().unwrap().claims += 1;
    }
}

/// A window holding one pane, drawn only while `shown` (a tab or sidebar
/// selection showing something else hides it).
struct Host {
    pane: Entity<TerminalPane>,
    shown: bool,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let root = div().size_full();
        if self.shown {
            root.child(TerminalElement::new(self.pane.clone()))
        } else {
            root
        }
    }
}

struct Harness {
    cx: VisualTestContext,
    host: Entity<Host>,
    pane: Entity<TerminalPane>,
    wire: Arc<Mutex<Wire>>,
    events: UnboundedSender<SessionEvent>,
}

impl Harness {
    fn draw(&mut self) {
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
        self.cx.run_until_parked();
    }

    fn settle(&mut self) {
        // Past the resize debounce.
        self.cx.executor().advance_clock(Duration::from_millis(200));
        self.cx.run_until_parked();
        self.draw();
    }

    fn claims(&self) -> u32 {
        self.wire.lock().unwrap().claims
    }

    fn resizes(&self) -> usize {
        self.wire.lock().unwrap().resizes.len()
    }

    /// The pane's grid as last drawn.
    fn viewer(&mut self) -> Size {
        self.pane.read_with(&self.cx, |p, _| p.last_frame().expect("drawn").1)
    }

    /// The session's PTY now has `size` (another client sized it, or it
    /// followed this pane).
    fn session_resized(&mut self, size: Size) {
        self.events
            .unbounded_send(SessionEvent::SizeChanged { cols: size.cols, rows: size.rows })
            .unwrap();
        self.cx.run_until_parked();
    }

    fn activate(&mut self) {
        self.cx.update(|window, _| window.activate_window());
        self.cx.run_until_parked();
        self.draw();
    }

    fn deactivate(&mut self) {
        self.cx.deactivate_window();
        self.draw();
    }

    fn show(&mut self, shown: bool) {
        self.host.update(&mut self.cx, |h, cx| {
            h.shown = shown;
            cx.notify();
        });
        self.cx.run_until_parked();
        self.draw();
    }
}

/// A pane over a session another client sized `session`, drawn in an
/// inactive window, its own size reported.
fn open(cx: &mut TestAppContext, session: Size) -> Harness {
    cx.update(|cx| {
        cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
    });
    let wire = Arc::new(Mutex::new(Wire::default()));
    let (tx, rx) = unbounded();
    let link = Box::new(FakeIo(wire.clone()));
    let window = cx.update(|cx| {
        cx.open_window(Default::default(), |window, cx| {
            let pane = cx.new(|cx| {
                let connected = Connected {
                    link,
                    events: rx,
                    size: session,
                    name: "demo/orch".into(),
                    cwd: None,
                    runner: None,
                };
                TerminalPane::attached_to(connected, window, cx)
            });
            cx.new(|_| Host { pane, shown: true })
        })
        .unwrap()
    });
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let host = window.root(&mut vcx).unwrap();
    let pane = host.read_with(&vcx, |h, _| h.pane.clone());
    let mut h = Harness { cx: vcx, host, pane, wire, events: tx };
    h.deactivate();
    h.settle();
    assert!(h.resizes() > 0, "the pane's size is reported");
    assert_ne!(h.viewer(), session, "the other client's size differs from the pane's");
    assert_eq!(h.claims(), 0, "an inactive window claims nothing");
    h
}

#[gpui::test]
fn activating_the_window_claims_for_an_unfocused_visible_pane(cx: &mut TestAppContext) {
    let mut h = open(cx, Size::new(80, 60));
    let focused = h.cx.update(|window, cx| h.pane.read(cx).focus_handle.is_focused(window));
    assert!(!focused, "focus is elsewhere (the sidebar, or nothing)");
    h.activate();
    assert_eq!(h.claims(), 1, "the window came back: the visible pane claims the size");
    h.settle();
    assert_eq!(h.claims(), 1, "once per activation");
}

#[gpui::test]
fn activating_with_the_session_at_the_panes_size_claims_nothing(cx: &mut TestAppContext) {
    let mut h = open(cx, Size::new(80, 60));
    let viewer = h.viewer();
    h.session_resized(viewer);
    h.draw();
    let resizes = h.resizes();
    h.activate();
    h.settle();
    assert_eq!(h.claims(), 0, "already at the pane's size: no claim");
    assert_eq!(h.resizes(), resizes, "and no resize");
}

#[gpui::test]
fn coming_back_after_another_client_typed_claims_again(cx: &mut TestAppContext) {
    let mut h = open(cx, Size::new(80, 60));
    h.activate();
    assert_eq!(h.claims(), 1);
    // The PTY follows the pane, then the user types in the TUI elsewhere.
    let viewer = h.viewer();
    h.session_resized(viewer);
    h.deactivate();
    h.session_resized(Size::new(120, 50));
    h.draw();
    assert_eq!(h.claims(), 1, "nothing while another app has the foreground");
    h.activate();
    assert_eq!(h.claims(), 2, "the window came back to a session sized elsewhere");
}

#[gpui::test]
fn a_pane_coming_into_view_claims_the_size(cx: &mut TestAppContext) {
    let mut h = open(cx, Size::new(80, 60));
    h.show(false);
    h.activate();
    assert_eq!(h.claims(), 0, "a hidden pane doesn't claim on activation");
    h.show(true);
    h.settle();
    assert_eq!(h.claims(), 1, "it claims when it comes into view");
    h.draw();
    assert_eq!(h.claims(), 1, "and not again on later frames");

    // Shown again at the session's size: nothing.
    let viewer = h.viewer();
    h.session_resized(viewer);
    h.show(false);
    h.show(true);
    h.settle();
    assert_eq!(h.claims(), 1, "in view at the session's size: no claim");
}

#[gpui::test]
fn a_held_layout_claims_at_the_size_it_settles_at(cx: &mut TestAppContext) {
    let mut h = open(cx, Size::new(80, 60));
    let id = h.cx.update(|window, _| window.window_handle().window_id());
    h.cx.update(|_, cx| ResizeHold::set(id, true, cx));
    h.activate();
    h.cx.simulate_resize(gpui::size(px(700.0), px(500.0)));
    h.draw();
    assert_eq!(h.claims(), 0, "not mid-motion");
    h.cx.update(|_, cx| ResizeHold::set(id, false, cx));
    h.draw();
    assert_eq!(h.claims(), 1, "once the layout settles");
    let viewer = h.viewer();
    let last = *h.wire.lock().unwrap().resizes.last().unwrap();
    assert_eq!(last, viewer, "after reporting the settled size");
}
