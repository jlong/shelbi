//! A program's clipboard requests, in a pane: only the focused pane of the
//! active window copies, or asks its user about a read; ⌘V and Allow answer
//! that, Escape and Deny turn it down.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{
    prelude::*, ClipboardItem, Context, Entity, Modifiers, TestAppContext, VisualTestContext, Window, WindowAppearance,
};
use shelbi_app::theme::ThemePreference;
use shelbi_client::SessionEvent;
use shelbi_proto::{ClipboardOp, ClipboardOutcome, ClipboardReply, ClipboardRequest, ClipboardText};
use shelbi_term::Size;

use super::session::{Connected, SessionIo};
use super::{PaneEvent, TerminalPane};
use crate::theme::Theme;

#[derive(Default)]
struct Wire {
    typed: Vec<u8>,
    pasted: Vec<String>,
    answers: Vec<ClipboardReply>,
}

struct FakeIo(Arc<Mutex<Wire>>);

impl SessionIo for FakeIo {
    fn input(&self, bytes: Vec<u8>) {
        self.0.lock().unwrap().typed.extend(bytes);
    }
    fn paste(&self, text: String, _: bool) {
        self.0.lock().unwrap().pasted.push(text);
    }
    fn resize(&self, _: Size) {}
    fn answer_clipboard(&self, reply: ClipboardReply) {
        self.0.lock().unwrap().answers.push(reply);
    }
}

struct Harness {
    cx: VisualTestContext,
    pane: Entity<TerminalPane>,
    wire: Arc<Mutex<Wire>>,
    events: UnboundedSender<SessionEvent>,
    notes: Rc<RefCell<Vec<String>>>,
}

impl Harness {
    /// A focused pane in the active window, with `held` on the clipboard.
    fn open(cx: &mut TestAppContext, held: &str) -> Self {
        Self::open_as(cx, held, TerminalPane::attached_to)
    }

    fn open_as(
        cx: &mut TestAppContext,
        held: &str,
        pane: fn(Connected, &mut Window, &mut Context<TerminalPane>) -> TerminalPane,
    ) -> Self {
        cx.update(|cx| cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark)));
        let wire = Arc::new(Mutex::new(Wire::default()));
        let (events, rx) = unbounded();
        let link = Box::new(FakeIo(wire.clone()));
        let window = cx.update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| {
                    let connected =
                        Connected { link, events: rx, size: Size::new(80, 24), name: "demo/orch".into(), cwd: None };
                    pane(connected, window, cx)
                })
            })
            .unwrap()
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let pane = window.root(&mut cx).unwrap();
        let notes = Rc::new(RefCell::new(Vec::new()));
        let heard = notes.clone();
        cx.update(|_, cx| {
            cx.subscribe(&pane, move |_, event: &PaneEvent, _| {
                if let PaneEvent::Note(note) = event {
                    heard.borrow_mut().push(note.clone());
                }
            })
            .detach();
        });
        cx.write_to_clipboard(ClipboardItem::new_string(held.into()));
        let mut h = Self { cx, pane, wire, events, notes };
        h.cx.update(|window, cx| {
            window.activate_window();
            let focus = h.pane.read(cx).focus_handle.clone();
            window.focus(&focus, cx);
        });
        h.draw();
        assert!(h.pane.read_with(&h.cx, |p, _| p.is_focused()));
        h
    }

    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
        self.cx.run_until_parked();
    }

    fn event(&mut self, event: SessionEvent) {
        self.events.unbounded_send(event).unwrap();
        self.draw();
    }

    fn ask(&mut self, id: u64, op: ClipboardOp) {
        self.event(SessionEvent::ClipboardRequest(ClipboardRequest { id, op }));
    }

    fn answers(&self) -> Vec<ClipboardReply> {
        std::mem::take(&mut self.wire.lock().unwrap().answers)
    }

    fn prompted(&mut self) -> bool {
        self.cx.debug_bounds("terminal-clipboard-read").is_some()
    }

    fn click(&mut self, button: &'static str) {
        let at = self.cx.debug_bounds(button).expect("the button is drawn").center();
        self.cx.simulate_click(at, Modifiers::none());
        self.draw();
    }

    fn held(&mut self) -> Option<String> {
        self.cx.read_from_clipboard().and_then(|item| item.text())
    }
}

const PASTE: &str = if crate::keys::MAC { "cmd-v" } else { "ctrl-shift-v" };

fn copy(text: &str) -> ClipboardOp {
    ClipboardOp::Copy { text: ClipboardText::new(text) }
}

#[gpui::test]
fn the_focused_panes_program_copies(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, "before");
    h.ask(3, copy("héllo\n🦀"));
    assert_eq!(h.held().as_deref(), Some("héllo\n🦀"));
    assert_eq!(h.answers(), [ClipboardReply::new(3, ClipboardOutcome::Done)]);
    assert_eq!(*h.notes.borrow(), ["A program copied 7 characters to your clipboard"]);
}

#[gpui::test]
fn a_pane_out_of_focus_gets_nothing(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, "secret");
    h.cx.deactivate_window();
    h.draw();
    h.ask(3, copy("theirs"));
    h.ask(4, ClipboardOp::Read);
    let refused = |id| ClipboardReply::new(id, ClipboardOutcome::NotInFront);
    assert_eq!(h.answers(), [refused(3), refused(4)]);
    assert_eq!(h.held().as_deref(), Some("secret"));
    assert!(!h.prompted());
    assert_eq!(h.notes.borrow().len(), 2);
}

#[gpui::test]
fn a_paste_or_allow_answers_a_read_and_isnt_typed(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, "a\nü");
    for (id, allow) in [(3, true), (4, false)] {
        h.ask(id, ClipboardOp::Read);
        assert!(h.prompted());
        assert_eq!(h.answers(), [], "nothing leaves before the user says so");
        match allow {
            true => h.click("clipboard-read-allow"),
            false => {
                h.cx.simulate_keystrokes(PASTE);
                h.draw();
            }
        }
        assert_eq!(h.answers(), [ClipboardReply::read(id, "a\nü".into())]);
        assert!(!h.prompted());
    }
    assert!(h.wire.lock().unwrap().pasted.is_empty());
    // The next paste is the usual one.
    h.cx.simulate_keystrokes(PASTE);
    h.draw();
    assert_eq!(h.wire.lock().unwrap().pasted, ["a\nü"]);
    assert_eq!(h.answers(), []);
}

#[gpui::test]
fn escape_or_deny_turns_a_read_down(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, "secret");
    let denied = |id| [ClipboardReply::new(id, ClipboardOutcome::Denied)];
    h.ask(3, ClipboardOp::Read);
    h.click("clipboard-read-deny");
    assert_eq!(h.answers(), denied(3));
    h.ask(4, ClipboardOp::Read);
    h.wire.lock().unwrap().typed.clear();
    h.cx.simulate_keystrokes("escape");
    h.draw();
    assert_eq!(h.answers(), denied(4));
    assert_eq!(h.wire.lock().unwrap().typed, b"", "that Escape was the prompt's");
    h.cx.simulate_keystrokes("escape");
    h.draw();
    assert_eq!(h.wire.lock().unwrap().typed, b"\x1b");
}

#[gpui::test]
fn a_read_taken_back_takes_its_prompt(cx: &mut TestAppContext) {
    let mut h = Harness::open(cx, "secret");
    h.ask(3, ClipboardOp::Read);
    h.event(SessionEvent::ClipboardCancel(3));
    assert!(!h.prompted());
    h.cx.simulate_keystrokes(PASTE);
    h.draw();
    assert_eq!(h.answers(), []);
    assert_eq!(h.wire.lock().unwrap().pasted, ["secret"], "an ordinary paste again");
}

/// A job's sheet takes no typing, but its session has nobody else to ask.
#[gpui::test]
fn a_pane_that_only_watches_answers_too(cx: &mut TestAppContext) {
    let mut h = Harness::open_as(cx, "a\nü", TerminalPane::watching);
    h.ask(3, copy("theirs"));
    assert_eq!(h.answers(), [ClipboardReply::new(3, ClipboardOutcome::Done)]);
    h.ask(4, ClipboardOp::Read);
    h.click("clipboard-read-allow");
    assert_eq!(h.answers(), [ClipboardReply::read(4, "theirs".into())]);
}
