//! Connect to Remote Session (`launch-desktop`, Figma "Connect to Remote
//! Session · Host" 2539:10950): one dialog wherever it starts. The launch
//! window's Connect to remote, Shelbi ▸ Connect to Remote Session… and the
//! palette all open it over the window they were asked from, on the scrim.
//!
//! One press of Connect goes from a host to its open projects.
//! [`ConnectFlow`] (shared with the TUI) decides what each button does; this
//! view paints it, takes the keys, keeps the host field in step with it, and
//! runs its calls on the background executor:
//!
//! 1. the host's listing, through the [`LaunchServices`] connector;
//! 2. the connection, through the app's machine registry, which holds the
//!    machine from then on.
//!
//! It stays up until both are done, so whatever goes wrong shows in it, and
//! Cancel stops either. Closing it any other way does too
//! ([`machine_registry::give_up`]). The connected machine is remembered in the
//! recent remote sessions and handed to the window under the dialog
//! ([`ConnectEvent::Closed`]).
//!
//! - **Host**: "Connect to remote", the line under it, the SSH host Textbox
//!   and its note, then Cancel and Connect (Primary), the disabled
//!   "Connecting…" with a spinner while it works. The host can't be edited
//!   meanwhile. An error shows under the field, which edits clear, and what
//!   would fix it is the primary button: Install Shelbi, Update Shelbi, Start
//!   Shelbi, or Open Link for a sign-in Tailscale wants approved. Once that's
//!   done it goes on connecting by itself.
//! - **Setup** (`tn-setup-ui`): Install Shelbi or Update Shelbi shows the
//!   checklist ([`super::host_setup`]) and its buttons. Nothing is installed
//!   without the press.
//! - **Choose session** (2539:10951): only for a host that can't have the full
//!   window here (another version of Shelbi, say) and has several projects.
//!   Its terminal view opens one project, so the dialog says why and lists them
//!   as cards (the launch window's, [`super::launch::card`]), each with its own
//!   Connect.
//! - **Tailnet** (`tn-picker-desktop`): with machines on the user's tailnet,
//!   the host field has a Tailnet button whose menu fills it in
//!   ([`TailnetMenu`]). Without any, there's nothing about it.
//!
//! Keys, ahead of the host field: Return is the screen's primary action, Esc
//! cancels (a running setup first, then back to the host), ↑ / ↓ move
//! through the sessions, and Tab goes between the host field and the Tailnet
//! button. An open menu has them first. The pointer over a session selects it.

use std::time::Duration;

use futures::channel::oneshot;
use gpui::{
    div, prelude::*, px, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, Role, Stateful,
    Subscription, Task, Window,
};
use gpui_kit::component::input::{InputEvent, InputState};
use shelbi_app::launch::connect::{ConnectFlow, Next, Opens, Stage};
use shelbi_app::launch::remote as copy;
use shelbi_app::launch::setup::{HostSetup, Phase, SetupFlow, SetupPress};
use shelbi_app::launch::tailnet_picker::PickerKey;
use shelbi_app::launch::{self, LaunchError, RemoteError, RemoteListing, RemoteSession, TailnetPeer};
use shelbi_state::keymap::{Key as Code, KeyChord, Mods};

use super::host_setup;
use super::launch::card;
use super::remote_session::{Decided, Reached, RemotePick};
use super::tailnet_menu::{TailnetEvent, TailnetMenu};
use super::workflow_editor::dialog_text_field_with;
use crate::assets::{heroicon, icons};
use crate::elements::spinner;
use crate::keys::chord_from_keystroke;
use crate::machine_registry;
use crate::platform::launch::{services, tailnet_peers, LaunchServices};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The panel's width (the frames').
pub const DIALOG_W: f32 = 580.0;
/// Each screen's height when its content fits (the frames'): the actions sit
/// at the bottom, past the flexible space.
const HOST_H: f32 = 340.0;
const CHOOSE_H: f32 = 456.0;
/// The panel's inset, its corners, and the room between its parts.
const PADDING: f32 = 32.0;
const RADIUS: f32 = 26.0;
const GAP: f32 = 24.0;
/// The heading's size (Desktop/Heading in these frames: 18 / 28 semibold).
const TITLE_SIZE: f32 = 18.0;
/// How many sessions show before the list scrolls.
const VISIBLE_ROWS: f32 = 5.0;

/// How often to look whether a sign-in was approved, and how many times before
/// leaving it to the button. A look doesn't dial while the first `ssh` waits.
const APPROVAL_LOOK: Duration = Duration::from_secs(3);
const APPROVAL_LOOKS: usize = 200;

/// What the dialog tells the window it is over.
#[derive(Clone)]
pub enum ConnectEvent {
    /// Close it: cancelled, or connected (and remembered), for the window to
    /// open.
    Closed(Option<RemotePick>),
}

/// The open dialog.
pub struct ConnectDialog {
    flow: ConnectFlow,
    focus: FocusHandle,
    host_input: Entity<InputState>,
    services: LaunchServices,
    /// The setup the checklist shows, and the task that follows it.
    setup: Option<(HostSetup, Task<()>)>,
    /// The host the machine registry is connecting for this dialog, which it
    /// didn't hold before.
    connecting: Option<String>,
    /// Looks whether a sign-in was approved ([`ConnectFlow::approval`]).
    approval: Option<Task<()>>,
    tailnet: Entity<TailnetMenu>,
    /// The Tailnet button has the keyboard, not the host field.
    on_tailnet: bool,
    _subscriptions: Vec<Subscription>,
}

impl ConnectDialog {
    /// The Host screen, run through the app's [`LaunchServices`].
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let services = services(cx);
        let focus = cx.focus_handle();
        let host_input = cx.new(|cx| InputState::new(window, cx));
        let tailnet = cx.new(|cx| TailnetMenu::new(tailnet_peers(cx), cx));
        let this_window = window.window_handle();
        let me = cx.weak_entity();
        let subscriptions = vec![
            // Ahead of the host field's own bindings: Return and Esc are the
            // dialog's everywhere in it.
            cx.intercept_keystrokes(move |event, window, cx| {
                if window.window_handle() != this_window {
                    return;
                }
                let Some(chord) = chord_from_keystroke(&event.keystroke) else {
                    return;
                };
                if me.update(cx, |this, cx| this.key(chord, window, cx)).unwrap_or(false) {
                    cx.stop_propagation();
                }
            }),
            cx.subscribe_in(&host_input, window, |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    if this.flow.busy().is_none() {
                        this.set_host(&text);
                    } else if text != this.flow.host() {
                        // It names the host being connected to.
                        let host = this.flow.host().to_string();
                        input.update(cx, |s, cx| s.set_value(host, window, cx));
                    }
                    cx.notify();
                }
                InputEvent::Focus => {
                    this.on_tailnet = false;
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe_in(&tailnet, window, |this, menu, window, cx| {
                if this.on_tailnet && !menu.read(cx).picker().is_offered() {
                    this.on_tailnet = false;
                    this.sync_focus(window, cx);
                }
                cx.notify();
            }),
            cx.subscribe_in(&tailnet, window, |this, _, event: &TailnetEvent, window, cx| {
                if let TailnetEvent::Picked(peer) = event {
                    this.pick_peer(peer, window, cx);
                }
                this.close_menu_if_busy(cx);
                this.on_tailnet = false;
                this.sync_focus(window, cx);
                cx.notify();
            }),
            // Gone with the window's project: as if it was cancelled.
            cx.on_release(|this, cx| this.give_up(cx)),
        ];
        let mut dialog = ConnectDialog {
            flow: ConnectFlow::new(Opens::Machine),
            focus,
            host_input,
            services,
            setup: None,
            connecting: None,
            approval: None,
            tailnet,
            on_tailnet: false,
            _subscriptions: subscriptions,
        };
        dialog.sync_focus(window, cx);
        dialog
    }

    /// The Host screen with `host` in the field and `error` under it: a
    /// machine screen's Change Host… (the address that failed, and why), or a
    /// recent session that wouldn't connect, so the user can fix the address or
    /// type another, or install what it needs. Editing it clears the line.
    pub fn with_host(host: &str, error: Option<&RemoteError>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut dialog = ConnectDialog::new(window, cx);
        dialog.host_input.update(cx, |s, cx| s.set_value(host.to_string(), window, cx));
        let flow = ConnectFlow::new(Opens::Machine);
        dialog.flow = match error {
            Some(error) => flow.with_failure(host, error),
            None => flow.with_host(host),
        };
        dialog.watch_approval(window, cx);
        dialog
    }

    /// The host is `text` now: what was said about the last one goes.
    fn set_host(&mut self, text: &str) {
        self.flow.set_host(text);
        if self.flow.approval().is_none() {
            self.approval = None;
        }
    }

    #[cfg(test)]
    pub fn flow(&self) -> &ConnectFlow {
        &self.flow
    }

    /// What the host field shows (tests).
    #[cfg(test)]
    pub fn host_text(&self, cx: &App) -> String {
        self.host_input.read(cx).value().to_string()
    }

    /// Fill the host field from a picked machine. Nothing is searched until
    /// the user asks.
    fn pick_peer(&mut self, peer: &TailnetPeer, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.busy().is_some() {
            return;
        }
        self.host_input.update(cx, |s, cx| s.set_value(peer.host.clone(), window, cx));
        self.set_host(&peer.host);
        self.on_tailnet = false;
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// While it connects, the host stays what it is.
    fn close_menu_if_busy(&mut self, cx: &mut Context<Self>) {
        if self.flow.busy().is_some() && self.tailnet.read(cx).picker().is_open() {
            self.tailnet.update(cx, |menu, cx| menu.toggle(cx));
        }
    }

    /// Whether the host field has the Tailnet button now.
    fn offers_tailnet(&self, cx: &App) -> bool {
        self.flow.stage() == Stage::Host && self.tailnet.read(cx).picker().is_offered()
    }

    /// Put `host` in the field (tests, `--visual-figma`).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn type_host(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.host_input.update(cx, |s, cx| s.set_value(host.to_string(), window, cx));
        self.set_host(host);
        cx.notify();
    }

    /// Hold Connect busy without connecting (`--visual-figma`'s
    /// progress frame).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_connecting(&mut self, cx: &mut Context<Self>) {
        let _ = self.flow.find();
        cx.notify();
    }

    /// Drop the connection being made: nothing opens later.
    fn give_up(&mut self, cx: &mut App) {
        if let Some(host) = self.connecting.take() {
            cx.defer(move |cx| machine_registry::give_up(&host, cx));
        }
    }

    /// Close without connecting (Cancel, Esc, the window's ⌘W), dropping
    /// whatever runs. A setup is stopped.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.give_up(cx);
        if let Some((setup, _)) = self.setup.take() {
            setup.cancel();
        }
        cx.emit(ConnectEvent::Closed(None));
    }

    /// A key the dialog takes. `false` lets it through to the host field.
    pub(crate) fn key(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.offers_tailnet(cx) && self.flow.busy().is_none() {
            if let Some(key) = self.tailnet.update(cx, |menu, cx| menu.key(chord, cx)) {
                if let PickerKey::Picked(peer) = key {
                    self.pick_peer(&peer, window, cx);
                }
                return true;
            }
            match chord.code {
                Code::Tab | Code::BackTab if chord.mods == Mods::NONE || chord.mods == Mods::SHIFT => {
                    self.on_tailnet = !self.on_tailnet;
                    self.sync_focus(window, cx);
                    cx.notify();
                    return true;
                }
                Code::Enter | Code::Char(' ') | Code::Down if self.on_tailnet && chord.mods == Mods::NONE => {
                    self.tailnet.update(cx, |menu, cx| menu.toggle(cx));
                    return true;
                }
                _ => {}
            }
        }
        if chord.mods != Mods::NONE {
            return false;
        }
        let choose = self.flow.stage() == Stage::Choose;
        match chord.code {
            Code::Enter => self.primary(None, window, cx),
            Code::Esc => self.escape(window, cx),
            Code::Up | Code::Down if choose => {
                if self.flow.busy().is_none() {
                    let at = self.flow.selected();
                    let to = if chord.code == Code::Up { at.saturating_sub(1) } else { at + 1 };
                    self.flow.select(to);
                    cx.notify();
                }
            }
            _ => return false,
        }
        true
    }

    /// The screen's primary action: Connect (to row `row`, else the selected
    /// one), or what would fix the error shown.
    fn primary(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        match self.flow.stage() {
            // Return is the checklist's main button.
            Stage::Setup => {
                let main = self.setup.as_ref().and_then(|(s, _)| s.flow().buttons().pop());
                if let Some(main) = main.filter(|b| b.enabled && b.press != SetupPress::Cancel) {
                    self.press_setup(main.press, cx);
                }
            }
            // A row's own Connect is still that.
            _ if row.is_none() && self.flow.offers_setup().is_some() => self.set_up(window, cx),
            _ if row.is_none() && self.flow.offers_start() => {
                if let Some(host) = self.flow.start() {
                    self.start(host, window, cx);
                }
            }
            _ if row.is_none() && self.flow.approval().is_some() => self.open_approval(window, cx),
            Stage::Host => {
                if let Some(host) = self.flow.find() {
                    self.search(host, window, cx);
                }
            }
            Stage::Choose => {
                if let Some(session) = self.flow.connect(row) {
                    self.connect(session, window, cx);
                }
            }
        }
        self.close_menu_if_busy(cx);
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// Esc: stop a running setup, then back to the host, then close.
    pub(super) fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.setup {
            Some((setup, _)) if setup.flow().running() => setup.cancel(),
            Some(_) => self.change_host(window, cx),
            None => self.dismiss(cx),
        }
        cx.notify();
    }

    /// The primary button (tests).
    #[cfg(test)]
    pub fn press_primary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.primary(None, window, cx);
    }

    /// Install Shelbi or Update Shelbi was pressed: the only way one starts.
    fn set_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((host, kind)) = self.flow.begin_setup() else {
            return;
        };
        let (setup, changed) = host_setup::begin(&host, kind, cx);
        let follow = cx.spawn_in(window, async move |this, cx| loop {
            host_setup::turn(&changed, cx.background_executor()).await;
            let on = this.update_in(cx, |this, window, cx| this.setup_moved(window, cx));
            if !on.unwrap_or(false) {
                return;
            }
        });
        self.setup = Some((setup, follow));
    }

    /// The setup changed, or its clock ran. Once it's done the host is
    /// searched again. Returns whether there's still one to follow.
    fn setup_moved(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((setup, _)) = &self.setup else {
            return false;
        };
        setup.tick(std::time::Instant::now());
        let flow = setup.flow();
        cx.notify();
        if *flow.phase() != Phase::Done {
            return true;
        }
        if let Some((_, follow)) = self.setup.take() {
            // This is that task: it ends by itself.
            follow.detach();
        }
        if let Some(host) = self.flow.setup_done(flow.host()) {
            self.search(host, window, cx);
        }
        self.sync_focus(window, cx);
        false
    }

    /// One of the checklist's buttons.
    fn press_setup(&mut self, press: SetupPress, cx: &mut Context<Self>) {
        if let Some(text) = self.setup.as_ref().and_then(|(s, _)| s.press(press)) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    /// The setup's checklist (tests).
    #[cfg(test)]
    pub fn setup_flow(&self) -> Option<SetupFlow> {
        self.setup.as_ref().map(|(s, _)| s.flow())
    }

    /// Open Link: the page the sign-in is approved on.
    fn open_approval(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, link)) = self.flow.approval() {
            crate::links::open_approval(link, cx);
        }
        // Afresh, for one that was given up on.
        self.approval = None;
        self.watch_approval(window, cx);
    }

    /// While a sign-in waits to be approved, look now and then whether it was,
    /// from here or another device, and go on once it is.
    fn watch_approval(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((host, _)) = self.flow.approval() else {
            self.approval = None;
            return;
        };
        if self.approval.is_some() {
            return;
        }
        let (host, remote) = (host.to_string(), self.services.remote.clone());
        self.approval = Some(cx.spawn_in(window, async move |this, cx| {
            for _ in 0..APPROVAL_LOOKS {
                cx.background_executor().timer(APPROVAL_LOOK).await;
                let (asked, remote) = (host.clone(), remote.clone());
                let answer = cx.background_executor().spawn(async move { remote.listing(&asked) }).await;
                let waits = this.update_in(cx, |this, window, cx| {
                    this.listed(&host, answer, window, cx);
                    let waits = this.flow.approval().is_some();
                    if !waits {
                        this.approval = None;
                    }
                    waits
                });
                if !waits.unwrap_or(false) {
                    return;
                }
            }
        }));
    }

    /// Start Shelbi on `host` off the UI thread, then go on.
    fn start(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        let remote = self.services.remote.clone();
        let work = cx.background_executor().spawn(async move { remote.start_daemon(&host) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = work.await;
            this.update_in(cx, |this, window, cx| {
                let next = this.flow.started(answer);
                this.go_on(next, window, cx);
                this.sync_focus(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Change host: back to the field, its text kept.
    fn change_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.setup.take().is_some() {
            self.flow.leave_setup();
        } else {
            self.flow.change_host();
        }
        self.on_tailnet = false;
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// Whether the primary button can be pressed now.
    fn primary_enabled(&self) -> bool {
        self.flow.busy().is_none()
            && match self.flow.stage() {
                Stage::Host => !self.flow.host().trim().is_empty(),
                Stage::Choose => !self.flow.sessions().is_empty(),
                Stage::Setup => false,
            }
    }

    /// Read `host`'s listing off the UI thread; the answer goes to the flow
    /// (a closed dialog drops it).
    fn search(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        self.approval = None;
        let remote = self.services.remote.clone();
        let searched = host.clone();
        let work = cx.background_executor().spawn(async move { remote.listing(&searched) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = work.await;
            this.update_in(cx, |this, window, cx| {
                this.listed(&host, answer, window, cx);
                this.watch_approval(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// `host`'s listing came: go on to connect, or say what's wrong.
    fn listed(&mut self, host: &str, answer: Result<RemoteListing, RemoteError>, window: &mut Window, cx: &mut Context<Self>) {
        let selected = match &answer {
            Ok(listing) => crate::app::project_to_land_on(host, listing, cx),
            Err(error) => {
                tracing::info!(host, %error, "no listing for the Connect dialog");
                None
            }
        };
        let next = self.flow.listed(host, answer, selected.as_deref());
        self.go_on(next, window, cx);
    }

    /// Make the call the flow is busy with now.
    fn go_on(&mut self, next: Option<Next>, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Some(Next::Find(host)) => self.search(host, window, cx),
            Some(Next::Project(session)) => self.connect(session, window, cx),
            Some(Next::Machine { session, listing }) => self.connect_machine(session, *listing, window, cx),
            None => {}
        }
        self.close_menu_if_busy(cx);
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// Connect to the machine `session` is on through the app's registry, so
    /// the window that opens on it has nothing left to wait for.
    fn connect_machine(&mut self, session: RemoteSession, listing: RemoteListing, window: &mut Window, cx: &mut Context<Self>) {
        let (tell, landed) = oneshot::channel();
        let asked = session.clone();
        let registry = machine_registry::registry(cx);
        self.connecting = registry.read(cx).remote(&session.host).is_none().then(|| session.host.clone());
        registry.update(cx, |r, cx| {
            let done = Box::new(move |reached, _: &mut App| {
                let _ = tell.send(reached);
            });
            r.connect_listed(asked, listing, done, cx);
        });
        let recents = self.services.recents.clone();
        cx.spawn_in(window, async move |this, cx| {
            let reached = landed.await.ok().flatten();
            if matches!(reached, Some(Reached::Native { .. })) && this.upgrade().is_some() {
                let session = session.clone();
                let saved = cx.background_executor().spawn(async move { launch::remember_remote(&session, &recents) });
                saved.await;
            }
            this.update_in(cx, |this, window, cx| this.reached(session, reached, window, cx)).ok();
        })
        .detach();
    }

    /// The registry's connect landed.
    fn reached(&mut self, session: RemoteSession, reached: Option<Reached>, window: &mut Window, cx: &mut Context<Self>) {
        self.connecting = None;
        let next = match reached {
            Some(reached @ Reached::Native { .. }) => {
                self.connected(session, reached.decided(), cx);
                return;
            }
            Some(Reached::NotNative { notice, .. }) => self.flow.open_one(notice),
            // The machine is fine, but its link isn't, and nothing in the
            // dialog would help: its terminal view still opens.
            Some(Reached::Failed { error, notice: Some(notice) }) if leaves_the_terminal(&error) => {
                self.flow.open_one(Some(notice))
            }
            Some(Reached::Failed { error, .. }) => {
                self.flow.connected(Err(LaunchError::Remote(error)));
                None
            }
            // Disconnected meanwhile.
            None => {
                self.flow.called_off();
                None
            }
        };
        self.go_on(next, window, cx);
        self.watch_approval(window, cx);
    }

    /// Connected: the window under the dialog opens it.
    fn connected(&mut self, session: RemoteSession, decided: Decided, cx: &mut Context<Self>) {
        self.flow.connected(Ok(session.clone()));
        cx.emit(ConnectEvent::Closed(Some(RemotePick::Connected { session, decided })));
    }

    /// Connect to `session`, which opens alone in its terminal view
    /// (remembering it), off the UI thread.
    fn connect(&mut self, session: RemoteSession, window: &mut Window, cx: &mut Context<Self>) {
        let LaunchServices { remote, recents } = self.services.clone();
        let work = cx
            .background_executor()
            .spawn(async move { launch::connect_remote(session, remote.as_ref(), &recents) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = work.await;
            this.update_in(cx, |this, window, cx| {
                match answer {
                    Ok(session) => {
                        let notice = this.flow.one_at_a_time().map(str::to_string);
                        this.connected(session, Decided::Terminal { notice }, cx);
                    }
                    Err(error) => {
                        this.flow.connected(Err(error));
                        this.watch_approval(window, cx);
                        this.sync_focus(window, cx);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// The keyboard goes to the host field on the Host screen, else to the
    /// dialog.
    fn sync_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match self.flow.stage() {
            Stage::Host if !self.on_tailnet => self.host_input.read(cx).focus_handle(cx),
            Stage::Host | Stage::Choose | Stage::Setup => self.focus.clone(),
        };
        if !handle.is_focused(window) {
            window.focus(&handle, cx);
        }
    }
}

impl EventEmitter<ConnectEvent> for ConnectDialog {}

/// Whether a machine whose listing came but whose link failed with `error`
/// can still open in its terminal view, which has a way to ask for a password.
fn leaves_the_terminal(error: &RemoteError) -> bool {
    matches!(error, RemoteError::Failed(_) | RemoteError::NoLongerNative { .. } | RemoteError::AuthFailed { asked: false, .. })
}

impl Focusable for ConnectDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// "Connect to remote" and the line under it.
fn heading(intro: String, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .w_full()
        .child(
            div()
                .debug_selector(|| "connect-heading".into())
                .type_style(Type::Heading)
                .text_size(px(TITLE_SIZE))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text_loud)
                .child(copy::DIALOG_HEADING),
        )
        .child(
            div()
                .debug_selector(|| "connect-intro".into())
                .type_style(Type::Base)
                .text_color(theme.foreground)
                .child(intro),
        )
}

/// An inline error line.
fn error_line(text: &str, theme: &Theme) -> Div {
    div()
        .debug_selector(|| "connect-error".into())
        .type_style(Type::Small)
        .text_color(theme.error)
        .child(text.to_string())
}

/// The footer's primary button: `label` (the flow's, its busy form while its
/// call runs), pending with a spinner while `busy`.
fn action(id: &'static str, label: &'static str, enabled: bool, busy: bool, theme: &Theme) -> Stateful<Div> {
    let kind = ButtonKind::Primary;
    let b = if busy {
        style::pending_button(
            id,
            label,
            spinner::spinner_sized(format!("{id}-spinner"), theme.primary_label, 16.0),
            kind,
            ButtonSize::Base,
            theme,
        )
    } else if enabled {
        style::button(id, label, kind, ButtonSize::Base, false, theme)
    } else {
        style::disabled_button(id, label, kind, ButtonSize::Base, theme)
    };
    b.role(Role::Button).aria_label(label)
}

impl ConnectDialog {
    fn render_host(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let flow = &self.flow;
        let offered = self.offers_tailnet(cx);
        let ring = self.on_tailnet;
        let button = offered.then(|| self.tailnet.update(cx, |menu, cx| menu.button(ring, theme, cx)).into_any_element());
        let field = dialog_text_field_with(&self.host_input, "connect-host", None, flow.error().is_some(), button, window, cx).w_full();
        let field = match offered {
            true => self.tailnet.update(cx, |menu, cx| menu.under(field, theme, cx)),
            false => field,
        };
        let details = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .w_full()
                    .child(
                        div()
                            .type_style(Type::SmallMedium)
                            .text_color(theme.foreground)
                            .child(copy::HOST_LABEL),
                    )
                    .child(field),
            )
            .children(flow.error().map(|e| error_line(e, theme)))
            .child(
                div()
                    .debug_selector(|| "connect-host-hint".into())
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    // What Install Shelbi or Update Shelbi does, beside it.
                    .child(match (flow.offers_setup(), flow.approval()) {
                        (Some(kind), _) => kind.note(flow.host()),
                        (None, Some(_)) => copy::APPROVAL_HINT.to_string(),
                        (None, None) => copy::HOST_HINT.to_string(),
                    }),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .size_full()
            .child(heading(flow.intro(), theme))
            .child(details)
            .child(div().flex_1().min_h(px(12.0)))
            .child(self.footer(theme, cx))
    }

    fn render_choose(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let flow = &self.flow;
        let busy = flow.busy().is_some();
        let connected = div()
            .debug_selector(|| "connect-connected".into())
            .flex()
            .items_center()
            .gap(px(12.0))
            .w_full()
            .child(heroicon(icons::CHECK).text_color(theme.icon_green))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .type_style(Type::SmallMedium)
                    .text_color(theme.foreground)
                    .children(flow.connected_as()),
            )
            .child({
                let b = if busy {
                    style::disabled_button("connect-change-host", copy::CHANGE_HOST_LABEL, ButtonKind::Secondary, ButtonSize::Base, theme)
                } else {
                    style::button("connect-change-host", copy::CHANGE_HOST_LABEL, ButtonKind::Secondary, ButtonSize::Base, false, theme)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.change_host(window, cx)))
                };
                b.role(Role::Button).aria_label(copy::CHANGE_HOST_LABEL)
            });
        let rows = flow.sessions().iter().enumerate().map(|(i, s)| {
            let button = style::button(format!("connect-session-{i}-connect"), copy::CONNECT_LABEL, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .role(Role::Button)
                .aria_label(format!("{} {}", copy::CONNECT_LABEL, s.display_label()))
                .when(!busy, |b| {
                    b.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.primary(Some(i), window, cx);
                    }))
                });
            card(
                format!("connect-session-{i}"),
                s.display_label().to_string(),
                s.address(),
                i == flow.selected(),
                Some(button.into_any_element()),
                theme,
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered && this.flow.busy().is_none() {
                    this.flow.select(i);
                    cx.notify();
                }
            }))
        });
        let list = div()
            .id("connect-sessions")
            .debug_selector(|| "connect-sessions".into())
            .role(Role::List)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .w_full()
            .max_h(px(VISIBLE_ROWS * 64.0))
            .overflow_y_scroll()
            .children(rows);
        div()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .size_full()
            .child(heading(flow.intro(), theme))
            .children(flow.one_at_a_time().map(|why| {
                div()
                    .debug_selector(|| "connect-one-at-a-time".into())
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(why.to_string())
            }))
            .child(connected)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .w_full()
                    .child(list)
                    .children(flow.error().map(|e| error_line(e, theme)))
                    .children(flow.offers_setup().map(|kind| {
                        div()
                            .debug_selector(|| "connect-setup-note".into())
                            .type_style(Type::Small)
                            .text_color(theme.muted)
                            .child(kind.note(flow.sessions().first().map_or("", |s| s.host.as_str())))
                    })),
            )
            .child(div().flex_1().min_h(px(12.0)))
            .child(self.footer(theme, cx))
    }

    /// The checklist of the setup running, and its buttons.
    fn render_setup(&self, flow: &SetupFlow, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let me = cx.weak_entity();
        let buttons = host_setup::buttons(flow, theme, move |press, _, cx| {
            me.update(cx, |this, cx| this.press_setup(press, cx)).ok();
        });
        let back = (!flow.running()).then(|| {
            style::button("connect-change-host", copy::CHANGE_HOST_LABEL, ButtonKind::Secondary, ButtonSize::Base, false, theme)
                .role(Role::Button)
                .aria_label(copy::CHANGE_HOST_LABEL)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.change_host(window, cx)))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .size_full()
            .child(heading(flow.title(), theme))
            .child(host_setup::checklist(flow, theme))
            .child(div().flex_1().min_h(px(12.0)))
            .child(div().flex().justify_end().gap(px(12.0)).w_full().children(back).children(buttons))
    }

    /// Cancel and the screen's primary button, at the right.
    fn footer(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let busy = self.flow.busy().is_some();
        let primary = action("connect-connect", self.flow.primary_label(), self.primary_enabled(), busy, theme)
            .aria_keyshortcuts("Return")
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.primary(None, window, cx)));
        let cancel = style::button("connect-cancel", copy::CANCEL_LABEL, ButtonKind::Secondary, ButtonSize::Base, false, theme)
            .role(Role::Button)
            .aria_label(copy::CANCEL_LABEL)
            .aria_keyshortcuts("Escape")
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.dismiss(cx)));
        div()
            .flex()
            .justify_end()
            .gap(px(12.0))
            .w_full()
            .child(cancel)
            .child(primary)
    }
}

impl Render for ConnectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A dialog: opaque over a translucent window, its fields too.
        let theme = Theme::of(cx).opaque();
        let (content, min_h) = match self.flow.stage() {
            Stage::Host => (self.render_host(&theme, window, cx), HOST_H),
            Stage::Choose => (self.render_choose(&theme, cx), CHOOSE_H),
            Stage::Setup => match self.setup.as_ref().map(|(s, _)| s.flow()) {
                Some(flow) => (self.render_setup(&flow, &theme, cx), HOST_H),
                None => (div(), HOST_H),
            },
        };
        let panel = div()
            .id("connect-dialog")
            .debug_selector(|| "connect-dialog".into())
            .role(Role::Dialog)
            .aria_label(copy::DIALOG_TITLE)
            .flex()
            .flex_col()
            .w(px(DIALOG_W))
            .min_h(px(min_h))
            .p(px(PADDING))
            .rounded(px(RADIUS))
            .bg(theme.opaque().canvas)
            .shadow(style::dialog_shadow(&theme))
            .text_color(theme.foreground)
            .occlude()
            .child(content);
        div()
            .id("connect-layer")
            .track_focus(&self.focus)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .font_family(style::UI_FAMILY)
            .type_style(Type::Base)
            .child(
                div()
                    .id("connect-scrim")
                    .debug_selector(|| "connect-scrim".into())
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme.scrim)
                    .occlude()
                    .child(panel),
            )
    }
}

#[cfg(test)]
pub use fixture::{test_links, test_services};

#[cfg(test)]
mod fixture {
    use std::sync::Arc;

    use shelbi_app::launch::{FakeRemote, HostLink, RecentRemotes};
    use shelbi_app::source::remote::RelayLink;
    use shelbi_client::{ClientError, QueryStream, RelayStream};
    use shelbi_proto::{RelayService, RelaySession};

    use super::LaunchServices;
    use crate::views::remote_session::HostLinks;

    /// The [`LaunchServices`] a test runs the dialog against.
    pub fn test_services(remote: impl Into<Arc<FakeRemote>>, recents: RecentRemotes) -> LaunchServices {
        LaunchServices { remote: remote.into(), recents }
    }

    /// Links that come up on every host its connector lets through, and serve
    /// nothing.
    pub fn test_links() -> HostLinks {
        HostLinks(Arc::new(|host: &str| {
            Arc::new(HostLink::new(host, |host| Ok(Arc::new(Up(host.to_string())) as Arc<dyn RelayLink>)))
        }))
    }

    struct Up(String);

    impl RelayLink for Up {
        fn host(&self) -> &str {
            &self.0
        }
        fn is_reachable(&self) -> bool {
            true
        }
        fn silent_for(&self) -> Option<std::time::Duration> {
            Some(std::time::Duration::ZERO)
        }
        fn open_query(&self) -> Result<QueryStream, ClientError> {
            Err(ClientError::RelayUnreachable)
        }
        fn open_service(&self, _: RelayService) -> Result<RelayStream, ClientError> {
            Err(ClientError::RelayUnreachable)
        }
        fn list_sessions(&self) -> Result<Vec<RelaySession>, ClientError> {
            Err(ClientError::RelayUnreachable)
        }
        fn open_session(&self, _: &str) -> Result<RelayStream, ClientError> {
            Err(ClientError::RelayUnreachable)
        }
    }
}
