//! Split panes in a project tab (`sp-desktop-panes`): the chords, the load
//! menu, focus, close, the ended card, the squeeze and the dividers' drag.
//! And keeping them (`sp-desktop-restore`): the saved layout, reattaching,
//! the ended and can't-attach cards, Relaunch All, a tear-off, remote panes.
//!
//! Windows are the window tests' inert ones. The panes' facts and sessions
//! are fakes ([`TestPanes`]): nothing spawns a process or reads a config;
//! layouts are saved in a temporary folder of each test's own.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{point, size, Modifiers, MouseButton, Pixels, TestAppContext};
use shelbi_app::panes::facts::{EditorFact, MenuFacts};
use shelbi_app::panes::launch::Availability;
use shelbi_app::panes::{LaunchKind, PaneContent, PaneId, PaneLaunch, WorkspacePlace, WorkspaceShell, MAX_PANES};
use shelbi_app::session::{ConnectFailure, GridSize, PaneActivity, RetryPolicy, SessionRef};
use shelbi_client::SessionEvent;
use shelbi_core::RunnerKind;
use shelbi_term::Size;

use super::surface_host::painted;
use super::window_tests::{bounds_in, draw, fixture, open, read, release_at, shown, update, vcx, Fixture};
use super::*;
use crate::elements::terminal::session::{Connected, SessionIo};
use crate::keys::test_keys::pane_spec;
use shelbi_app::panes::PaneCommand;
use crate::panes::store::Found;
use crate::panes::{PaneEnv, PaneFacts, PaneLink, TestPanes, BELL_FLASH, CLOSE_CONFIRM};
use crate::views::overlay::{ActiveOverlay, OverlayEvent};
use crate::views::session_view::SessionConnector;

/// A layout per page (`splits-per-page`).
#[path = "app_pane_page_tests.rs"]
mod pages;

/// The card sliding to the focused region (`pane-focus-slide`).
#[path = "app_card_slide_tests.rs"]
mod card_slide;

/// What the fake panes saw.
#[derive(Default)]
pub(super) struct State {
    /// Each connect: the pane, and its stream (to push output or an exit).
    streams: Mutex<Vec<(PaneId, UnboundedSender<SessionEvent>)>>,
    /// Each link made: the pane and what it runs.
    links: Mutex<Vec<(PaneId, PaneLaunch)>>,
    /// The panes whose session was ended.
    ended: Mutex<Vec<PaneId>>,
    /// Every resize a pane's terminal sent.
    resizes: Mutex<Vec<(PaneId, Size)>>,
    /// How many times a pane's terminal sent its program input.
    inputs: Mutex<usize>,
    /// What was typed into each pane's program, in order.
    typed: Mutex<Vec<(PaneId, Vec<u8>)>>,
    /// Where a pane's program is now (its `cwd` answer).
    cwd: Mutex<Option<PathBuf>>,
    /// How many times the facts were read.
    facts_read: Mutex<usize>,
    /// Each link's spawn flag: whether it may start a session (`false`:
    /// attach only, a restore).
    spawns: Mutex<Vec<(PaneId, bool)>>,
    /// What a look under a pane's name finds (none listed: a live session).
    found: Mutex<std::collections::HashMap<PaneId, Result<Found, String>>>,
    /// Where the layouts are saved (`None`: nowhere).
    layouts: Mutex<Option<PathBuf>>,
    /// What each pane's session is doing (none listed: nobody can tell).
    doing: Mutex<std::collections::HashMap<PaneId, PaneActivity>>,
    /// The project's machine each workspace is on, when it isn't this one.
    machines: Mutex<std::collections::HashMap<String, String>>,
    /// The machine each look was made on.
    looked_on: Mutex<Vec<(PaneId, Option<String>)>>,
    /// The panes whose sessions can't be attached to.
    refuse: Mutex<std::collections::HashSet<PaneId>>,
    /// The agent runner a session runs, by its pane's launch token (none
    /// listed: none known).
    runs: Mutex<std::collections::HashMap<String, RunnerKind>>,
}

impl State {
    /// The links made for pane `id`, each with whether it could spawn.
    pub(super) fn spawned(&self, id: &PaneId) -> Vec<bool> {
        self.spawns.lock().unwrap().iter().filter(|(p, _)| p == id).map(|(_, s)| *s).collect()
    }

    /// Every pane linked so far, in order.
    pub(super) fn linked(&self) -> Vec<(PaneId, PaneLaunch)> {
        self.links.lock().unwrap().clone()
    }

    /// Every pane's program answers that it is in `dir` from now on.
    pub(super) fn answers_cwd(&self, dir: Option<PathBuf>) {
        *self.cwd.lock().unwrap() = dir;
    }

    /// A look under pane `id`'s name finds `found`.
    pub(super) fn finds(&self, id: &PaneId, found: Result<Found, String>) {
        self.found.lock().unwrap().insert(id.clone(), found);
    }

    pub(super) fn stream(&self, id: &PaneId) -> UnboundedSender<SessionEvent> {
        let streams = self.streams.lock().unwrap();
        streams.iter().rev().find(|(p, _)| p == id).map(|(_, s)| s.clone()).expect("a connect")
    }

    pub(super) fn connects(&self, id: &PaneId) -> usize {
        self.streams.lock().unwrap().iter().filter(|(p, _)| p == id).count()
    }

    /// What was typed since the last call: the pane and the bytes, in order.
    pub(super) fn take_typed(&self) -> Vec<(PaneId, Vec<u8>)> {
        std::mem::take(&mut *self.typed.lock().unwrap())
    }

    /// Sessions of `kind`, from the next attach on, run `runner`.
    pub(super) fn runs(&self, kind: &LaunchKind, runner: Option<RunnerKind>) {
        let mut runs = self.runs.lock().unwrap();
        match runner {
            Some(runner) => runs.insert(kind.token(), runner),
            None => runs.remove(&kind.token()),
        };
    }

    pub(super) fn ended(&self) -> Vec<PaneId> {
        self.ended.lock().unwrap().clone()
    }

    fn resizes(&self) -> usize {
        self.resizes.lock().unwrap().len()
    }

    pub(super) fn output(&self, id: &PaneId, text: &str) {
        let data = text.as_bytes().to_vec();
        self.stream(id).unbounded_send(SessionEvent::Output { seq: 0, data }).unwrap();
    }

    pub(super) fn exit(&self, id: &PaneId, code: Option<i32>, reason: Option<&str>) {
        let exited = shelbi_proto::Exited {
            code,
            signal: None,
            reason: reason.map(str::to_string),
        };
        self.stream(id).unbounded_send(SessionEvent::Exited(exited)).unwrap();
    }
}

pub(super) struct FakePanes(pub(super) Arc<State>);

impl PaneEnv for FakePanes {
    fn facts(&self, project: &str) -> Result<PaneFacts, String> {
        *self.0.facts_read.lock().unwrap() += 1;
        Ok(PaneFacts {
            menu: MenuFacts {
                has_project: true,
                shell: Some("zsh".into()),
                editor: EditorFact {
                    detail: "Vim".into(),
                    available: Availability::Ready,
                },
                runners: Vec::new(),
                agents: Vec::new(),
            },
            home: "/Users/me".into(),
            checkout: Some(format!("/repo/{project}").into()),
        })
    }

    fn workspace_place(&self, project: &str, ws: &str) -> Result<WorkspacePlace, String> {
        if ws == "gone" {
            return Err("There's no workspace named gone.".into());
        }
        let machine = self.0.machines.lock().unwrap().get(ws).cloned();
        let root = if machine.is_some() { "/srv" } else { "/repo" };
        Ok(WorkspacePlace { dir: format!("{root}/{project}/.shelbi/wt/{ws}").into(), machine })
    }

    fn machine_host(&self, _: &str, machine: &str) -> Option<String> {
        Some(format!("{machine}.local"))
    }

    fn link(&self, _: &str, id: &PaneId, launch: &PaneLaunch, _: GridSize, spawn: bool) -> PaneLink {
        self.0.links.lock().unwrap().push((id.clone(), launch.clone()));
        self.0.spawns.lock().unwrap().push((id.clone(), spawn));
        let (state, ender, pane) = (self.0.clone(), self.0.clone(), id.clone());
        PaneLink {
            connector: Arc::new(FakePane { state, id: id.clone(), kind: launch.kind.token() }),
            end: Arc::new(move || {
                ender.ended.lock().unwrap().push(pane.clone());
                Ok(())
            }),
            end_in_background: false,
        }
    }

    fn probe(&self, _: &str, id: &PaneId, on: Option<&str>) -> Result<Found, String> {
        self.0.looked_on.lock().unwrap().push((id.clone(), on.map(str::to_string)));
        self.0.found.lock().unwrap().get(id).cloned().unwrap_or(Ok(Found::Live))
    }

    fn activity(&self, _: &str, id: &PaneId, on: Option<&str>) -> PaneActivity {
        self.0.looked_on.lock().unwrap().push((id.clone(), on.map(str::to_string)));
        self.0.doing.lock().unwrap().get(id).copied().unwrap_or(PaneActivity::Unknown)
    }

    fn layout_path(&self, key: &ProjectKey) -> Option<PathBuf> {
        let dir = self.0.layouts.lock().unwrap().clone()?;
        let host = key.host().unwrap_or("local");
        Some(dir.join(host).join(&key.name).join("panes.json"))
    }
}

struct FakePane {
    state: Arc<State>,
    id: PaneId,
    /// Its launch token.
    kind: String,
}

impl SessionConnector for FakePane {
    fn connect(&self, _: &str, _: &SessionRef, _: RetryPolicy) -> Result<Connected, ConnectFailure> {
        if self.state.refuse.lock().unwrap().contains(&self.id) {
            return Err(ConnectFailure::Message("its socket refused the connection".into()));
        }
        let (tx, rx) = unbounded();
        self.state.streams.lock().unwrap().push((self.id.clone(), tx));
        Ok(Connected {
            link: Box::new(FakeIo {
                state: self.state.clone(),
                id: self.id.clone(),
            }),
            events: rx,
            size: Size::new(80, 24),
            name: format!("alpha/pane/{}", self.id),
            cwd: None,
            runner: self.state.runs.lock().unwrap().get(&self.kind).copied(),
        })
    }
}

struct FakeIo {
    state: Arc<State>,
    id: PaneId,
}

impl SessionIo for FakeIo {
    fn input(&self, bytes: Vec<u8>) {
        self.state.typed.lock().unwrap().push((self.id.clone(), bytes));
        *self.state.inputs.lock().unwrap() += 1;
    }
    fn paste(&self, _: String, _: bool) {
        *self.state.inputs.lock().unwrap() += 1;
    }
    fn resize(&self, size: Size) {
        self.state.resizes.lock().unwrap().push((self.id.clone(), size));
    }
    fn cwd(&self) -> Option<std::sync::mpsc::Receiver<Option<PathBuf>>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(self.state.cwd.lock().unwrap().clone());
        Some(rx)
    }
}

/// A window on alpha (Machines shown) with the fake panes, at 1600 × 1000.
fn setup(cx: &mut TestAppContext) -> (Fixture, WindowHandle<ShelbiWindow>, Arc<State>) {
    let f = fixture(cx);
    let state = Arc::new(State::default());
    let env = FakePanes(state.clone());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(env))));
    let h = open(cx, &f, "alpha", 0);
    // The card is where the focus is at once; `card_slide` has its slides.
    update(cx, h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    (f, h, state)
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Press pane chord `cmd` (this platform's keys). Two frames: a split
/// measures the split area on the first and is made on the second, as the
/// window's own redraw would.
fn chord(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, cmd: PaneCommand) {
    vcx(cx, h).simulate_keystrokes(&pane_spec(cmd));
    cx.run_until_parked();
    draw(cx, h);
    draw(cx, h);
}

fn keys(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, spec: &str) {
    vcx(cx, h).simulate_keystrokes(spec);
    cx.run_until_parked();
    draw(cx, h);
}

fn layout(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> shelbi_app::panes::Layout {
    read(cx, h, |w, _| w.shown_panes().map(|s| s.layout().clone()).unwrap_or_else(shelbi_app::panes::Layout::project))
}

fn focused(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> PaneId {
    layout(cx, h).focused().clone()
}

fn main_id(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> PaneId {
    layout(cx, h).main_pane().cloned().expect("a main pane")
}

/// Whether the window keeps panes for any page of tab `tab`.
fn has_panes(w: &ShelbiWindow, tab: &str) -> bool {
    w.panes.keys().any(|at| at.tab == tab)
}

/// Whether the load menu is open.
fn menu_open(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> bool {
    read(cx, h, |w, _| matches!(&w.overlay, Some(ActiveOverlay::Palette { palette, .. }) if palette.menu_open()))
}

/// Split `how` and pick `kind` in the load menu: the new pane.
fn split_with(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, how: PaneCommand, kind: LaunchKind) -> PaneId {
    chord(cx, h, how);
    assert!(menu_open(cx, h), "the split opens the load menu");
    let id = focused(cx, h);
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(kind), window, cx));
    draw(cx, h);
    id
}

fn shell_pane(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> PaneId {
    split_with(cx, h, PaneCommand::SplitRight, LaunchKind::Shell)
}

/// Whether pane `id`'s terminal holds keyboard focus.
pub(super) fn pane_has_keys(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) -> bool {
    update(cx, h, |w, window, cx| {
        w.shown_panes().and_then(|s| s.sessions.get(id)).is_some_and(|s| s.view.read(cx).contains_focus(window, cx))
    })
}

/// Let pane `id`'s program have run past the quick-exit window.
fn age(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) {
    update(cx, h, |w, _, cx| {
        let at = w.pane_home().unwrap();
        let s = w.panes.get_mut(&at).unwrap().sessions.get_mut(id).unwrap();
        s.started = cx.background_executor().now() - Duration::from_secs(10);
    });
}

fn drawn(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: String) -> bool {
    bounds_in(cx, h, leak(selector)).is_some()
}

/// Pick Window ▸ Panes item `id`: the window's handler for what the menu
/// bar dispatches (the smoke test covers the dispatch itself).
fn menu_pick(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) {
    let invoke = crate::menus::MenuInvoke {
        target: crate::menus::tree::MenuAction::Command(id.into()),
        generation: 0,
    };
    update(cx, h, |w, window, cx| w.menu_invoke(&invoke, window, cx));
    draw(cx, h);
    draw(cx, h);
}

/// Run palette row `id` as a user does: the palette chord, `title` typed,
/// the arrows onto the row, Return. The app's own chord (⌘K, Ctrl+Shift+K
/// on Linux): a focused terminal pane keeps Ctrl+Space on Linux.
fn palette_run(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, title: &str, id: &str) {
    keys(cx, h, &crate::keys::test_keys::app_spec("super-k"));
    let typed: Vec<String> = title
        .chars()
        .map(|c| match c {
            ' ' => "space".to_string(),
            c if c.is_uppercase() => format!("shift-{}", c.to_lowercase()),
            c => c.to_string(),
        })
        .collect();
    keys(cx, h, &typed.join(" "));
    loop {
        let (selected, at) = read(cx, h, |w, _| {
            let Some(ActiveOverlay::Palette { palette, .. }) = &w.overlay else {
                panic!("the palette is open");
            };
            let items: Vec<Option<String>> =
                palette.rows().iter().filter_map(|r| r.item()).map(|i| i.entry().map(|e| e.id)).collect();
            let at = items.iter().position(|e| e.as_deref() == Some(id)).unwrap_or_else(|| panic!("the palette lists {id}"));
            (palette.selected_in(items.len()), at)
        });
        if selected == at {
            break;
        }
        assert!(selected < at, "{id} is below the selection");
        keys(cx, h, "down");
    }
    keys(cx, h, "enter");
    draw(cx, h);
}

/// The registry's pane commands (`sp-commands`) reach the same host as the
/// chords: Window ▸ Panes ▸ Split Right splits and opens the load menu, and
/// the palette's and the menu's Focus Pane Left, Zoom Pane and Close Pane
/// act on the layout. The desktop's half of
/// `split_right_reaches_both_clients_pane_hosts`.
#[gpui::test]
fn split_right_from_the_menu_and_palette_reaches_the_pane_host(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    // Commands run for real here (the window tests' tap only records them).
    update(cx, h, |w, _, _| w.tap = None);
    // One pane: the splits are listed, nothing else.
    let listed = |cx: &mut TestAppContext| {
        read(cx, h, |w, _| w.command_model().panes).expect("a project tab splits")
    };
    assert_eq!(listed(cx).count, 1);
    menu_pick(cx, h, "pane:split-right");
    let l = layout(cx, h);
    assert_eq!(l.len(), 2, "the split happened");
    let shell = l.focused().clone();
    let main = l.main_pane().cloned().expect("a main pane");
    assert_ne!(shell, main);
    assert!(menu_open(cx, h), "the split opens the load menu");
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    draw(cx, h);
    assert!(listed(cx).focused_is_session);
    // The palette's rows.
    palette_run(cx, h, "Focus Pane Left", "pane:focus-left");
    assert_eq!(focused(cx, h), main);
    palette_run(cx, h, "Focus Next Pane", "pane:focus-next");
    assert_eq!(focused(cx, h), shell);
    palette_run(cx, h, "Zoom Pane", "pane:zoom");
    assert_eq!(layout(cx, h).zoomed(), Some(&shell));
    // The menu's item reads Unzoom Pane now, and runs the same command.
    let tree = read(cx, h, |w, _| crate::menus::tree::build(&w.command_model(), &w.keymaps, w.window_facts()));
    assert!(tree.items().iter().any(|i| i.title == "Unzoom Pane" && i.enabled));
    menu_pick(cx, h, "pane:zoom");
    assert_eq!(layout(cx, h).zoomed(), None);
    // Close Pane: a shell at its prompt closes at once, and its session ends.
    palette_run(cx, h, "Close Pane", "pane:close");
    assert_eq!(layout(cx, h).len(), 1);
    assert_eq!(state.ended.lock().unwrap().as_slice(), [shell]);
    assert_eq!(listed(cx).count, 1);
}

// ----- one pane ---------------------------------------------------------------

#[gpui::test]
fn a_tab_of_one_pane_draws_as_before(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "no set until a split");
    assert!(bounds_in(cx, h, "panes").is_none(), "the main view, not a pane layout");
    assert!(bounds_in(cx, h, "pane-main").is_none());
}

// ----- split and load (plan 2.2, 9.1) -------------------------------------------

#[gpui::test]
fn a_split_opens_the_load_menu_and_starts_in_the_checkout(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    chord(cx, h, PaneCommand::SplitRight);
    let l = layout(cx, h);
    assert_eq!(l.len(), 2);
    let id = l.focused().clone();
    assert_eq!(l.pane(&id), Some(&PaneContent::Choosing { dir: "/repo/alpha".into() }));
    assert!(menu_open(cx, h));
    assert!(drawn(cx, h, format!("pane-choosing-{id}")), "its placeholder shows under the menu");
    // Esc in the menu is a Shell.
    keys(cx, h, "escape");
    assert!(!menu_open(cx, h));
    let launch = PaneLaunch {
        kind: LaunchKind::Shell,
        dir: "/repo/alpha".into(),
    };
    assert_eq!(layout(cx, h).pane(&id), Some(&PaneContent::Session(launch.clone())));
    assert_eq!(*state.links.lock().unwrap(), [(id.clone(), launch)]);
    assert_eq!(state.connects(&id), 1);
    assert!(pane_has_keys(cx, h, &id), "the new pane takes the keys");
    assert!(drawn(cx, h, "pane-main".into()) && drawn(cx, h, format!("pane-{id}")));
    let main = main_id(cx, h);
    assert!(!drawn(cx, h, format!("pane-cover-{main}")), "the main pane takes its own clicks");
}

#[gpui::test]
fn a_split_from_a_session_pane_starts_where_its_program_is(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let first = shell_pane(cx, h);
    *state.cwd.lock().unwrap() = Some("/repo/alpha/src".into());
    let second = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Editor);
    assert_ne!(first, second);
    assert_eq!(layout(cx, h).pane(&second).and_then(PaneContent::dir), Some(&PathBuf::from("/repo/alpha/src")));
    assert_eq!(*state.facts_read.lock().unwrap(), 1, "the facts are read once per tab");
}

#[gpui::test]
fn a_pane_left_choosing_offers_its_menu_again(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    chord(cx, h, PaneCommand::SplitRight);
    let id = focused(cx, h);
    // The menu goes without a pick (closed under it, as a tab switch does).
    update(cx, h, |w, window, cx| w.close_overlay(window, cx));
    draw(cx, h);
    assert!(!menu_open(cx, h));
    assert!(matches!(layout(cx, h).pane(&id), Some(PaneContent::Choosing { .. })));
    // Return on its placeholder opens it again.
    keys(cx, h, "enter");
    assert!(menu_open(cx, h), "Return reopens the menu");
    update(cx, h, |w, window, cx| w.close_overlay(window, cx));
    // And so does a click.
    let at = bounds_in(cx, h, leak(format!("pane-choosing-{id}"))).unwrap().center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert!(menu_open(cx, h), "a click reopens it");
}

#[gpui::test]
fn splitting_past_the_minimum_size_is_refused(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    vcx(cx, h).simulate_resize(size(px(700.0), px(600.0)));
    draw(cx, h);
    chord(cx, h, PaneCommand::SplitRight);
    assert_eq!(layout(cx, h).len(), 1, "no room beside the main pane");
    assert!(!menu_open(cx, h));
    let toast = read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text));
    assert_eq!(toast.as_deref(), Some("No room to split: make the window bigger or close a pane"));
}

#[gpui::test]
fn the_seventeenth_pane_is_refused(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    vcx(cx, h).simulate_resize(size(px(8000.0), px(8000.0)));
    draw(cx, h);
    for _ in 1..MAX_PANES {
        let how = if layout(cx, h).len().is_multiple_of(2) { PaneCommand::SplitDown } else { PaneCommand::SplitRight };
        // Focus the main pane, so the splits spread out.
        let main = main_id(cx, h);
        update(cx, h, |w, _, _| {
            let at = w.pane_home().unwrap();
            if let Some(set) = w.panes.get_mut(&at) {
                set.layout.focus_pane(&main);
            }
        });
        split_with(cx, h, how, LaunchKind::Shell);
    }
    assert_eq!(layout(cx, h).len(), MAX_PANES);
    chord(cx, h, PaneCommand::SplitRight);
    assert_eq!(layout(cx, h).len(), MAX_PANES, "the layout is unchanged");
    assert!(!menu_open(cx, h));
    assert!(read(cx, h, |w, cx| w.toast_showing(cx).is_some()), "refused with a reason");
}

// ----- focus (plan 5) -------------------------------------------------------------

#[gpui::test]
fn focus_moves_between_panes_and_a_click_focuses_without_reaching_the_program(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    let main = main_id(cx, h);
    assert!(!drawn(cx, h, format!("pane-cover-{shell}")), "the focused pane takes its own clicks");
    chord(cx, h, PaneCommand::Focus(shelbi_app::panes::Direction::Left));
    assert_eq!(focused(cx, h), main);
    assert!(drawn(cx, h, format!("pane-cover-{shell}")), "a click on the unfocused shell isn't its program's");
    chord(cx, h, PaneCommand::FocusNext);
    assert_eq!(focused(cx, h), shell);
    assert!(pane_has_keys(cx, h, &shell));
    chord(cx, h, PaneCommand::FocusPrevious);
    assert_eq!(focused(cx, h), main);
    // A click on the shell focuses it.
    let at = bounds_in(cx, h, leak(format!("pane-cover-{shell}"))).unwrap().center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(focused(cx, h), shell);
    assert!(pane_has_keys(cx, h, &shell));
}

// ----- Ctrl+H, J, K and L (`ctrl-hjkl-panes`) ------------------------------------

/// How many times a pane's program got input.
fn inputs(state: &State) -> usize {
    *state.inputs.lock().unwrap()
}

/// The task's drawing, by its keys: the main pane A, then B over C on the
/// right. From C: Ctrl+K to B, Ctrl+H to A. From A: Ctrl+H to the sidebar,
/// Ctrl+L to the more recent of B and C. From the sidebar: Ctrl+L to the pane
/// last focused. The dark background follows each move. On Linux a terminal
/// keeps every plain Ctrl key (Ctrl+Shift+H stands in for Ctrl+H), so the
/// walk is macOS's.
#[gpui::test]
fn ctrl_hjkl_walk_the_panes_with_the_sidebar_leftmost(cx: &mut TestAppContext) {
    if !crate::keys::MAC {
        return;
    }
    let (_f, h, state) = setup(cx);
    let b = shell_pane(cx, h);
    let a = main_id(cx, h);
    let c = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    let panes = [&a, &b, &c];
    assert_eq!(focused(cx, h), c);
    assert!(pane_has_keys(cx, h, &c));

    // The bottom of the stack: Ctrl+J does nothing and sends nothing.
    let sent = inputs(&state);
    keys(cx, h, "ctrl-j");
    assert_eq!(focused(cx, h), c);
    assert_eq!(inputs(&state), sent, "no Ctrl+J reached C's program");
    // From C: Ctrl+K to B; at the top Ctrl+K does nothing either.
    keys(cx, h, "ctrl-k");
    assert_eq!(focused(cx, h), b);
    assert!(pane_has_keys(cx, h, &b));
    assert_eq!(dark_regions(cx, h, &panes), [format!("pane-{b}")]);
    keys(cx, h, "ctrl-k");
    assert_eq!(focused(cx, h), b);
    assert_eq!(inputs(&state), sent, "no Ctrl+K reached B's program");
    keys(cx, h, "ctrl-j");
    assert_eq!(focused(cx, h), c);
    // Enter and Backspace reach the program and move nothing.
    keys(cx, h, "enter");
    keys(cx, h, "backspace");
    assert_eq!(focused(cx, h), c);
    assert_eq!(inputs(&state), sent + 2);
    // Ctrl+L at the right edge keeps focus.
    keys(cx, h, "ctrl-l");
    assert_eq!(focused(cx, h), c);
    assert!(pane_has_keys(cx, h, &c));

    // From C: Ctrl+H to A.
    keys(cx, h, "ctrl-h");
    assert_eq!(focused(cx, h), a);
    assert_eq!(dark_regions(cx, h, &panes), ["pane-main"]);
    // From A: Ctrl+H to the sidebar, the layout keeping A.
    keys(cx, h, "ctrl-h");
    assert!(nav_has_keys(cx, h));
    assert_eq!(focused(cx, h), a);
    assert_eq!(dark_regions(cx, h, &panes), ["leading-column"]);
    // Ctrl+J and Ctrl+K are the sidebar's from there, as before.
    keys(cx, h, "ctrl-j");
    keys(cx, h, "ctrl-k");
    assert!(nav_has_keys(cx, h));
    // Ctrl+L: back to A, then on to C (more recent than B).
    keys(cx, h, "ctrl-l");
    assert_eq!(focused(cx, h), a);
    assert!(!nav_has_keys(cx, h));
    assert_eq!(dark_regions(cx, h, &panes), ["pane-main"]);
    keys(cx, h, "ctrl-l");
    assert_eq!(focused(cx, h), c);
    assert_eq!(dark_regions(cx, h, &panes), [format!("pane-{c}")]);
    // Once B was focused last, Ctrl+L from A goes to B.
    keys(cx, h, "ctrl-k");
    keys(cx, h, "ctrl-h");
    keys(cx, h, "ctrl-l");
    assert_eq!(focused(cx, h), b);
    // From a pane, out to the sidebar and back: the pane last focused.
    keys(cx, h, "ctrl-h");
    keys(cx, h, "ctrl-h");
    assert!(nav_has_keys(cx, h));
    keys(cx, h, "ctrl-l");
    assert_eq!(focused(cx, h), a, "A was focused last on the way out");
    assert_eq!(inputs(&state), sent + 2, "no focus key reached a program");
}

/// With one pane, or panes only side by side, Ctrl+J and Ctrl+K reach the
/// program unchanged.
#[gpui::test]
fn ctrl_j_and_k_reach_the_program_without_stacked_panes(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let b = shell_pane(cx, h);
    let sent = inputs(&state);
    keys(cx, h, "ctrl-j");
    keys(cx, h, "ctrl-k");
    assert_eq!(focused(cx, h), b);
    assert_eq!(inputs(&state), sent + 2, "both reached the shell");
    // An unsplit tab: Ctrl+H and Ctrl+L step between the sidebar and the
    // main area as before.
    update(cx, h, |w, window, cx| {
        w.run_pane_command(PaneCommand::Close, window, cx);
    });
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 1);
    update(cx, h, |w, window, cx| w.focus_main(window, cx));
    if crate::keys::MAC {
        keys(cx, h, "ctrl-h");
        assert!(nav_has_keys(cx, h));
        keys(cx, h, "ctrl-l");
        assert!(!nav_has_keys(cx, h));
    }
}

// ----- the dark background follows the focus (`focus-background`) ------------------

/// The color painted in region `selector`: at its edge (a terminal's inset)
/// and in its body, which must agree. Something floating over the body (the
/// palette, a dialog) leaves the edge alone to go by.
pub(super) fn painted_in(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: String) -> gpui::Hsla {
    let area = bounds_in(cx, h, leak(selector.clone())).unwrap_or_else(|| panic!("{selector} is drawn"));
    let (edge, body) = (
        // Clear of the card's rounded corner.
        point(area.left() + px(5.0), area.bottom() - px(5.0)),
        point(area.left() + area.size.width * 0.5, area.top() + area.size.height * 0.75),
    );
    update(cx, h, |w, window, _| {
        let at = |p| painted::fill(window, p).unwrap_or_else(|| panic!("{selector} is painted"));
        let covered = w.overlay.is_some() || w.modal_open() || w.tab_menu.is_open();
        assert!(covered || painted::same(at(edge), at(body)), "{selector}: its inset is its body's color");
        at(edge)
    })
}

/// Which regions are on the canvas: the nav and each pane in `panes`. Every
/// other must be on the sidebar's color.
fn dark_regions(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, panes: &[&PaneId]) -> Vec<String> {
    draw(cx, h);
    let theme = cx.update(|cx| *cx.global::<Theme>());
    let mut regions = vec!["leading-column".to_string()];
    regions.extend(panes.iter().map(|id| {
        let main = layout(cx, h).main_pane() == Some(*id);
        if main { "pane-main".into() } else { format!("pane-{id}") }
    }));
    regions.retain(|region| {
        let color = painted_in(cx, h, region.clone());
        let dark = painted::same(color, theme.canvas);
        assert!(dark || painted::same(color, theme.sidebar), "{region}: neither surface: {color:?}");
        dark
    });
    regions
}

#[gpui::test]
fn the_focused_pane_or_the_nav_alone_is_on_the_canvas(cx: &mut TestAppContext) {
    use shelbi_app::panes::Direction;
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    let main = main_id(cx, h);
    let panes = [&main, &shell];
    let shell_region = format!("pane-{shell}");
    assert_eq!(dark_regions(cx, h, &panes), [shell_region.as_str()], "the new pane");

    // By key.
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    assert_eq!(dark_regions(cx, h, &panes), ["pane-main"]);
    // By the mouse.
    let at = bounds_in(cx, h, leak(format!("pane-cover-{shell}"))).unwrap().center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(dark_regions(cx, h, &panes), [shell_region.as_str()]);
    // By the palette (the command runs for real, not into the tests' tap).
    update(cx, h, |w, _, _| w.tap = None);
    palette_run(cx, h, "Focus Pane Left", "pane:focus-left");
    assert_eq!(dark_regions(cx, h, &panes), ["pane-main"]);

    // The nav takes it from every pane, and gives it back.
    chord(cx, h, PaneCommand::Focus(Direction::Right));
    update(cx, h, |w, window, cx| w.focus_sidebar(window, cx));
    assert_eq!(dark_regions(cx, h, &panes), ["leading-column"]);
    update(cx, h, |w, window, cx| w.focus_main(window, cx));
    assert_eq!(dark_regions(cx, h, &panes), [shell_region.as_str()]);

    // A press in the main pane, the pane last focused, with the keys on the
    // nav.
    chord(cx, h, PaneCommand::Focus(Direction::Left));
    update(cx, h, |w, window, cx| w.focus_sidebar(window, cx));
    assert_eq!(dark_regions(cx, h, &panes), ["leading-column"]);
    let at = bounds_in(cx, h, "pane-main").unwrap().center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(dark_regions(cx, h, &panes), ["pane-main"]);

    // A third pane.
    let third = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    assert_eq!(dark_regions(cx, h, &[&main, &shell, &third]), [format!("pane-{third}")]);

    // Zoomed, it is all there is; the nav still takes the focus from it.
    chord(cx, h, PaneCommand::Zoom);
    assert_eq!(dark_regions(cx, h, &[&third]), [format!("pane-{third}")]);
    update(cx, h, |w, window, cx| w.focus_sidebar(window, cx));
    assert_eq!(dark_regions(cx, h, &[&third]), ["leading-column"]);
    update(cx, h, |w, window, cx| w.focus_main(window, cx));
    chord(cx, h, PaneCommand::Zoom);

    // Too small for three, the focused one alone.
    vcx(cx, h).simulate_resize(size(px(560.0), px(420.0)));
    draw(cx, h);
    assert!(drawn(cx, h, "pane-squeezed".into()));
    assert_eq!(dark_regions(cx, h, &[&third]), [format!("pane-{third}")]);
}

#[gpui::test]
fn what_floats_over_the_regions_moves_no_background(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    let main = main_id(cx, h);
    let panes = [&main, &shell];
    for nav in [false, true] {
        update(cx, h, |w, window, cx| if nav { w.focus_sidebar(window, cx) } else { w.focus_main(window, cx) });
        let was = dark_regions(cx, h, &panes);
        assert_eq!(was, [if nav { "leading-column".to_string() } else { format!("pane-{shell}") }]);
        // The palette.
        update(cx, h, |w, window, cx| w.open_palette(window, cx));
        assert!(read(cx, h, |w, _| w.overlay.is_some()));
        assert_eq!(dark_regions(cx, h, &panes), was, "under the palette");
        keys(cx, h, "escape");
        assert_eq!(dark_regions(cx, h, &panes), was, "the palette closed");
        // A dialog.
        update(cx, h, |w, window, cx| w.open_feedback(window, cx));
        assert!(read(cx, h, |w, _| w.modal_open()));
        assert_eq!(dark_regions(cx, h, &panes), was, "under a dialog");
        keys(cx, h, "escape");
        assert!(!read(cx, h, |w, _| w.modal_open()));
        assert_eq!(dark_regions(cx, h, &panes), was, "the dialog closed");
        // A tab's menu.
        super::window_tests::right_click_in(cx, h, "tab-alpha");
        assert!(read(cx, h, |w, _| w.tab_menu.is_open()));
        assert_eq!(dark_regions(cx, h, &panes), was, "under a menu");
        keys(cx, h, "escape");
        assert_eq!(dark_regions(cx, h, &panes), was, "the menu closed");
    }
    // The load menu, over the pane a split just made and focused.
    update(cx, h, |w, window, cx| w.focus_main(window, cx));
    chord(cx, h, PaneCommand::SplitDown);
    assert!(menu_open(cx, h));
    let new = focused(cx, h);
    draw(cx, h);
    let theme = cx.update(|cx| *cx.global::<Theme>());
    assert!(painted::same(painted_in(cx, h, format!("pane-choosing-{new}")), theme.canvas));
    assert_eq!(dark_regions(cx, h, &panes), Vec::<String>::new());
}

/// Whether the nav's rows have the keyboard (the window's own handle).
fn nav_has_keys(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> bool {
    update(cx, h, |w, window, _| w.client.focus() == Focus::Sidebar && w.focus_handle.is_focused(window))
}

/// A project's name being edited, on its tab or in the sidebar's header
/// (`rename-shell-tabs`), moves neither the dark background nor the focus:
/// Return and Esc give the keyboard back to the nav or the pane that had it.
/// A click elsewhere takes both.
#[gpui::test]
fn a_rename_moves_no_background_and_gives_the_keyboard_back(cx: &mut TestAppContext) {
    use super::rename_tests::{double_click, editing};
    use super::window_tests::{click_in, right_click_in};
    let (_f, h, _) = setup(cx);
    // Only an active window tells the field that the keyboard left.
    update(cx, h, |w, window, _| {
        w.reduce_motion = Rc::new(|| true);
        window.activate_window()
    });
    let shell = shell_pane(cx, h);
    let main = main_id(cx, h);
    let panes = [&main, &shell];
    let shell_region = format!("pane-{shell}");
    let focus = |cx: &mut TestAppContext, nav: bool| {
        update(cx, h, |w, window, cx| if nav { w.focus_sidebar(window, cx) } else { w.focus_main(window, cx) });
        draw(cx, h);
    };
    for nav in [true, false] {
        let was = [if nav { "leading-column" } else { shell_region.as_str() }];
        for name in ["sidebar-header-name", "tab-alpha"] {
            for menu in [false, true] {
                for close in ["enter", "escape"] {
                    let what = format!("{name}, the nav focused: {nav}, by its menu: {menu}, {close}");
                    focus(cx, nav);
                    assert_eq!(dark_regions(cx, h, &panes), was, "{what}: before");
                    if menu {
                        right_click_in(cx, h, name);
                        click_in(cx, h, "tab-context-rename");
                    } else {
                        double_click(cx, h, name);
                    }
                    assert_eq!(editing(cx, h), Some("Alpha".into()), "{what}");
                    assert_eq!(dark_regions(cx, h, &panes), was, "{what}: editing");
                    // Another frame, and a key typed, change nothing.
                    keys(cx, h, "end");
                    assert_eq!(dark_regions(cx, h, &panes), was, "{what}: still editing");
                    keys(cx, h, close);
                    assert_eq!(editing(cx, h), None, "{what}");
                    assert_eq!(dark_regions(cx, h, &panes), was, "{what}: after");
                    assert_eq!((nav_has_keys(cx, h), pane_has_keys(cx, h, &shell)), (nav, !nav), "{what}: the keyboard");
                }
            }
            // Clicked away from: into the main pane, then onto the other.
            for (region, at_shell) in [("pane-main", false), (shell_region.as_str(), true)] {
                focus(cx, nav);
                if !nav && at_shell {
                    // From the main pane.
                    chord(cx, h, PaneCommand::Focus(shelbi_app::panes::Direction::Left));
                }
                double_click(cx, h, name);
                assert!(editing(cx, h).is_some());
                let at = bounds_in(cx, h, leak(region.to_string())).unwrap().center();
                vcx(cx, h).simulate_click(at, Modifiers::none());
                cx.run_until_parked();
                draw(cx, h);
                assert_eq!(editing(cx, h), None, "{name}, nav {nav}: a click on {region} closes the field");
                assert_eq!(dark_regions(cx, h, &panes), [region], "{name}, nav {nav}: where the click was");
                assert_eq!(pane_has_keys(cx, h, &shell), at_shell, "{name}, nav {nav}");
                assert!(!nav_has_keys(cx, h));
                chord(cx, h, PaneCommand::Focus(shelbi_app::panes::Direction::Right));
            }
        }
    }
    // Window ▸ Panes from the field moves the focus to that pane (the
    // command runs for real, not into the tests' tap).
    update(cx, h, |w, _, _| w.tap = None);
    focus(cx, true);
    double_click(cx, h, "tab-alpha");
    menu_pick(cx, h, "pane:focus-left");
    assert_eq!((editing(cx, h), dark_regions(cx, h, &panes)), (None, vec!["pane-main".to_string()]));
    // The window going inactive saves, and the keyboard is where it was
    // when it comes back.
    focus(cx, true);
    double_click(cx, h, "sidebar-header-name");
    vcx(cx, h).deactivate_window();
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(editing(cx, h), None, "another window came to the front");
    update(cx, h, |_, window, _| window.activate_window());
    assert_eq!(dark_regions(cx, h, &panes), ["leading-column"]);
    assert!(nav_has_keys(cx, h));
}

/// A window in the background keeps its regions as they were.
#[gpui::test]
fn a_background_window_keeps_its_backgrounds(cx: &mut TestAppContext) {
    let (f, a, _) = setup(cx);
    let shell = shell_pane(cx, a);
    let main = main_id(cx, a);
    update(cx, a, |_, window, _| window.activate_window());
    let was = dark_regions(cx, a, &[&main, &shell]);
    let b = open(cx, &f, "alpha", 1);
    update(cx, b, |_, window, _| window.activate_window());
    assert_eq!(dark_regions(cx, a, &[&main, &shell]), was);
}

/// The program in a pane doesn't hear of it: the background is the client's
/// to paint.
#[gpui::test]
fn a_focus_change_sends_the_program_nothing_but_its_background(cx: &mut TestAppContext) {
    use shelbi_app::panes::Direction;
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    state.output(&shell, "$ ");
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    draw(cx, h);
    let grid = |cx: &mut TestAppContext| {
        read(cx, h, |w, cx| {
            let set = w.shown_panes().unwrap();
            set.sessions[&shell].view.read(cx).pane().unwrap().read(cx).view().emulator().size()
        })
    };
    let (resizes, connects, size) = (state.resizes(), state.connects(&shell), grid(cx));
    *state.inputs.lock().unwrap() = 0;
    for _ in 0..2 {
        chord(cx, h, PaneCommand::Focus(Direction::Left));
        update(cx, h, |w, window, cx| w.focus_sidebar(window, cx));
        draw(cx, h);
        chord(cx, h, PaneCommand::Focus(Direction::Right));
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        draw(cx, h);
    }
    assert_eq!(state.resizes(), resizes, "no resize");
    assert_eq!(state.connects(&shell), connects, "no reconnect");
    assert_eq!(*state.inputs.lock().unwrap(), 0, "no input");
    assert_eq!(grid(cx), size);
}

/// On a translucent window each region paints its surface once: a second
/// coat would thicken the glass there.
#[gpui::test]
fn no_region_is_painted_twice_on_the_glass(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    cx.update(|cx| {
        let glass = cx.global::<Theme>().with_opacity(0.7);
        crate::theme::install(glass, cx);
    });
    let once = |cx: &mut TestAppContext, region: String, what: &str| {
        draw(cx, h);
        let area = bounds_in(cx, h, leak(region.clone())).unwrap_or_else(|| panic!("{region} is drawn"));
        let at = point(area.left() + px(3.0), area.bottom() - px(20.0));
        let coats = update(cx, h, |_, window, _| painted::coats(window, at));
        assert_eq!(coats.len(), 1, "{what}, {region}: {coats:?}");
        assert!((coats[0].a - 0.7).abs() < 0.01, "{what}, {region}: {coats:?}");
    };
    once(cx, "leading-column".into(), "one pane");
    let shell = shell_pane(cx, h);
    for nav in [false, true] {
        update(cx, h, |w, window, cx| if nav { w.focus_sidebar(window, cx) } else { w.focus_main(window, cx) });
        for region in ["leading-column".to_string(), "pane-main".into(), format!("pane-{shell}"), "pane-divider-0".into()] {
            once(cx, region, if nav { "the nav focused" } else { "a pane focused" });
        }
    }
}

/// The window's card and each region's bounds, for the tests below.
fn card_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Bounds<Pixels> {
    draw(cx, h);
    update(cx, h, |_, window, cx| crate::theme::card::bounds(window, cx)).expect("a card")
}

#[gpui::test]
fn the_focused_region_is_the_card_at_its_distances(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    draw(cx, h);
    let window = update(cx, h, |_, window, _| window.viewport_size());
    let nav = bounds_in(cx, h, "leading-column").unwrap();
    let main = bounds_in(cx, h, "main-area").unwrap();
    // 8 from the window's edges, 4 under the title bar, 8 from each other.
    assert_eq!((nav.left(), nav.size.width), (px(8.0), px(280.0)));
    assert_eq!(main.left() - nav.right(), px(8.0));
    assert_eq!(window.width - main.right(), px(8.0));
    for region in [nav, main] {
        assert_eq!((region.top(), window.height - region.bottom()), (px(56.0), px(8.0)));
    }
    assert_eq!(card_of(cx, h), main);
    update(cx, h, |w, window, cx| w.focus_sidebar(window, cx));
    assert_eq!(card_of(cx, h), nav, "the nav, focused");
    assert_eq!(bounds_in(cx, h, "main-area").unwrap(), main, "nothing moves");

    // Split: each pane 8 from the next, and the focus moves only the card.
    let shell = shell_pane(cx, h);
    draw(cx, h);
    let shell_region = leak(format!("pane-{shell}"));
    let (left, right) = (bounds_in(cx, h, "pane-main").unwrap(), bounds_in(cx, h, shell_region).unwrap());
    assert_eq!((left.left(), right.right()), (main.left(), main.right()));
    assert_eq!(right.left() - left.right(), px(8.0));
    assert_eq!(card_of(cx, h), right);
    let resizes = state.resizes();
    chord(cx, h, PaneCommand::Focus(shelbi_app::panes::Direction::Left));
    assert_eq!(card_of(cx, h), left);
    update(cx, h, |w, window, cx| w.focus_sidebar(window, cx));
    assert_eq!(card_of(cx, h), nav);
    assert_eq!(bounds_in(cx, h, "pane-main").unwrap(), left);
    assert_eq!(bounds_in(cx, h, shell_region).unwrap(), right);
    assert_eq!(state.resizes(), resizes, "no terminal resizes");
}

#[gpui::test]
fn a_hidden_sidebar_leaves_the_main_area_the_windows_edge(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    update(cx, h, |w, _, cx| {
        w.reduce_motion = Rc::new(|| true);
        w.toggle_sidebar(cx);
    });
    draw(cx, h);
    draw(cx, h);
    assert!(bounds_in(cx, h, "leading-column").is_none());
    assert_eq!(bounds_in(cx, h, "main-area").unwrap().left(), px(8.0));
}

/// Nothing shows past the card's corners, and everything off the card is
/// the one background: on glass, one coat of it.
#[gpui::test]
fn the_background_shows_past_the_cards_corners(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let _ = shell_pane(cx, h);
    for opacity in [1.0, 0.7] {
        cx.update(|cx| {
            let theme = cx.global::<Theme>().with_opacity(opacity);
            crate::theme::install(theme, cx);
        });
        for nav in [false, true] {
            update(cx, h, |w, window, cx| if nav { w.focus_sidebar(window, cx) } else { w.focus_main(window, cx) });
            let card = card_of(cx, h);
            let past = [
                card.origin + point(px(1.0), px(1.0)),
                card.top_right() + point(px(-1.0), px(1.0)),
                card.bottom_left() + point(px(1.0), px(-1.0)),
                card.bottom_right() + point(px(-1.0), px(-1.0)),
                // The title bar's end and the window's edge.
                point(card.right(), px(20.0)),
                point(px(2.0), px(400.0)),
            ];
            let (ground, coats) = update(cx, h, |_, window, cx| {
                (cx.global::<Theme>().sidebar, past.map(|at| painted::coats(window, at)))
            });
            for (at, coats) in past.iter().zip(coats) {
                let what = format!("{at:?} at {opacity}, the nav focused: {nav}: {coats:?}");
                assert!(painted::same(*coats.last().expect("painted"), ground), "{what}");
                assert!(opacity == 1.0 || coats.len() == 1, "{what}");
            }
        }
    }
}

#[gpui::test]
fn a_gaps_line_lights_only_while_it_is_dragged(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let _ = shell_pane(cx, h);
    draw(cx, h);
    for (grab, line) in [("pane-grab-0", "pane-divider-lit-0"), ("sidebar-resize", "sidebar-resize-lit")] {
        let gap = bounds_in(cx, h, grab).unwrap_or_else(|| panic!("{grab}"));
        assert_eq!(gap.size.width, px(8.0), "{grab}: the whole gap");
        assert!(bounds_in(cx, h, line).is_none(), "{line} at rest");
        vcx(cx, h).simulate_mouse_down(gap.center(), MouseButton::Left, Modifiers::none());
        let to = gap.center() + point(px(30.0), px(0.0));
        vcx(cx, h).simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
        draw(cx, h);
        let lit = bounds_in(cx, h, line).unwrap_or_else(|| panic!("{line} while dragged"));
        assert_eq!(lit.size.width, px(2.0));
        let moved = bounds_in(cx, h, grab).unwrap();
        assert!(moved.left() > gap.left(), "{grab} follows the pointer");
        assert!((lit.center().x - moved.center().x).abs() < px(1.0));
        release_at(cx, h, to);
        draw(cx, h);
        assert!(bounds_in(cx, h, line).is_none(), "{line} once let go");
    }
}

/// ⌘` (`cmd-backtick-machines`) is the window's, not the focused
/// terminal's: from a shell pane with the keys it brings the last window
/// forward.
#[gpui::test]
fn previous_place_works_from_a_focused_terminal(cx: &mut TestAppContext) {
    let (f, a, _) = setup(cx);
    let b = open(cx, &f, "alpha", 1);
    for h in [b, a] {
        update(cx, h, |_, window, _| window.activate_window());
    }
    let shell = shell_pane(cx, a);
    assert!(pane_has_keys(cx, a, &shell), "the shell's terminal has the keys");
    let front = |cx: &mut TestAppContext| cx.update(|cx| cx.active_window().and_then(|w| w.downcast::<ShelbiWindow>()));
    assert_eq!(front(cx), Some(a));
    let tap = crate::menus::tree::keystroke(&crate::keys::previous_place_chord()).unwrap();
    keys(cx, a, &tap);
    assert_eq!(front(cx), Some(b), "the window took ⌘` from the terminal");
    vcx(cx, b).simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.update(|cx| super::places::walking(cx)), "⌘ up: committed");
}

#[gpui::test]
fn focus_returns_to_the_last_focused_pane_after_the_palette(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    assert!(pane_has_keys(cx, h, &shell));
    update(cx, h, |w, window, cx| w.open_palette(window, cx));
    assert!(!pane_has_keys(cx, h, &shell), "the palette has the keys");
    keys(cx, h, "escape");
    assert!(read(cx, h, |w, _| w.overlay.is_none()));
    assert!(pane_has_keys(cx, h, &shell), "back to the shell, not the main pane");
    assert_eq!(focused(cx, h), shell);
    // A pick in the sidebar shows in the main pane, which takes focus.
    let shown = SidebarTarget::View(View::Machines);
    update(cx, h, |w, window, cx| {
        w.tap = None;
        w.activate_target(shown, window, cx)
    });
    assert_eq!(focused(cx, h), main_id(cx, h));
}

#[gpui::test]
fn a_tab_switch_detaches_the_panes_and_coming_back_reattaches_them(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    assert_eq!(state.connects(&shell), 1);
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "beta has none");
    assert!(read(cx, h, |w, _| has_panes(w, "alpha")), "alpha keeps its set");
    assert!(state.ended().is_empty(), "its session keeps running");
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 2);
    assert_eq!(state.connects(&shell), 2, "attached again");
    assert_eq!(focused(cx, h), shell, "the pane it left focused");
}

// ----- arrange (plan 2.1, 5) ---------------------------------------------------------

#[gpui::test]
fn zoom_shows_one_pane_with_its_chip(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    chord(cx, h, PaneCommand::Zoom);
    assert_eq!(layout(cx, h).zoomed(), Some(&shell));
    assert!(bounds_in(cx, h, "pane-zoom-chip").is_some());
    assert!(bounds_in(cx, h, "pane-main").is_none(), "the main pane hides behind the zoom");
    chord(cx, h, PaneCommand::Zoom);
    assert!(layout(cx, h).zoomed().is_none());
    assert!(bounds_in(cx, h, "pane-zoom-chip").is_none());
}

#[gpui::test]
fn resize_swap_and_equalize_move_the_layout(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    let before = bounds_in(cx, h, leak(format!("pane-{shell}"))).unwrap();
    chord(cx, h, PaneCommand::Resize(shelbi_app::panes::Direction::Left));
    let wider = bounds_in(cx, h, leak(format!("pane-{shell}"))).unwrap();
    assert!(wider.size.width > before.size.width, "⌃⌘← grows the right pane leftward");
    chord(cx, h, PaneCommand::Equalize);
    let even = bounds_in(cx, h, leak(format!("pane-{shell}"))).unwrap();
    assert!((even.size.width - before.size.width).abs() < px(1.0));
    chord(cx, h, PaneCommand::Swap(shelbi_app::panes::Direction::Left));
    let swapped = bounds_in(cx, h, leak(format!("pane-{shell}"))).unwrap();
    let main = bounds_in(cx, h, "pane-main").unwrap();
    assert!(swapped.origin.x < main.origin.x, "the shell is on the left now");
    assert_eq!(focused(cx, h), shell, "focus goes with it");
}

#[gpui::test]
fn a_window_too_small_for_its_layout_shows_the_focused_pane_only(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    let weights = layout(cx, h);
    vcx(cx, h).simulate_resize(size(px(700.0), px(600.0)));
    draw(cx, h);
    draw(cx, h);
    assert!(bounds_in(cx, h, "pane-squeezed").is_some(), "the band says so");
    assert!(drawn(cx, h, format!("pane-{shell}")));
    assert!(bounds_in(cx, h, "pane-main").is_none());
    assert_eq!(layout(cx, h), weights, "the layout is unchanged");
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    draw(cx, h);
    assert!(bounds_in(cx, h, "pane-squeezed").is_none(), "back when it grows");
    assert!(bounds_in(cx, h, "pane-main").is_some());
}

#[gpui::test]
fn dragging_a_divider_holds_pty_resizes_until_release(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    draw(cx, h);
    let before = bounds_in(cx, h, leak(format!("pane-{shell}"))).unwrap();
    let sent = state.resizes();
    let grab = bounds_in(cx, h, "pane-grab-0").expect("a divider").center();
    vcx(cx, h).simulate_mouse_down(grab, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    for dx in [20.0, 40.0, 60.0, 80.0] {
        let to = point(grab.x - px(dx), grab.y);
        vcx(cx, h).simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
        draw(cx, h);
        assert!(update(cx, h, |_, window, cx| ResizeHold::holds(window, cx)), "held while dragging");
    }
    let during = bounds_in(cx, h, leak(format!("pane-{shell}"))).unwrap();
    assert!(during.size.width > before.size.width, "the layout follows the mouse live");
    assert_eq!(state.resizes(), sent, "no PTY resize mid-drag");
    release_at(cx, h, point(grab.x - px(80.0), grab.y));
    draw(cx, h);
    draw(cx, h);
    assert!(!update(cx, h, |_, window, cx| ResizeHold::holds(window, cx)));
    assert!(state.resizes() > sent, "the terminal takes its size once let go");
    assert!(state.resizes() - sent <= 2, "once, not per pixel");
}

// ----- ending (catalog rows 1 to 3) -------------------------------------------------------

#[gpui::test]
fn exiting_a_shell_closes_its_pane(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    age(cx, h, &shell);
    state.exit(&shell, Some(0), None);
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 1, "a clean exit closes the pane");
    assert_eq!(focused(cx, h), main_id(cx, h), "focus goes to the pane before it");
}

#[gpui::test]
fn a_failed_pane_keeps_its_last_lines_and_offers_relaunch(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    age(cx, h, &shell);
    state.output(&shell, "building\r\nerror: it broke\r\n");
    cx.run_until_parked();
    state.exit(&shell, Some(1), None);
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 2, "the pane stays");
    let ended = read(cx, h, |w, _| w.shown_panes().unwrap().sessions[&shell].ended.clone()).expect("its card");
    assert_eq!(ended.how, "exited with status 1");
    assert_eq!(ended.lines, ["building", "error: it broke"]);
    assert!(drawn(cx, h, format!("pane-ended-{shell}")));
    // Relaunch: a fresh session under the same name.
    let connects = state.connects(&shell);
    let at = bounds_in(cx, h, leak(format!("pane-relaunch-{shell}"))).unwrap().center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(state.connects(&shell), connects + 1);
    assert!(!drawn(cx, h, format!("pane-ended-{shell}")));
    assert!(read(cx, h, |w, _| w.shown_panes().unwrap().sessions[&shell].ended.is_none()));
}

#[gpui::test]
fn an_agent_that_exits_at_once_keeps_its_pane_with_the_reason(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let agent = split_with(cx, h, PaneCommand::SplitRight, LaunchKind::Agent("developer".into()));
    state.exit(&agent, Some(0), Some("claude: not logged in"));
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 2, "an agent's exit keeps its pane");
    let ended = read(cx, h, |w, _| w.shown_panes().unwrap().sessions[&agent].ended.clone()).unwrap();
    assert_eq!(ended.how, "claude: not logged in");
    assert!(drawn(cx, h, format!("pane-ended-{agent}")));
    // A shell exiting at once keeps its pane too (its error shows).
    let shell = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    state.exit(&shell, Some(0), None);
    cx.run_until_parked();
    assert_eq!(layout(cx, h).len(), 3, "a quick exit keeps the pane");
}

// ----- close (catalog rows 26, 27) -------------------------------------------------------------

#[gpui::test]
fn cmd_w_closes_the_focused_pane_first(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(layout(cx, h).len(), 1, "the shell at its prompt closes at once");
    assert_eq!(state.ended(), [shell], "and its session ends");
    assert!(read(cx, h, |w, _| !w.chooser), "the window stays");
    assert_eq!(super::window_tests::windows(cx).len(), 1);
}

#[gpui::test]
fn closing_a_busy_pane_asks_first(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let editor = split_with(cx, h, PaneCommand::SplitRight, LaunchKind::Editor);
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(layout(cx, h).len(), 2, "an editor asks first");
    let toast = read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text)).expect("it asks");
    assert!(toast.starts_with("Editor in /repo/alpha is running"), "{toast}");
    // Too late to be the second press: it asks again.
    cx.executor().advance_clock(CLOSE_CONFIRM);
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(layout(cx, h).len(), 2, "past the confirm window it asks again");
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(layout(cx, h).len(), 1, "the second ⌘W closes it");
    assert_eq!(state.ended(), [editor]);

    // A shell with a full-screen program in front asks too.
    let shell = shell_pane(cx, h);
    state.output(&shell, "\x1b[?1049h");
    cx.run_until_parked();
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(layout(cx, h).len(), 2, "vim in the shell: it asks");
    state.output(&shell, "\x1b[?1049l");
    cx.run_until_parked();
    // Back at the prompt it closes at once, not as a second press.
    cx.executor().advance_clock(CLOSE_CONFIRM);
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(layout(cx, h).len(), 1);
}

#[gpui::test]
fn the_main_pane_is_never_closed(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let _shell = shell_pane(cx, h);
    let main = main_id(cx, h);
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_close(&at, &main, window, cx)
    });
    assert_eq!(layout(cx, h).len(), 2, "refused");
    let toast = read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text));
    assert_eq!(toast.as_deref(), Some("The project view stays; zoom a pane to hide it"));
    // With the main pane focused, ⌘W is the window's.
    update(cx, h, |w, window, cx| {
        w.focus_main_pane();
        assert!(!w.close_focused_pane(window, cx), "⌘W keeps its window meaning");
    });
}

#[gpui::test]
fn a_session_is_shown_in_one_pane_at_most(cx: &mut TestAppContext) {
    let (_f, h, _) = setup(cx);
    let shell = shell_pane(cx, h);
    chord(cx, h, PaneCommand::SplitDown);
    let other = focused(cx, h);
    // Something claims `other`'s session for the shell's pane already.
    update(cx, h, |w, _, _| {
        let at = w.pane_home().unwrap();
        let set = w.panes.get_mut(&at).unwrap();
        let name = set.session_name(&other);
        set.shown.show(&name, &shell);
    });
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    assert_eq!(focused(cx, h), shell, "the pane that has it takes focus");
    assert!(matches!(layout(cx, h).pane(&other), Some(PaneContent::Choosing { .. })), "the other keeps what it had");
}

// ----- the bell -------------------------------------------------------------------------------

#[gpui::test]
fn an_unfocused_pane_flashes_for_its_bell(cx: &mut TestAppContext) {
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    chord(cx, h, PaneCommand::FocusPrevious);
    assert_ne!(focused(cx, h), shell);
    // The session reports the bell on its own (the emulator's, server side).
    state.stream(&shell).unbounded_send(SessionEvent::Bell).unwrap();
    cx.run_until_parked();
    // However long the machine takes to get here: only the executor's clock
    // ends the flash.
    std::thread::sleep(BELL_FLASH + Duration::from_millis(50));
    assert!(bounds_in(cx, h, "pane-bell").is_some(), "its edge flashes");
    let moment = Duration::from_millis(1);
    cx.executor().advance_clock(BELL_FLASH - moment);
    assert!(bounds_in(cx, h, "pane-bell").is_some(), "for all of the flash");
    // Not drawn by hand (`bounds_in` draws): the flash's own timer has to
    // repaint the window.
    cx.executor().advance_clock(moment);
    cx.run_until_parked();
    assert!(vcx(cx, h).debug_bounds("pane-bell").is_none(), "then it's over");
}

// ----- keeping them (sp-desktop-restore; catalog rows 5 to 8, 24, 33, 34) -------------------------

/// A folder of the test's own for the layouts, gone with it.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Scratch {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("shelbi-pane-tests-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// [`setup`], its layouts kept in a folder of the test's own.
fn setup_kept(cx: &mut TestAppContext) -> (Fixture, WindowHandle<ShelbiWindow>, Arc<State>, Scratch) {
    let scratch = Scratch::new();
    let f = fixture(cx);
    let state = Arc::new(State::default());
    *state.layouts.lock().unwrap() = Some(scratch.0.clone());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(FakePanes(state.clone())))));
    let h = open(cx, &f, "alpha", 0);
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    (f, h, state, scratch)
}

/// Where alpha's layout is kept.
fn alpha_layout(scratch: &Scratch) -> PathBuf {
    scratch.0.join("local").join("alpha").join("panes.json")
}

/// Quit with `h` open and launch again: its layouts are written (as ⌘Q
/// does), it closes, and a new window opens on alpha, its panes looked for
/// and settled.
fn relaunch(cx: &mut TestAppContext, f: &Fixture, h: WindowHandle<ShelbiWindow>) -> WindowHandle<ShelbiWindow> {
    update(cx, h, |w, window, cx| {
        w.flush_pane_saves(cx);
        window.remove_window();
    });
    let h = open(cx, f, "alpha", 0);
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    draw(cx, h);
    h
}

/// The shown set's pane `id`'s card, if it has one.
fn card(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) -> Option<crate::panes::set::Ended> {
    read(cx, h, |w, _| w.shown_panes().and_then(|s| s.sessions.get(id)).and_then(|s| s.ended.clone()))
}

/// How a pane's last session ended: with `code`, or by a quit.
fn gone(code: Option<i32>, kill: Option<&str>) -> Result<Found, String> {
    let exit = serde_json::json!({ "code": code, "exited_at": "2026-12-12T10:00:00Z" });
    Ok(Found::Gone(shelbi_app::session::PaneEnded {
        exit: code.map(|_| serde_json::from_value(exit).unwrap()),
        last_lines: vec!["$ make".into(), "error: it broke".into()],
        kill_reason: kill.map(str::to_string),
        pane: None,
        found: true,
    }))
}

fn click_on(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: String) {
    let at = bounds_in(cx, h, leak(selector.clone())).unwrap_or_else(|| panic!("{selector} drawn")).center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
}

#[gpui::test]
fn a_restored_layout_reattaches_every_live_pane(cx: &mut TestAppContext) {
    let (f, h, state, scratch) = setup_kept(cx);
    let shell = shell_pane(cx, h);
    let editor = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Editor);
    let before = layout(cx, h);
    let h = relaunch(cx, &f, h);
    assert!(alpha_layout(&scratch).exists(), "the desktop section of panes.json");

    let after = layout(cx, h);
    assert_eq!(after.save(), before.save(), "the same layout, focus and all");
    for id in [&shell, &editor] {
        assert_eq!(state.spawned(id), [true, false], "attached only: nothing started over it");
        assert_eq!(state.connects(id), 2);
        assert!(card(cx, h, id).is_none());
    }
    assert!(drawn(cx, h, "pane-main".into()), "the main pane shows the project as before");
    assert_eq!(focused(cx, h), editor);
    assert!(state.ended().is_empty(), "quitting ended nothing");
}

#[gpui::test]
fn an_unsplit_tab_reads_its_layout_once_and_stays_one_pane(cx: &mut TestAppContext) {
    let (f, h, state, scratch) = setup_kept(cx);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()));
    // A split closed again writes one pane: the next launch has no set.
    let shell = shell_pane(cx, h);
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    assert!(alpha_layout(&scratch).exists());
    age(cx, h, &shell);
    state.exit(&shell, Some(0), None);
    cx.run_until_parked();
    let h = relaunch(cx, &f, h);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "no set for one pane");
    assert!(bounds_in(cx, h, "panes").is_none());
}

#[gpui::test]
fn a_pane_whose_session_is_gone_offers_relaunch(cx: &mut TestAppContext) {
    let (f, h, state, _scratch) = setup_kept(cx);
    let shell = shell_pane(cx, h);
    let wedged = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    state.finds(&shell, gone(Some(1), None));
    state.finds(&wedged, Err("its session directory can't be read".into()));
    let h = relaunch(cx, &f, h);

    // Gone: its card says how it ended, nothing attached or started.
    let ended = card(cx, h, &shell).expect("its card");
    assert_eq!(ended.how, "exited with status 1");
    assert_eq!(ended.lines, ["$ make", "error: it broke"]);
    assert!(!ended.cant_attach && !ended.by_quit);
    assert!(drawn(cx, h, format!("pane-ended-{shell}")));
    assert_eq!((state.spawned(&shell), state.connects(&shell)), (vec![true, false], 1));

    // A look that failed: can't attach, with Try Again.
    let wedged_card = card(cx, h, &wedged).expect("its card");
    assert!(wedged_card.cant_attach);
    assert!(drawn(cx, h, format!("pane-cant-attach-{wedged}")));
    assert!(drawn(cx, h, format!("pane-try-again-{wedged}")));
    // Try Again attaches only (a restored pane never starts its session).
    click_on(cx, h, format!("pane-try-again-{wedged}"));
    assert_eq!(state.spawned(&wedged), [true, false, false]);
    assert!(card(cx, h, &wedged).is_none());

    // Relaunch: a fresh session under the same name.
    // (an unfocused pane's card takes the click: it has no program to
    // keep it from).
    assert_ne!(focused(cx, h), shell);
    click_on(cx, h, format!("pane-relaunch-{shell}"));
    assert_eq!(state.spawned(&shell), [true, false, true]);
    assert_eq!(state.connects(&shell), 2);
    assert!(card(cx, h, &shell).is_none());
    assert!(!drawn(cx, h, format!("pane-ended-{shell}")));
}

#[gpui::test]
fn a_pane_that_wont_take_the_attach_says_it_cant(cx: &mut TestAppContext) {
    let (f, h, state, _scratch) = setup_kept(cx);
    let shell = shell_pane(cx, h);
    state.refuse.lock().unwrap().insert(shell.clone());
    let h = relaunch(cx, &f, h);
    let ended = card(cx, h, &shell).expect("its card");
    assert!(ended.cant_attach, "running, but it refused");
    assert!(ended.how.contains("refused"), "says why: {}", ended.how);
    state.refuse.lock().unwrap().clear();
    click_on(cx, h, format!("pane-try-again-{shell}"));
    assert!(card(cx, h, &shell).is_none());
    assert_eq!(state.spawned(&shell).last(), Some(&false));
}

#[gpui::test]
fn reopening_after_quit_project_offers_relaunch_all(cx: &mut TestAppContext) {
    let (f, h, state, _scratch) = setup_kept(cx);
    let a = shell_pane(cx, h);
    let b = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Editor);
    state.finds(&a, gone(None, Some("quit")));
    state.finds(&b, gone(None, Some("quit")));
    let h = relaunch(cx, &f, h);
    for id in [&a, &b] {
        let ended = card(cx, h, id).expect("its card");
        assert!(ended.by_quit);
        assert_eq!(ended.how, "ended when the project was quit");
    }
    assert!(drawn(cx, h, "pane-relaunch-all-band".into()), "two or more ended by the quit");
    click_on(cx, h, "pane-relaunch-all".into());
    for id in [&a, &b] {
        assert_eq!(state.spawned(id), [true, false, true], "each under its own name");
        assert!(card(cx, h, id).is_none());
    }
    assert!(!drawn(cx, h, "pane-relaunch-all-band".into()));
}

#[gpui::test]
fn one_pane_ended_by_a_quit_has_no_band(cx: &mut TestAppContext) {
    let (f, h, state, _scratch) = setup_kept(cx);
    let a = shell_pane(cx, h);
    state.finds(&a, gone(None, Some("quit")));
    let h = relaunch(cx, &f, h);
    assert!(card(cx, h, &a).is_some_and(|c| c.by_quit));
    assert!(!drawn(cx, h, "pane-relaunch-all-band".into()));
}

#[gpui::test]
fn a_pane_that_exited_while_hidden_closes_or_says_so(cx: &mut TestAppContext) {
    let (f, h, state, _scratch) = setup_kept(cx);
    let shell = shell_pane(cx, h);
    let editor = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Editor);
    // Both exited cleanly while the app was closed.
    state.finds(&shell, gone(Some(0), None));
    state.finds(&editor, gone(Some(0), None));
    let h = relaunch(cx, &f, h);
    let l = layout(cx, h);
    assert!(l.pane(&shell).is_none(), "the shell's clean exit closed its pane");
    assert_eq!(l.len(), 2);
    let ended = card(cx, h, &editor).expect("an editor never vanishes unseen");
    assert_eq!(ended.how, "exited with status 0");

    // Behind another tab: the attach on the way back finds it gone.
    let other = split_with(cx, h, PaneCommand::SplitRight, LaunchKind::Shell);
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    draw(cx, h);
    state.refuse.lock().unwrap().insert(other.clone());
    state.finds(&other, gone(Some(0), None));
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    draw(cx, h);
    cx.run_until_parked();
    draw(cx, h);
    assert!(layout(cx, h).pane(&other).is_none(), "closed, not a can't-attach card");
}

#[gpui::test]
fn a_corrupt_layout_file_falls_back_to_one_pane(cx: &mut TestAppContext) {
    let scratch = Scratch::new();
    let path = alpha_layout(&scratch);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "{ not a layout").unwrap();
    let f = fixture(cx);
    let state = Arc::new(State::default());
    *state.layouts.lock().unwrap() = Some(scratch.0.clone());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(FakePanes(state.clone())))));
    let h = open(cx, &f, "alpha", 0);
    draw(cx, h);
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "one pane: the main view");
    assert!(bounds_in(cx, h, "panes").is_none());
    assert!(path.with_file_name("panes.json.bad").exists(), "the bad file is kept aside");
    assert!(state.linked().is_empty());
    // A split still works, and saves over it.
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    shell_pane(cx, h);
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    let saved = shelbi_app::panes::store::load(&path, shelbi_app::panes::store::Client::Desktop);
    assert!(saved.problem.is_none());
    assert_eq!(saved.pages[&Page::Machines].len(), 2);
}

#[gpui::test]
fn a_newer_shelbis_layout_file_is_left_alone_and_the_user_is_told(cx: &mut TestAppContext) {
    let scratch = Scratch::new();
    let path = alpha_layout(&scratch);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let newer = r#"{"version":9,"desktop":{}}"#;
    std::fs::write(&path, newer).unwrap();
    let f = fixture(cx);
    let state = Arc::new(State::default());
    *state.layouts.lock().unwrap() = Some(scratch.0.clone());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(FakePanes(state.clone())))));
    let h = open(cx, &f, "alpha", 0);
    draw(cx, h);
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "one pane: the main view");
    let toast = read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text.to_string()));
    assert_eq!(toast.as_deref(), Some(shelbi_app::panes::store::NEWER_NOTICE));
    // A split works, and isn't written over it.
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    shell_pane(cx, h);
    update(cx, h, |w, _, cx| w.flush_pane_saves(cx));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    assert!(!path.with_file_name("panes.json.bad").exists());
}

#[gpui::test]
fn a_torn_off_tab_keeps_its_panes(cx: &mut TestAppContext) {
    let scratch = Scratch::new();
    let f = super::window_tests::tearoff_fixture(cx, &["alpha", "beta"]);
    let state = Arc::new(State::default());
    *state.layouts.lock().unwrap() = Some(scratch.0.clone());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(FakePanes(state.clone())))));
    let h = super::window_tests::open_at(cx, &f, "alpha", 0, super::window_tests::frame(0.0, 0.0), &["alpha", "beta"]);
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    let shell = shell_pane(cx, h);
    let before = layout(cx, h).save();
    let from = h.window_id();
    cx.update(|cx| tab_tearoff_host::move_tab_to("alpha".into(), from, None, cx));
    cx.run_until_parked();
    let torn = cx.update(|cx| cx.global::<Shell>().windows.last().unwrap().handle);
    assert_ne!(torn.window_id(), from);
    draw(cx, torn);
    draw(cx, torn);
    assert!(read(cx, h, |w, _| !has_panes(w, "alpha")), "the source let its set go");
    assert_eq!(read(cx, torn, |w, _| w.shown_id()), "alpha");
    assert_eq!(layout(cx, torn).save(), before, "its layout came along");
    assert_eq!(state.spawned(&shell), [true, false], "reattached, never started again");
    assert_eq!(state.connects(&shell), 2);
    assert!(state.ended().is_empty(), "its session kept running through the move");
}

// ----- remote tabs (catalog rows 30, 31) ---------------------------------------------------------

/// Step the clock and let the relay's threads answer until `done` holds.
fn settle(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..1000 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// A window on alpha that opened `far`'s project in a tab, shown, at
/// 1600 × 1000. A remote tab's panes ride its link, so the pane fakes only
/// keep its layout (in `scratch`).
fn far_window(
    cx: &mut TestAppContext,
    f: &Fixture,
    far: &crate::remote_fixture::FarHost,
    scratch: &Scratch,
) -> WindowHandle<ShelbiWindow> {
    let state = Arc::new(State::default());
    *state.layouts.lock().unwrap() = Some(scratch.0.clone());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(FakePanes(state)))));
    super::remote_tests::reach(cx, far);
    let h = open(cx, f, "alpha", 0);
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    draw(cx, h);
    super::machine_tests::open_far_in(cx, far, h);
    assert!(read(cx, h, |w, _| w.shows_key(&super::machine_tests::far_key()) && w.is_remote()));
    h
}

fn pane_phase(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) -> Option<crate::views::session_view::SessionPhase> {
    read(cx, h, |w, cx| w.shown_panes().and_then(|s| s.sessions.get(id)).map(|s| s.view.read(cx).phase()))
}

/// Pane `id`'s terminal is under its header, with the rows that fit there.
#[track_caller]
fn lines_up(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &PaneId) {
    use crate::panes::{header::HEADER_H, SPLIT_INSET_X, SPLIT_INSET_Y};
    draw(cx, h);
    let area = bounds_in(cx, h, leak(format!("pane-{id}"))).unwrap();
    let pane = read(cx, h, |w, cx| w.shown_panes().unwrap().sessions[id].view.read(cx).pane().unwrap().clone());
    let (grid, viewer, line, _) = pane.read_with(cx, |p, _| p.last_frame()).expect("it is drawn");
    assert_eq!(grid.top(), area.top() + px(HEADER_H + SPLIT_INSET_Y));
    assert_eq!(grid.left(), area.left() + px(SPLIT_INSET_X));
    assert!((grid.bottom() - (area.bottom() - px(SPLIT_INSET_Y))).abs() < px(0.5), "{grid:?} in {area:?}");
    assert_eq!(viewer.rows, (grid.size.height / line).floor() as u16);
    let told = read(cx, h, |w, _| w.shown_panes().unwrap().grid_of(id));
    assert_eq!(told.rows, viewer.rows, "what its session starts at");
}

#[gpui::test]
fn remote_panes_reconnect_with_their_machine(cx: &mut TestAppContext) {
    use crate::views::session_view::SessionPhase;
    let f = fixture(cx);
    // The far panes are real sessions: their threads wake the window's tasks.
    cx.executor().allow_parking();
    let far = crate::remote_fixture::FarHost::new("sp-rp");
    let scratch = Scratch::new();
    let h = far_window(cx, &f, &far, &scratch);

    // A split asks the far side for its menu; a Shell starts there.
    vcx(cx, h).simulate_keystrokes(&pane_spec(PaneCommand::SplitRight));
    settle(cx, "the far menu", |cx| {
        draw(cx, h);
        menu_open(cx, h)
    });
    let shell = focused(cx, h);
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    settle(cx, "the far shell", |cx| pane_phase(cx, h, &shell) == Some(SessionPhase::Live));
    lines_up(cx, h, &shell);
    let name = format!("{}/pane/{shell}", crate::remote_fixture::PROJECT);
    let far_panes = far.panes.clone().unwrap();
    assert_eq!(far_panes.names(), std::slice::from_ref(&name), "spawned there, under the far project's name");
    // What the dialog for Tailscale SSH says is open there.
    let host = read(cx, h, |w, _| w.machine.host().unwrap().to_string());
    assert_eq!(cx.update(|cx| (shells_on(&host, cx), shells_on("elsewhere", cx))), (1, 0));

    // The link drops: the pane waits for its machine, and reattaches.
    far.cut_link();
    settle(cx, "the drop", |cx| pane_phase(cx, h, &shell) != Some(SessionPhase::Live));
    far.restore_link();
    settle(cx, "the reconnect", |cx| pane_phase(cx, h, &shell) == Some(SessionPhase::Live));
    assert_eq!(far_panes.names(), std::slice::from_ref(&name), "the same session: never started again");
    assert!(card(cx, h, &shell).is_none());

    // Dragged to the main pane's left by its header: the same session goes on.
    let bar = bounds_in(cx, h, leak(format!("pane-header-pane-{shell}"))).unwrap().center();
    let main = bounds_in(cx, h, "pane-main").unwrap();
    let left = point(main.left() + px(20.0), main.center().y);
    vcx(cx, h).simulate_mouse_down(bar, MouseButton::Left, Modifiers::none());
    vcx(cx, h).simulate_mouse_move(left, MouseButton::Left, Modifiers::none());
    draw(cx, h);
    release_at(cx, h, left);
    draw(cx, h);
    let moved = layout(cx, h);
    assert_eq!(moved.leaves(), [shell.clone(), main_id(cx, h)]);
    assert_eq!(pane_phase(cx, h, &shell), Some(SessionPhase::Live));

    // Quit and launch: the tab's layout comes back, the pane attached.
    update(cx, h, |w, window, cx| {
        w.flush_pane_saves(cx);
        window.remove_window();
    });
    let h = super::machine_tests::restored_on(cx, &f, &super::machine_tests::far_key(), 1);
    vcx(cx, h).simulate_resize(size(px(1600.0), px(1000.0)));
    settle(cx, "the restored far pane", |cx| {
        draw(cx, h);
        pane_phase(cx, h, &shell) == Some(SessionPhase::Live)
    });
    assert_eq!(layout(cx, h).save(), moved.save(), "where it was put");
    assert!(scratch.0.join("devbox").join("far").join("panes.json").exists(), "kept for the host's project");
    assert_eq!(far_panes.names(), [name], "reattached, never started again");
}

/// Disconnect lets the machine's link go, and the next connect has another:
/// a project tab's panes let go too, and come back attached over the new one.
#[gpui::test]
fn a_disconnected_machines_panes_come_back_over_the_next_connection(cx: &mut TestAppContext) {
    use crate::views::session_view::SessionPhase;
    let f = fixture(cx);
    cx.executor().allow_parking();
    let far = crate::remote_fixture::FarHost::new("spd");
    let scratch = Scratch::new();
    let h = far_window(cx, &f, &far, &scratch);
    vcx(cx, h).simulate_keystrokes(&pane_spec(PaneCommand::SplitRight));
    settle(cx, "the far menu", |cx| {
        draw(cx, h);
        menu_open(cx, h)
    });
    let shell = focused(cx, h);
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    settle(cx, "the far shell", |cx| pane_phase(cx, h, &shell) == Some(SessionPhase::Live));
    let names = far.panes.clone().unwrap().names();

    let machines = super::machine_tests::machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(crate::remote_fixture::HOST, cx)));
    cx.run_until_parked();
    assert!(read(cx, h, |w, _| w.machine.is_local()));
    assert!(
        read(cx, h, |w, _| !has_panes(w, super::machine_tests::FAR)),
        "nothing here holds on to the old link"
    );
    let devbox = shelbi_app::launch::machines::MachineId::Host(crate::remote_fixture::HOST.into());
    update(cx, h, |w, window, cx| w.switch_machine(devbox, window, cx));
    settle(cx, "the pane, attached again", |cx| {
        draw(cx, h);
        pane_phase(cx, h, &shell) == Some(SessionPhase::Live)
    });
    assert_eq!(layout(cx, h).len(), 2);
    assert_eq!(far.panes.as_ref().unwrap().names(), names, "the same session");
}

#[gpui::test]
fn a_far_shelbi_without_panes_refuses_the_split(cx: &mut TestAppContext) {
    let f = fixture(cx);
    let far = crate::remote_fixture::FarHost::older("sp-old");
    let scratch = Scratch::new();
    let h = far_window(cx, &f, &far, &scratch);
    vcx(cx, h).simulate_keystrokes(&pane_spec(PaneCommand::SplitRight));
    settle(cx, "the refusal", |cx| read(cx, h, |w, cx| w.toast_showing(cx).is_some()));
    let toast = read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text)).unwrap();
    assert_eq!(toast, "Couldn't split: Shelbi on devbox is older and can't open panes");
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "the tab stays one pane");
    assert!(!menu_open(cx, h));
}

#[gpui::test]
fn a_machine_switch_parks_the_panes_and_brings_them_back(cx: &mut TestAppContext) {
    let (_f, h, state, _scratch) = setup_kept(cx);
    let shell = shell_pane(cx, h);
    let far = crate::remote_fixture::FarHost::new("sp-ms");
    super::remote_tests::reach(cx, &far);
    super::machine_tests::open_far_in(cx, &far, h);
    assert!(read(cx, h, |w, _| w.is_remote()), "the window is on devbox");
    assert!(read(cx, h, |w, _| has_panes(w, "alpha")), "alpha's panes wait with this Mac's tabs");
    assert!(state.ended().is_empty());
    update(cx, h, |w, window, cx| w.switch_machine(shelbi_app::launch::machines::MachineId::Local, window, cx));
    draw(cx, h);
    draw(cx, h);
    assert_eq!(shown(cx, h), "alpha");
    assert_eq!(layout(cx, h).len(), 2);
    assert_eq!(state.connects(&shell), 2, "attached again on the way back");
    assert_eq!(state.spawned(&shell), [true], "the same link: nothing started");
    assert!(state.ended().is_empty());
}

// ----- ⌘⌘ over a focused terminal (`double-tap-cmd`) -----------------------------

/// ⌘ tapped twice with a terminal focused opens the machine switcher's menu,
/// sends its program nothing, and tapped twice again gives it the keys back.
/// On Linux and Windows Super does nothing.
#[gpui::test]
fn a_double_tap_of_command_over_a_terminal_sends_it_nothing(cx: &mut TestAppContext) {
    super::places::hold_tap_clock(cx);
    let (_f, h, state) = setup(cx);
    let shell = shell_pane(cx, h);
    let registry = super::machine_tests::machines(cx);
    let host = crate::remote_fixture::HOST;
    cx.update(|cx| registry.update(cx, |r, cx| r.stage(host, shelbi_app::launch::machines::Dot::Green, cx)));
    update(cx, h, |w, _, _| w.tap = None);
    draw(cx, h);
    assert!(pane_has_keys(cx, h, &shell));
    let sent = inputs(&state);
    let double = |cx: &mut TestAppContext| {
        for held in [Modifiers::command(), Modifiers::none(), Modifiers::command(), Modifiers::none()] {
            vcx(cx, h).simulate_modifiers_change(held);
        }
        cx.run_until_parked();
        draw(cx, h);
    };
    let switcher_open = |cx: &mut TestAppContext| read(cx, h, |w, _| w.switcher.is_open());

    double(cx);
    assert_eq!(switcher_open(cx), crate::keys::MAC);
    assert_eq!(pane_has_keys(cx, h, &shell), !crate::keys::MAC, "the menu has the keys");
    double(cx);
    assert!(!switcher_open(cx));
    assert!(pane_has_keys(cx, h, &shell), "the terminal has them back");
    assert_eq!(inputs(&state), sent, "nothing reached its program");
    // And it still types.
    keys(cx, h, "x");
    assert_eq!(inputs(&state), sent + 1);
}
