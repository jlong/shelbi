//! The terminal: a gpui view ([`TerminalPane`]) that owns one session's
//! client-side [`TerminalView`], and the custom element
//! ([`TerminalElement`]) that paints its cell grid.
//!
//! ## Data flow
//!
//! ```text
//!  session socket --reader thread--> forwarder thread --async channel-->
//!    pump task (foreground): feed TerminalView, take damage, notify
//!      -> TerminalElement::prepaint: rebuild damaged rows, shape runs
//!      -> TerminalElement::paint: quads + glyphs + cursor + overlays
//!  keys / IME / mouse --> shelbi_term::input + gesture --> writer thread --> socket
//! ```
//!
//! Nothing here blocks the UI thread on IO: the connect runs on the
//! background executor, output arrives over a channel, and writes queue to a
//! writer thread ([`session`]). Repaint is driven by the emulator's damage:
//! the pump notifies only when a batch of output changed the screen, and no
//! timer runs while the session is idle (a blinking cursor runs one, while
//! focused, for a few seconds after the last activity).
//!
//! ## What the pane does
//!
//! - **Scrollback**: the wheel (Shift+wheel always), Shift+PageUp/PageDown/
//!   Home/End, and the scrollbar ([`scrollbar`]) scroll Shelbi's scrollback on
//!   the normal screen. New output while scrolled up doesn't move the view; a
//!   "Jump to bottom" button shows how far up it is. The scrollbar is a macOS
//!   overlay against the right edge of the pane's padded area (its host sets
//!   the padding, [`TerminalPane::set_scrollbar_padding`]): hidden at rest,
//!   shown while scrolling or with the pointer at the edge, unless
//!   `desktop.terminal_scrollbar` or the system's "Show scroll bars" says
//!   always. On the alternate screen
//!   the wheel reaches the program as arrow keys (`less`, `man`).
//! - **Selection**: a drag selects cells, a double-click a word, a
//!   triple-click a line, an Alt-drag a block (Shift keeps any of these
//!   Shelbi's while a program reports the mouse). A finished selection is
//!   copied, as in the TUI; Cmd+C copies too. The selection stays on its text
//!   as output scrolls and goes away when that text changes.
//! - **Paste**: Cmd+V, bracketed when the program asked.
//! - **Find**: Cmd+F opens a find bar ([`search_bar`]): search as you type,
//!   Enter / Shift+Enter (or Cmd+G / Cmd+Shift+G) step to older / newer
//!   matches, Escape closes.
//! - **IME and dead keys**: text arrives through the pane's input handler, so
//!   composition (marked text, drawn at the cursor), commit, and cancel come
//!   from the platform; with Option typing characters (the default,
//!   [`settings`]: `desktop.option_as_meta` is `false`, `true`, `left`, or
//!   `right`) Option+E, E composes `é`. Option with a named key (Enter,
//!   arrows, Backspace, Delete) is always Meta.
//! - **Links**: with Cmd held, a URL or a `path[:line[:col]]` under the
//!   pointer is underlined; Cmd+click opens it ([`open`]).
//! - **Mouse forwarding**: clicks, drags, and motion reach a program that
//!   reports them, in whichever mode it asked for (`shelbi_term::gesture`).
//! - **Fonts**: family and size from the settings, applied live; Source Code
//!   Pro (bundled) by default, Geist Mono (bundled) as the first fallback.
//! - **Colors**: the theme's terminal palette with the user's ANSI colors
//!   over it ([`colors`]), applied live.
//! - **Box drawing**: the common line and rounded-corner characters (`─ │ ╭
//!   ┼`, light and heavy) are drawn as lines snapped to device pixels
//!   ([`boxdraw`]), not taken from the font, so a box's border is one crisp
//!   pixel and its cells join without seams; the block elements (`█ ▐ ▛`)
//!   are filled the same way, so a run of them is solid.
//! - **Accessibility**: the pane is an AccessKit `Terminal` node whose
//!   children are the visible rows as text, with the cursor as the text
//!   selection, so VoiceOver can read the screen.
//!
//! ## Shared with the TUI
//!
//! Key encoding (`shelbi_term::input`), the mouse gesture rules
//! (`shelbi_term::gesture`), scrollback, selection, word boundaries, search
//! stepping, and link detection (`shelbi_term::view`, `selection`, `search`,
//! `links`) are the TUI's code, not copies. What is here is the gpui side:
//! keystroke classification ([`keys`]), cell geometry ([`metrics`]),
//! painting ([`layout`], [`highlights`], [`element`]), and the overlays.

pub mod a11y;
pub mod boxdraw;
#[cfg(test)]
mod claim_tests;
#[cfg(test)]
mod clipboard_tests;
pub mod colors;
mod element;
pub mod fonts;
pub mod highlights;
pub mod keys;
pub mod layout;
pub mod metrics;
mod open;
pub mod scrollbar;
pub mod search_bar;
pub mod session;
pub mod settings;

use std::collections::HashSet;
use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    div, prelude::*, px, App, Bounds, ClipboardItem, Context, EntityInputHandler, ExternalPaths,
    FocusHandle, Focusable, Global, KeyDownEvent, MouseButton as GpuiMouseButton, Pixels, Point,
    Role, ScrollDelta, SharedString, Subscription, Task, UTF16Selection, Window, WindowId,
};
use shelbi_app::clipboard::{PaneClipboard, READ_PROMPT};
use shelbi_app::drops::DropRoute;
use shelbi_client::SessionEvent;
use shelbi_term::gesture::{MouseGesture, MouseOutcome};
use shelbi_term::input::{self, Modifiers, MouseAction, MouseButton, MouseEvent};
use shelbi_term::links::Link;
use shelbi_term::render::Damage;
use shelbi_term::selection::Point as SelPoint;
use shelbi_term::view::TerminalView;
use shelbi_term::viewport::Placement;
use shelbi_term::Size;

pub use element::TerminalElement;
use keys::KeyAction;
use layout::RowCache;
use metrics::CellMetrics;
use search_bar::{BarKey, SearchBar};
use session::SessionIo;
pub use settings::{FontZoom, TerminalSettings};

use crate::assets::{heroicon, icons, Icon};
use crate::theme::style::{Type, Typography};
use crate::theme::{TerminalSurface, Theme};

/// How long a viewport size must hold before it is reported to the session,
/// so dragging the window edge sends one resize, not one per frame. The
/// session debounces on its side too.
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(60);

/// The windows whose layout is in motion (the sidebar sliding in or out,
/// `dt-sidebar-toggle-animation`): their terminals are drawn at each frame's
/// size but hold their PTY resizes, and report the size they land at once,
/// when the motion settles, instead of one per frame.
#[derive(Debug, Default)]
pub struct ResizeHold(HashSet<WindowId>);

impl Global for ResizeHold {}

impl ResizeHold {
    /// Hold (or release) `window`'s resizes. Cheap when nothing changes.
    pub fn set(window: WindowId, held: bool, cx: &mut App) {
        if Self::holds_id(window, cx) == held {
            return;
        }
        let hold = cx.default_global::<Self>();
        if held {
            hold.0.insert(window);
        } else {
            hold.0.remove(&window);
        }
    }

    /// `window`'s layout is in motion.
    pub fn holds(window: &Window, cx: &App) -> bool {
        Self::holds_id(window.window_handle().window_id(), cx)
    }

    fn holds_id(window: WindowId, cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|h| h.0.contains(&window))
    }
}

/// Most output bytes fed to the emulator per UI turn before yielding, so a
/// flood (`yes`) still lets frames paint and input through.
const MAX_FEED_PER_TURN: usize = 256 * 1024;

/// Cursor blink half-period.
const BLINK_INTERVAL: Duration = Duration::from_millis(530);

/// A blinking cursor stops (solid) this long after the last input or output,
/// so an idle pane runs no timer.
const BLINK_IDLE_STOP: Duration = Duration::from_secs(10);

/// While the find bar is open, matches are re-scanned at most this often as
/// output arrives (a scan covers the whole history).
const SEARCH_REFRESH: Duration = Duration::from_millis(200);

/// While a selection drag is held above or below the grid, scrollback moves
/// one line this often (and the selection follows).
const AUTOSCROLL_INTERVAL: Duration = Duration::from_millis(50);

/// How the pane's session is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneStatus {
    /// Looking up and attaching to the session.
    Connecting,
    /// Attached and streaming.
    Live,
    /// The session's program exited (the message says how).
    Exited(String),
    /// The connect failed or the stream ended unexpectedly.
    Failed(String),
}

/// What a pane tells the view that holds it about its session, so a view can
/// supervise it (the Chat view restarts a pane whose session died) and the
/// shell can show the program's title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneEvent {
    /// The program set its title (empty = reset).
    Title(String),
    /// The session's program exited.
    Exited(shelbi_proto::Exited),
    /// The connection ended without an exit: the session process went away
    /// (killed, or replaced by a relaunch).
    Closed,
    /// Something to say over the pane for a moment: why dropped files
    /// weren't pasted, why a far file didn't open.
    Note(String),
    /// The program rang the bell (a split pane flashes its edge for it).
    Bell,
    /// Another program is in front of the session's shell, or the shell is
    /// again ([`TerminalPane::foreground`]).
    Foreground,
}

impl gpui::EventEmitter<PaneEvent> for TerminalPane {}

/// Where the grid was painted last frame, for mapping pointer positions.
#[derive(Debug, Clone)]
pub(crate) struct Geometry {
    /// The element's bounds: viewer cell (0, 0) is its top-left.
    pub bounds: Bounds<Pixels>,
    /// The viewer's size in cells.
    pub viewer: Size,
    /// The session grid inside the viewer (letterbox or clip).
    pub placement: Placement,
}

/// Per-frame timing, logged at `debug` every couple of seconds while frames
/// are painting (`RUST_LOG=shelbi_desktop=debug`), and each frame at `trace`
/// (`shelbi_desktop::terminal::frame`). An idle pane paints no frames, so it
/// logs nothing.
#[derive(Debug, Default)]
pub(crate) struct FrameStats {
    pub frames: u32,
    pub busy: Duration,
    pub max: Duration,
    pub rows_rebuilt: usize,
    pub bytes_fed: usize,
    pub feed_time: Duration,
    pub window_start: Option<Instant>,
    /// Rows laid out by the most recent frame (not reset with the window).
    pub last_rebuilt: usize,
    /// Since the pane was made (not reset with the window): output bytes
    /// fed, and resyncs (the session's attach replay, or its
    /// recovery of a client that fell behind).
    pub total_fed: u64,
    pub resyncs: u32,
    pub total_feed_time: Duration,
    /// When output was last fed.
    pub last_fed_at: Option<Instant>,
    /// When output was first fed, and when the first frame after that
    /// painted (how long a newly shown session takes to appear).
    pub first_fed_at: Option<Instant>,
    pub first_content_at: Option<Instant>,
}

impl FrameStats {
    pub fn record_frame(&mut self, took: Duration, rows_rebuilt: usize) {
        // One event per painted frame (`RUST_LOG=shelbi_desktop::terminal::frame=trace`):
        // what an idle check counts.
        tracing::trace!(
            target: "shelbi_desktop::terminal::frame",
            us = took.as_micros() as u64,
            rows = rows_rebuilt,
            "frame"
        );
        let now = Instant::now();
        let start = *self.window_start.get_or_insert(now);
        self.last_rebuilt = rows_rebuilt;
        if self.first_fed_at.is_some() && self.first_content_at.is_none() {
            self.first_content_at = Some(now);
        }
        self.frames += 1;
        self.busy += took;
        self.max = self.max.max(took);
        self.rows_rebuilt += rows_rebuilt;
        let elapsed = now - start;
        if elapsed >= Duration::from_secs(2) {
            tracing::debug!(
                target: "shelbi_desktop::terminal::stats",
                fps = format!("{:.1}", self.frames as f64 / elapsed.as_secs_f64()),
                frame_avg_us = (self.busy / self.frames).as_micros() as u64,
                frame_max_us = self.max.as_micros() as u64,
                rows_per_frame = self.rows_rebuilt / self.frames as usize,
                feed_kib_s = format!("{:.0}", self.bytes_fed as f64 / 1024.0 / elapsed.as_secs_f64()),
                feed_ms = self.feed_time.as_millis() as u64,
                "terminal frames"
            );
            *self = FrameStats {
                last_rebuilt: rows_rebuilt,
                total_fed: self.total_fed,
                resyncs: self.resyncs,
                total_feed_time: self.total_feed_time,
                last_fed_at: self.last_fed_at,
                first_fed_at: self.first_fed_at,
                first_content_at: self.first_content_at,
                ..FrameStats::default()
            };
        }
    }
}

/// An IME composition in progress: the marked text and the part of it the
/// input method has selected (UTF-16 offsets, as the platform speaks them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Composition {
    pub text: String,
    pub selected: Range<usize>,
}

/// A scrollbar drag: where on the thumb it was grabbed.
#[derive(Debug, Clone, Copy)]
struct ScrollbarDrag {
    grab: f32,
}

/// One session in a terminal element.
pub struct TerminalPane {
    selector: String,
    /// A remote window's link, when the session runs on another machine
    /// ([`Self::set_far_files`]).
    far: Option<shelbi_app::source::ProjectLink>,
    /// Where dropped files go ([`Self::set_drop_route`]).
    drops: DropRoute,
    title: Option<String>,
    /// The program in front of the session's shell, as the session last said.
    foreground: Option<shelbi_proto::ForegroundProgram>,
    status: PaneStatus,
    view: TerminalView,
    /// The PTY's size (the most recently active client's).
    session_size: Size,
    /// The latest sizes reported, newest last: one the session has is this
    /// pane's doing.
    asked: Vec<Size>,
    /// The session program's working directory, for clicked relative paths.
    cwd: Option<PathBuf>,
    /// What the grid's default background is ([`Self::set_surface`]).
    surface: TerminalSurface,
    io: Option<Box<dyn SessionIo>>,
    /// What the session's programs ask of the clipboard.
    clipboard: PaneClipboard,
    gesture: MouseGesture,
    /// A left-button gesture began over this pane (so its drag and release
    /// are ours even outside the bounds).
    left_down: bool,
    /// The middle or right button held since a press over this pane.
    other_down: Option<MouseButton>,
    /// The cell motion was last reported at, so a drag or move within one
    /// cell isn't reported again.
    last_motion_cell: Option<(u16, u16)>,
    /// Fractional wheel lines carried between events (trackpads send pixels).
    wheel_carry: f32,
    scrollbar_drag: Option<ScrollbarDrag>,
    /// The pointer is over the scrollbar's edge strip.
    pub(crate) scrollbar_hovered: bool,
    /// The host's padding around the grid, which the scrollbar overlays
    /// (it runs down the area's right edge, not the grid's).
    scrollbar_padding: scrollbar::Padding,
    /// When the scrollbar shows, the history and offset the last frame
    /// drew (a change is a scroll), and the timer that draws its fade out
    /// once a scroll's linger runs out (with when it fires).
    scrollbar_visibility: scrollbar::Visibility,
    scrollbar_seen: Option<(usize, usize)>,
    scrollbar_hide: Option<(Instant, Task<()>)>,
    /// The scrollbar's opacity in the last frame (0 hidden, 1 shown).
    scrollbar_opacity: f32,
    /// Added to the clock the scrollbar's fades read (tests step it past a
    /// linger without waiting).
    #[cfg(test)]
    pub(crate) clock_skew: Duration,
    /// Scrolling while a selection drag is held past the top (`true`) or
    /// bottom edge.
    autoscroll: Option<(bool, Task<()>)>,
    focus_handle: FocusHandle,
    /// Focus as last reported to the program (focus in/out events).
    focused: bool,
    pub(crate) settings: TerminalSettings,
    pub(crate) rows: RowCache,
    /// Damage accumulated since the last frame.
    pub(crate) damage: Damage,
    pub(crate) metrics: Option<CellMetrics>,
    pub(crate) geometry: Option<Geometry>,
    /// The size last reported to the session, and one waiting out the
    /// debounce.
    reported_size: Option<Size>,
    pending_size: Option<Size>,
    resize_task: Option<Task<()>>,
    /// The window just became active, or the pane just came into view: on
    /// the next settled frame, claim the session's sizing if the PTY isn't
    /// at this pane's size ([`Self::settle_claim`]).
    claim_wanted: bool,
    /// IME composition in progress, drawn at the cursor (or in the find bar
    /// while it is open).
    pub(crate) composition: Option<Composition>,
    /// The open find bar.
    search: Option<SearchBar>,
    search_refresh: Option<Task<()>>,
    /// Cmd is held (links are live).
    cmd_down: bool,
    /// The last pointer position over the pane.
    last_pointer: Option<Point<Pixels>>,
    /// The link under the pointer while Cmd is held.
    pub(crate) hovered_link: Option<Link>,
    /// Cursor blink phase (`true` = drawn).
    pub(crate) blink_on: bool,
    blink_task: Option<Task<()>>,
    last_activity: Instant,
    pub(crate) stats: FrameStats,
    #[cfg(feature = "visual-check")]
    link_sink: Option<std::rc::Rc<std::cell::RefCell<Vec<shelbi_term::links::LinkTarget>>>>,
    _pump: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl TerminalPane {
    /// A pane attached to the live session `selector` names (see
    /// [`session::connect`]); it shows "Connecting" until the attach lands.
    pub fn connect(selector: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut pane = Self::new(selector.clone(), window, cx);
        let background = cx.background_executor().clone();
        pane._pump = Some(cx.spawn_in(window, async move |this, cx| {
            let connected = background
                .spawn(async move { session::connect(&selector) })
                .await;
            let events = match connected {
                Ok(c) => {
                    let events = c.events;
                    let attached = this.update(cx, |pane, cx| {
                        pane.cwd = c.cwd;
                        pane.attached(c.name, c.size, c.link, cx);
                    });
                    if attached.is_err() {
                        return;
                    }
                    events
                }
                Err(message) => {
                    let _ = this.update(cx, |pane, cx| {
                        pane.status = PaneStatus::Failed(message);
                        cx.notify();
                    });
                    return;
                }
            };
            Self::pump(this, events, cx).await;
        }));
        pane
    }

    /// A pane over a session the caller already attached to (and wired with
    /// [`session::wire`]): it is live at once and starts pumping the attach
    /// replay. The Chat view attaches through `shelbi_app::session` (its
    /// relaunch-tolerant connect) and hands the result here.
    pub fn attached_to(
        connected: session::Connected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session::Connected {
            link,
            events,
            size,
            name,
            cwd,
        } = connected;
        let mut pane = Self::new(name.clone(), window, cx);
        pane.cwd = cwd;
        pane.attached(name, size, link, cx);
        pane._pump = Some(cx.spawn_in(window, async move |this, cx| {
            Self::pump(this, events, cx).await;
        }));
        pane
    }

    /// A read-only pane with no session behind it, showing `render`'s
    /// output for its size, drawn again whenever its size changes (Settings'
    /// preview). Keys and pastes go nowhere.
    pub fn canned(
        name: String,
        render: fn(Size) -> Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (events, rx) = futures::channel::mpsc::unbounded();
        let mut pane = Self::new(name.clone(), window, cx);
        pane.attached(name, Size::new(80, 24), Box::new(session::Canned { events, render }), cx);
        pane._pump = Some(cx.spawn_in(window, async move |this, cx| {
            Self::pump(this, rx, cx).await;
        }));
        pane
    }

    /// A pane that only watches the session `connected` is attached to (wired
    /// with [`session::wire`]): what it shows is live, but nothing typed,
    /// clicked or pasted reaches the program ([`session::WatchOnly`]).
    pub fn watching(connected: session::Connected, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let connected = session::Connected {
            link: Box::new(session::WatchOnly(connected.link)),
            ..connected
        };
        Self::attached_to(connected, window, cx)
    }

    /// A read-only pane with no session behind it, showing `bytes` (terminal
    /// output, `\r\n` line ends), wrapped again to each size it is laid out
    /// at ([`session::Replay`]).
    pub fn replay(name: String, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (events, rx) = futures::channel::mpsc::unbounded();
        let mut pane = Self::new(name.clone(), window, cx);
        let io = session::Replay { events, bytes: bytes.into() };
        pane.attached(name, Size::new(80, 24), Box::new(io), cx);
        pane._pump = Some(cx.spawn_in(window, async move |this, cx| {
            Self::pump(this, rx, cx).await;
        }));
        pane
    }

    /// The last `n` non-empty lines of the visible screen, oldest first,
    /// trimmed at the end: what a split pane's ended card shows once its
    /// program exits.
    pub fn last_lines(&self, n: usize) -> Vec<String> {
        let text = self.screen_text();
        let mut lines: Vec<String> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect();
        let skip = lines.len().saturating_sub(n);
        lines.drain(..skip);
        lines
    }

    /// Ask the session where its program is now (see
    /// [`session::SessionIo::cwd`]).
    pub fn ask_cwd(&self) -> Option<std::sync::mpsc::Receiver<Option<PathBuf>>> {
        self.io.as_ref()?.cwd()
    }

    /// Whether the program is on the alternate screen (a full-screen
    /// program: vim, less, top). A split pane asks before closing one.
    pub fn on_alt_screen(&self) -> bool {
        self.view.emulator().on_alt_screen()
    }

    /// Have the session say `program` is in front of its shell.
    #[cfg(feature = "visual-check")]
    pub fn stage_foreground(&mut self, program: Option<shelbi_proto::ForegroundProgram>, cx: &mut Context<Self>) {
        self.apply_events(vec![SessionEvent::Foreground(program)], cx);
    }

    /// The program in front of the session's shell. `None` while the shell
    /// itself is, once the session is gone, and when its session can't tell
    /// (Windows, or one from before it could).
    pub fn foreground(&self) -> Option<&shelbi_proto::ForegroundProgram> {
        self.foreground.as_ref().filter(|_| self.status == PaneStatus::Live)
    }

    /// The visible screen as text, one line per row (tests).
    #[cfg(test)]
    pub fn terminal_text(&self) -> String {
        self.screen_text()
    }

    /// The visible screen as text, one line per row.
    fn screen_text(&self) -> String {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        let grid = self.view.emulator().grid();
        (0..grid.screen_lines())
            .map(|row| {
                (0..grid.columns())
                    .map(|col| grid[Line(row as i32)][Column(col)].c)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A pane already attached to `io` at `size`, with no session behind it:
    /// the visual check drives it with [`TerminalPane::feed`].
    #[cfg(feature = "visual-check")]
    pub fn detached(
        name: String,
        size: Size,
        io: Box<dyn SessionIo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::new(name.clone(), window, cx);
        pane.attached(name, size, io, cx);
        pane
    }

    /// Feed `bytes` as session output (the visual check's stand-in for a
    /// session).
    #[cfg(feature = "visual-check")]
    pub fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.apply_events(
            vec![SessionEvent::Output {
                seq: 0,
                data: bytes.to_vec(),
            }],
            cx,
        );
    }

    /// A resize event, as the session sends when the PTY's size changes.
    #[cfg(feature = "visual-check")]
    pub fn session_resized(&mut self, size: Size, cx: &mut Context<Self>) {
        self.apply_events(
            vec![SessionEvent::Resized {
                seq: 0,
                cols: size.cols,
                rows: size.rows,
            }],
            cx,
        );
    }

    /// The view, for the visual check's assertions.
    #[cfg(feature = "visual-check")]
    pub fn terminal_view(&self) -> &TerminalView {
        &self.view
    }

    /// The view, mutably (to start a search, or scroll in a test).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn terminal_view_mut(&mut self) -> &mut TerminalView {
        &mut self.view
    }

    /// Rows laid out by the last frame.
    #[cfg(feature = "visual-check")]
    pub fn stats_last_rebuilt(&self) -> usize {
        self.stats.last_rebuilt
    }

    /// The focus handle.
    #[cfg(feature = "visual-check")]
    pub fn focus(&self) -> &FocusHandle {
        &self.focus_handle
    }

    /// The find bar's query and status, when it is open.
    #[cfg(feature = "visual-check")]
    pub fn search_state(&self) -> Option<(String, String)> {
        self.search
            .as_ref()
            .map(|bar| (bar.query().to_string(), bar.status(self.view.search_position())))
    }

    /// Open the find bar on `query`, as typing it would (`--visual-figma`'s
    /// find state).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_find(&mut self, query: &str, cx: &mut Context<Self>) {
        self.search = Some(SearchBar::new(Some(query)));
        self.composition = None;
        self.run_search(cx);
        cx.notify();
    }

    /// Report a debounced resize now (gpui timers don't fire offscreen).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_flush_resize(&mut self) {
        if let Some(size) = self.pending_size.take() {
            self.report_size(size);
            self.resize_task = None;
        }
    }

    /// The link under the pointer (Cmd held).
    #[cfg(feature = "visual-check")]
    pub fn hovered_link(&self) -> Option<&Link> {
        self.hovered_link.as_ref()
    }

    /// Set the session's working directory (the visual check's links).
    #[cfg(feature = "visual-check")]
    pub fn set_cwd(&mut self, cwd: PathBuf) {
        self.cwd = Some(cwd);
    }

    /// Record Cmd+clicked links here instead of opening them (the visual
    /// check mustn't launch a browser or an editor).
    #[cfg(feature = "visual-check")]
    pub fn set_link_sink(&mut self, sink: std::rc::Rc<std::cell::RefCell<Vec<shelbi_term::links::LinkTarget>>>) {
        self.link_sink = Some(sink);
    }

    /// The scrollbar thumb's bounds (window coordinates), when there is
    /// history to scroll (shown or not).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn scrollbar_thumb_bounds(&self) -> Option<Bounds<Pixels>> {
        self.scrollbar_thumb_rect()
    }

    /// Where the input method's candidate window would go for `range`.
    #[cfg(feature = "visual-check")]
    pub fn candidate_bounds(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let bounds = self.geometry.as_ref()?.bounds;
        self.bounds_for_range(range, bounds, window, cx)
    }

    /// The pane's geometry (element bounds, viewer cells).
    #[cfg(feature = "visual-check")]
    pub fn element_bounds(&self) -> Option<Bounds<Pixels>> {
        self.geometry.as_ref().map(|g| g.bounds)
    }

    /// The last frame's element bounds, viewer grid, cell height, and
    /// placement (tests).
    #[cfg(test)]
    pub(crate) fn last_frame(&self) -> Option<(Bounds<Pixels>, Size, Pixels, Placement)> {
        let (g, m) = (self.geometry.as_ref()?, self.metrics.as_ref()?);
        Some((g.bounds, g.viewer, m.height, g.placement))
    }

    /// The text of each row the last frame's window showed, top to bottom,
    /// trailing blanks trimmed (tests and the visual check).
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn shown_rows(&self) -> Vec<String> {
        use alacritty_terminal::index::{Column, Line};
        let Some(g) = self.geometry.as_ref() else {
            return Vec::new();
        };
        let grid = self.view.emulator().grid();
        let top = self.view.first_shown_line(&g.placement);
        (0..g.placement.rows.len as i32)
            .map(|row| {
                let line = &grid[Line(top + row)];
                (0..g.placement.cols.len as usize)
                    .map(|c| match line[Column(c)].c {
                        '\0' => ' ',
                        c => c,
                    })
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect()
    }

    fn new(selector: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // gpui's window takes only Finder drops; let this one take image and
        // file-promise drags too (`crate::drops`), so they reach `drop_paths`.
        crate::drops::accept_in(window);
        let focus_handle = cx.focus_handle();
        let subscriptions = vec![
            cx.on_focus_in(&focus_handle, window, |this, window, cx| {
                this.focus_changed(window, cx)
            }),
            cx.on_focus_out(&focus_handle, window, |this, _, window, cx| {
                this.focus_changed(window, cx)
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.window_activation_changed(window, cx)
            }),
            cx.observe_global::<TerminalSettings>(|this, cx| this.settings_changed(cx)),
            // "Show scroll bars" changed in System Settings.
            cx.observe_global::<scrollbar::SystemScrollbars>(|_, cx| cx.notify()),
        ];
        let size = Size::new(80, 24);
        Self {
            selector,
            far: None,
            drops: DropRoute::Here,
            title: None,
            foreground: None,
            status: PaneStatus::Connecting,
            view: TerminalView::new(size),
            session_size: size,
            asked: Vec::new(),
            cwd: None,
            surface: TerminalSurface::default(),
            io: None,
            gesture: MouseGesture::new(1),
            clipboard: PaneClipboard::default(),
            left_down: false,
            other_down: None,
            last_motion_cell: None,
            wheel_carry: 0.0,
            scrollbar_drag: None,
            scrollbar_hovered: false,
            scrollbar_padding: scrollbar::Padding::default(),
            scrollbar_visibility: scrollbar::Visibility::default(),
            scrollbar_seen: None,
            scrollbar_hide: None,
            scrollbar_opacity: 0.0,
            #[cfg(test)]
            clock_skew: Duration::ZERO,
            autoscroll: None,
            focus_handle,
            focused: false,
            settings: TerminalSettings::current(cx),
            rows: RowCache::default(),
            damage: Damage::Full,
            metrics: None,
            geometry: None,
            reported_size: None,
            pending_size: None,
            resize_task: None,
            claim_wanted: false,
            composition: None,
            search: None,
            search_refresh: None,
            cmd_down: false,
            last_pointer: None,
            hovered_link: None,
            blink_on: true,
            blink_task: None,
            last_activity: Instant::now(),
            stats: FrameStats::default(),
            #[cfg(feature = "visual-check")]
            link_sink: None,
            _pump: None,
            _subscriptions: subscriptions,
        }
    }

    /// The session's title: the program's own (OSC 0/2), else the session
    /// name, else what the pane was asked to open.
    pub fn title(&self) -> SharedString {
        self.title
            .clone()
            .unwrap_or_else(|| self.selector.clone())
            .into()
    }

    fn attached(
        &mut self,
        name: String,
        size: Size,
        io: Box<dyn SessionIo>,
        cx: &mut Context<Self>,
    ) {
        tracing::debug!(target: "shelbi_desktop::terminal", session = %name, ?size, "attached");
        self.title = Some(name);
        self.session_size = size;
        self.view = TerminalView::new(size);
        self.damage = Damage::Full;
        self.status = PaneStatus::Live;
        // Report our size at once if we've already been laid out, and take
        // the session's size if we have focus (a reattach after a restart).
        let laid_out = self.geometry.as_ref().map(|g| g.viewer);
        self.io = Some(io);
        self.asked.clear();
        if let Some(viewer) = laid_out {
            self.report_size(viewer);
        }
        if let Some(io) = self.io.as_ref().filter(|_| self.focused) {
            io.claim();
        }
        cx.notify();
    }

    /// Make the PTY follow this pane's size: report a size still waiting out
    /// the debounce, then claim the session's sizing (the session applies the
    /// most recently active client's size). Sent when the pane takes focus,
    /// so a taller client that typed last (the TUI in a bigger terminal, a
    /// second window) stops sizing the session the user is now looking at.
    fn claim_size(&mut self) {
        if self.io.is_none() {
            return;
        }
        if let Some(size) = self.pending_size.take() {
            self.report_size(size);
            self.resize_task = None;
        }
        if let Some(io) = self.io.as_ref() {
            io.claim();
        }
        self.claim_wanted = false;
    }

    /// The window became active (or stopped being): every pane in it, focused
    /// or not, claims the session's sizing on its next settled frame, so a
    /// session another client sized (the user typed in the TUI, then
    /// cmd-tabbed back) fills the pane without a keypress. Only panes that
    /// paint act on it; a hidden one claims when it comes into view.
    fn window_activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        if active != self.claim_wanted {
            self.claim_wanted = active;
            if active {
                cx.notify();
            }
        }
        self.focus_changed(window, cx);
    }

    /// The pane was drawn this frame but not the one before (a tab or
    /// sidebar selection brought it into view, or it was just opened): in an
    /// active window it claims the session's sizing like an activation does.
    pub(crate) fn came_into_view(&mut self, window: &Window) {
        if window.is_window_active() {
            self.claim_wanted = true;
        }
    }

    /// Act on a wanted claim once the frame's size is settled: no resize
    /// waiting out the debounce or held by a layout in motion (those claim
    /// when they report). Claims only when the PTY isn't at the size this
    /// pane reported, so a window that comes back already sized sends
    /// nothing.
    fn settle_claim(&mut self, active: bool, held: bool) {
        if !self.claim_wanted {
            return;
        }
        if !active {
            self.claim_wanted = false;
            return;
        }
        if held || self.pending_size.is_some() || self.io.is_none() {
            return;
        }
        let Some(reported) = self.reported_size else {
            return;
        };
        self.claim_wanted = false;
        if reported != self.session_size {
            tracing::debug!(
                target: "shelbi_desktop::terminal",
                session = ?self.session_size,
                viewer = ?reported,
                "claiming the session's size",
            );
            if let Some(io) = self.io.as_ref() {
                io.claim();
            }
        }
    }

    /// The font, the Option key or the ANSI colors changed: re-measure the
    /// cell on the next frame (which reports the new grid size). New colors
    /// lay the rows out again by themselves (the row cache keys on the
    /// palette).
    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let settings = TerminalSettings::current(cx);
        if settings == self.settings {
            return;
        }
        let font_changed = settings.font_family != self.settings.font_family
            || settings.font_size != self.settings.font_size;
        self.settings = settings;
        if font_changed {
            self.metrics = None;
            self.damage = Damage::Full;
        }
        cx.notify();
    }

    /// Drain the session's events into the view, a bounded batch per UI turn.
    async fn pump(
        this: gpui::WeakEntity<Self>,
        mut events: futures::channel::mpsc::UnboundedReceiver<SessionEvent>,
        cx: &mut gpui::AsyncWindowContext,
    ) {
        while let Some(first) = events.next().await {
            let mut batch = vec![first];
            let mut bytes = event_len(&batch[0]);
            while bytes < MAX_FEED_PER_TURN {
                match events.try_recv() {
                    Ok(ev) => {
                        bytes += event_len(&ev);
                        batch.push(ev);
                    }
                    Err(_) => break,
                }
            }
            if this
                .update(cx, |pane, cx| pane.apply_events(batch, cx))
                .is_err()
            {
                return;
            }
            YieldNow::default().await;
        }
        let _ = this.update(cx, |pane, cx| {
            if pane.status == PaneStatus::Live {
                pane.status = PaneStatus::Failed("the session closed the connection".into());
                pane.clipboard = PaneClipboard::default();
                cx.emit(PaneEvent::Closed);
            }
            pane.io = None;
            cx.notify();
        });
    }

    fn apply_events(&mut self, batch: Vec<SessionEvent>, cx: &mut Context<Self>) {
        let start = Instant::now();
        let mut fed = 0;
        let had_selection = self.view.selection().is_some();
        for ev in batch {
            match ev {
                SessionEvent::Resync { replay, .. } => {
                    self.stats.resyncs += 1;
                    fed += replay.len();
                    self.view.feed(&replay);
                }
                SessionEvent::Output { data, .. } => {
                    fed += data.len();
                    self.view.feed(&data);
                }
                SessionEvent::Resized { cols, rows, .. }
                | SessionEvent::SizeChanged { cols, rows } => {
                    self.session_size = Size::new(cols.max(1), rows.max(1));
                    self.view.resize(self.session_size);
                }
                SessionEvent::Title(t) => {
                    cx.emit(PaneEvent::Title(t.clone()));
                    self.title = if t.is_empty() { None } else { Some(t) };
                    cx.notify();
                }
                SessionEvent::Bell => cx.emit(PaneEvent::Bell),
                SessionEvent::Foreground(program) => {
                    self.foreground = program;
                    cx.emit(PaneEvent::Foreground);
                }
                SessionEvent::ClipboardRequest(request) => {
                    self.clipboard.requested(request);
                    self.settle_clipboard(cx);
                }
                SessionEvent::ClipboardCancel(id) => {
                    if self.clipboard.cancelled(id) {
                        cx.notify();
                    }
                }
                SessionEvent::Exited(e) => {
                    // Whoever asked is gone with it.
                    self.clipboard = PaneClipboard::default();
                    self.status = PaneStatus::Exited(match (e.code, e.signal) {
                        (Some(c), _) => format!("exited with code {c}"),
                        (_, Some(s)) => format!("killed by signal {s}"),
                        _ => "exited".into(),
                    });
                    cx.emit(PaneEvent::Exited(e));
                    cx.notify();
                }
            }
        }
        if fed > 0 {
            self.stats.bytes_fed += fed;
            self.stats.total_fed += fed as u64;
            self.stats.total_feed_time += start.elapsed();
            self.stats.last_fed_at = Some(Instant::now());
            self.stats.first_fed_at.get_or_insert(start);
            self.stats.feed_time += start.elapsed();
            self.activity(cx);
            self.schedule_search_refresh(cx);
            // The text under the pointer may have changed.
            self.hovered_link = self.link_under_pointer();
        }
        let damage = self.view.take_damage();
        if !damage.is_empty() {
            self.damage.merge(damage);
            cx.notify();
        } else if had_selection && self.view.selection().is_none() {
            // The selection was dropped (its text changed) with no damage on
            // screen (it was scrolled away): still repaint.
            cx.notify();
        }
    }

    /// Bring the frame's state up to date and report a new viewport size
    /// (kept until the motion ends while the window's layout is `held`,
    /// [`ResizeHold`]). Called from the element's prepaint.
    pub(crate) fn begin_frame(
        &mut self,
        bounds: Bounds<Pixels>,
        viewer: Size,
        held: bool,
        active: bool,
        cx: &mut Context<Self>,
    ) {
        // A session with this pane's own size is about to get the next one
        // (an edge is dragged, or the answer is on its way): its text is
        // where that will leave it. Centered is for another viewer's size.
        let placement = match self.asked.contains(&self.session_size) {
            true => self.view.placement_ahead(self.session_size, viewer),
            false => self.view.placement(self.session_size, viewer),
        };
        self.geometry = Some(Geometry {
            bounds,
            viewer,
            placement,
        });
        // Local changes (a scrollback move, a resize) damage the whole screen.
        // Output damage was already taken by the pump; what is left otherwise
        // is alacritty's always-damaged cursor row, and the cursor is painted
        // as an overlay, never baked into a row, so it needs no rebuild.
        if let Damage::Full = self.view.take_damage() {
            self.damage = Damage::Full;
        }
        self.note_viewer_size(viewer, held, cx);
        self.settle_claim(active, held);
    }

    /// The shown rows, rebuilt where damaged, and how many were rebuilt.
    pub(crate) fn layout_rows(
        &mut self,
        placement: Placement,
        palette: &layout::Palette,
    ) -> (Vec<std::sync::Arc<layout::RowLayout>>, usize) {
        let damage = std::mem::replace(&mut self.damage, Damage::Rows(Vec::new()));
        let rows = self.rows.update(
            self.view.emulator(),
            placement.rows.src_start,
            placement.rows.len,
            placement.cols.len,
            palette,
            &damage,
        );
        (rows, self.rows.take_rebuilt())
    }

    pub(crate) fn view(&self) -> &TerminalView {
        &self.view
    }

    /// Output bytes fed since the pane was made (the bench).
    #[cfg_attr(not(feature = "bench"), allow(dead_code))]
    pub(crate) fn total_fed(&self) -> u64 {
        self.stats.total_fed
    }

    /// When output was last fed (the bench).
    #[cfg_attr(not(feature = "bench"), allow(dead_code))]
    pub(crate) fn last_fed_at(&self) -> Option<Instant> {
        self.stats.last_fed_at
    }

    /// When output was first fed and when the first frame after that painted
    /// (the bench).
    #[cfg_attr(not(feature = "bench"), allow(dead_code))]
    pub(crate) fn first_content(&self) -> (Option<Instant>, Option<Instant>) {
        (self.stats.first_fed_at, self.stats.first_content_at)
    }

    /// Time spent feeding the emulator since the pane was made (the bench).
    #[cfg_attr(not(feature = "bench"), allow(dead_code))]
    pub(crate) fn feed_time_total(&self) -> Duration {
        self.stats.total_feed_time
    }

    /// Resyncs received since the pane was made (the bench).
    #[cfg_attr(not(feature = "bench"), allow(dead_code))]
    pub(crate) fn resyncs(&self) -> u32 {
        self.stats.resyncs
    }

    pub(crate) fn is_focused(&self) -> bool {
        self.focused
    }

    pub(crate) fn is_live(&self) -> bool {
        self.status == PaneStatus::Live
    }

    pub(crate) fn focus_handle_ref(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub(crate) fn search_open(&self) -> bool {
        self.search.is_some()
    }

    /// Tell the session this pane's size.
    fn report_size(&mut self, size: Size) {
        let Some(io) = self.io.as_ref() else {
            return;
        };
        io.resize(size);
        self.reported_size = Some(size);
        self.asked.retain(|s| *s != size);
        self.asked.push(size);
        // Enough for the answers still on their way.
        let old = self.asked.len().saturating_sub(4);
        self.asked.drain(..old);
    }

    fn note_viewer_size(&mut self, viewer: Size, held: bool, cx: &mut Context<Self>) {
        if self.reported_size == Some(viewer) {
            self.pending_size = None;
            self.resize_task = None;
            return;
        }
        if self.pending_size == Some(viewer) && (held || self.resize_task.is_some()) {
            return;
        }
        if self.io.is_none() {
            return;
        }
        if self.reported_size.is_none() {
            self.report_size(viewer);
            return;
        }
        if held {
            // The window's layout is in motion: keep the latest size, and
            // report the one it settles at.
            self.pending_size = Some(viewer);
            self.resize_task = None;
            return;
        }
        if self.pending_size.is_some() && self.resize_task.is_none() {
            // A hold just lifted: the motion is over, report its size now.
            self.report_size(viewer);
            self.pending_size = None;
            return;
        }
        self.pending_size = Some(viewer);
        let timer = cx.background_executor().timer(RESIZE_DEBOUNCE);
        self.resize_task = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |pane, _| {
                if let Some(size) = pane.pending_size.take() {
                    pane.report_size(size);
                }
                // A claim waiting on the settled size (the window is still
                // active: deactivating drops the wish).
                pane.settle_claim(true, false);
            });
        }));
    }

    // ---- input ----

    fn send_input(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        self.view.on_user_input();
        self.view.clear_selection();
        if let Some(io) = self.io.as_ref() {
            io.input(bytes);
        }
        self.activity(cx);
        cx.notify();
    }

    /// Files dropped on the pane: paste their paths, as a terminal pastes a
    /// dropped file (`rt-drag-and-drop-paste-into-a-review-or-workspace-panel`),
    /// and take keyboard focus so the user can keep typing after the drop.
    /// A Finder drop arrives straight from gpui; an image or file-promise drop
    /// is first written to a file by `crate::drops`, then replayed here.
    ///
    /// A session on another machine has nothing at those paths: what was
    /// dropped is copied there first ([`shelbi_app::drops::send`]), and the
    /// paths it has there are pasted. When it can't be, a note says why and
    /// nothing is pasted.
    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if self.io.is_none() || paths.paths().is_empty() {
            return;
        }
        window.focus(&self.focus_handle, cx);
        let machine = match &self.drops {
            DropRoute::Here => return self.paste(input::dropped_paths_text(paths.paths()), cx),
            DropRoute::Refused(why) => return cx.emit(PaneEvent::Note(why.clone())),
            DropRoute::Far(machine) => machine.clone(),
        };
        let paths = paths.paths().to_vec();
        let send = cx
            .background_executor()
            .spawn(async move { shelbi_app::drops::send(&*machine, &paths) });
        cx.spawn(async move |this, cx| {
            let sent = send.await;
            let _ = this.update(cx, |this, cx| match sent {
                Ok(sent) => {
                    if this.io.is_some() {
                        this.paste(input::dropped_paths_text(&sent.paths), cx);
                    }
                    if let Some(note) = sent.note {
                        cx.emit(PaneEvent::Note(note));
                    }
                }
                Err(why) => cx.emit(PaneEvent::Note(why)),
            });
        })
        .detach();
    }

    /// Where files dropped on the pane go. This machine's session by default:
    /// their paths are pasted as they are.
    pub fn set_drop_route(&mut self, drops: DropRoute) {
        self.drops = drops;
    }

    /// The session runs on `far`'s machine (a remote window's pane):
    /// Cmd+clicked paths open in an editor session there. `None`: this
    /// machine's.
    pub fn set_far_files(&mut self, far: Option<shelbi_app::source::ProjectLink>) {
        self.far = far;
    }

    fn paste(&mut self, text: String, cx: &mut Context<Self>) {
        self.view.on_user_input();
        self.view.clear_selection();
        if let Some(io) = self.io.as_ref() {
            io.paste(text, self.view.emulator().bracketed_paste());
        }
        self.activity(cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        // Escape turns down a program waiting to read the clipboard, unless
        // it is the input method's.
        if ks.key == "escape" && !m.modified() && self.composition.is_none() && self.clipboard.asking() {
            self.deny_read(cx);
            cx.stop_propagation();
            return;
        }
        // The find bar takes its keys first. A composition in progress owns
        // Enter, Escape, and Backspace (the input method handles them).
        if self.search.is_some() && self.composition.is_none() && !m.control && !m.alt {
            if let Some(key) = BarKey::from_key(&ks.key, m.shift, m.platform) {
                self.bar_key(key, cx);
                cx.stop_propagation();
                return;
            }
        }
        // Linux has no Option layer to type through: Alt is always Meta, as in
        // every Linux terminal.
        let meta = m.alt
            && (!crate::keys::MAC || keys::option_is_meta(self.settings.option_as_meta, keys::held_option_sides()));
        match keys::classify(ks, meta) {
            KeyAction::Send(key, mods) => {
                if self.search.is_none() {
                    let bytes = input::encode_key(key, mods, self.view.emulator().key_encoding());
                    self.send_input(bytes, cx);
                }
                // While the find bar is open, keys don't reach the session.
                cx.stop_propagation();
            }
            // Typed text reaches `replace_text_in_range` through the input
            // handler (IME and dead keys compose there).
            KeyAction::Text => {}
            // ⌘C / ⌘V normally arrive as the Edit menu's actions (bound in
            // this element's `Terminal` key context); this is the fallback.
            KeyAction::Copy => {
                self.copy(cx);
                cx.stop_propagation();
            }
            KeyAction::Paste => {
                self.paste_clipboard(window, cx);
                cx.stop_propagation();
            }
            KeyAction::Find => {
                self.open_search(cx);
                cx.stop_propagation();
            }
            KeyAction::Scroll(scroll) => {
                if self.view.scrollback_enabled() {
                    match scroll {
                        keys::ScrollKey::PageUp => self.view.page_up(),
                        keys::ScrollKey::PageDown => self.view.page_down(),
                        keys::ScrollKey::Top => self.view.scroll_to_top(),
                        keys::ScrollKey::Bottom => self.view.scroll_to_bottom(),
                    }
                    cx.notify();
                } else if self.search.is_none() {
                    let enc = self.view.emulator().key_encoding();
                    self.send_input(input::encode_key(scroll.key(), Modifiers::SHIFT, enc), cx);
                }
                cx.stop_propagation();
            }
            KeyAction::Ignore => {}
        }
    }

    /// Edit ▸ Copy: the selection to the clipboard.
    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Edit ▸ Paste: the clipboard's text to the find bar while it is open,
    /// otherwise to the program. A clipboard holding an image and no text (a
    /// screenshot) pastes the image as a file, as a dropped image does: it is
    /// written under the drops folder and its path is pasted
    /// ([`crate::drops::files`]).
    ///
    /// While a program waits to read the clipboard, the paste is the user's
    /// answer to it, and the text goes to that program alone.
    fn paste_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clipboard.asking() {
            self.allow_read(cx);
            return;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if let Some(text) = item.text() {
            match self.search.as_mut() {
                Some(bar) => {
                    if bar.insert(&text) {
                        self.run_search(cx);
                    }
                }
                None => self.paste(text, cx),
            }
            return;
        }
        if self.search.is_some() {
            return;
        }
        let Some(image) = crate::drops::files::clipboard_image(&item) else {
            return;
        };
        let written = cx
            .background_executor()
            .spawn(async move { crate::drops::files::write_image(&image, &crate::drops::files::drops_dir()) });
        cx.spawn_in(window, async move |this, cx| {
            let path = written.await;
            let _ = this.update_in(cx, |this, window, cx| match path {
                Ok(path) => this.drop_paths(&ExternalPaths([path].into_iter().collect()), window, cx),
                Err(e) => cx.emit(PaneEvent::Note(format!("Couldn't paste the image: {e}"))),
            });
        })
        .detach();
    }

    /// Settle what the session's programs asked of the clipboard: only the
    /// focused pane of the active window gets anything.
    fn settle_clipboard(&mut self, cx: &mut Context<Self>) {
        let write = |text: &str| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            Ok(None)
        };
        let Some(decision) = self.clipboard.next(self.focused, write, Ok(())) else { return };
        if let Some(reply) = decision.reply {
            self.answer_clipboard(reply);
        }
        if let Some(toast) = decision.toast {
            cx.emit(PaneEvent::Note(toast.text));
        }
        cx.notify();
    }

    /// Give the waiting program the clipboard's text.
    fn allow_read(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
        if let Some(reply) = self.clipboard.allow(&text) {
            self.answer_clipboard(reply);
            cx.notify();
        }
    }

    /// Turn the waiting program down.
    fn deny_read(&mut self, cx: &mut Context<Self>) {
        if let Some(reply) = self.clipboard.deny() {
            self.answer_clipboard(reply);
            cx.notify();
        }
    }

    fn answer_clipboard(&self, reply: shelbi_proto::ClipboardReply) {
        if let Some(io) = &self.io {
            io.answer_clipboard(reply);
        }
    }

    /// Edit ▸ Select All: everything retained, scrollback included (the
    /// alternate screen has none, so just its grid).
    fn select_all(&mut self, cx: &mut Context<Self>) {
        let size = self.view.emulator().size();
        let history = self.view.emulator().history_len() as i32;
        self.view.begin_selection(SelPoint { line: -history, col: 0 });
        self.view.update_selection(SelPoint {
            line: i32::from(size.rows) - 1,
            col: size.cols.saturating_sub(1),
        });
        cx.notify();
    }

    /// The current non-empty selection's text.
    fn selection_text(&self) -> Option<String> {
        if self.view.selection().is_none_or(|s| s.is_empty()) {
            return None;
        }
        self.view.selection_text().filter(|t| !t.is_empty())
    }

    fn focus_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focus_handle.is_focused(window) && window.is_window_active();
        if focused == self.focused {
            return;
        }
        self.focused = focused;
        if focused {
            self.claim_size();
        }
        if let (Some(io), Some(bytes)) = (
            self.io.as_ref(),
            input::encode_focus(focused, self.view.emulator().focus_reporting()),
        ) {
            io.input(bytes);
        }
        if !focused && self.cmd_down {
            self.cmd_down = false;
            self.hovered_link = None;
        }
        self.activity(cx);
        cx.notify();
    }

    // ---- find bar ----

    /// Open the find bar (or keep it open), seeded with the selection when
    /// it is one line of text.
    fn open_search(&mut self, cx: &mut Context<Self>) {
        if self.search.is_none() {
            let seed = self.selection_text().filter(|t| !t.contains('\n'));
            self.search = Some(SearchBar::new(seed.as_deref()));
            self.composition = None;
            self.run_search(cx);
        }
        cx.notify();
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self.search_refresh = None;
        self.composition = None;
        self.view.clear_search();
        cx.notify();
    }

    /// Search for the bar's query from the newest visible match.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_ref() else {
            return;
        };
        if bar.query().is_empty() {
            self.view.clear_search();
        } else {
            self.view.start_search(bar.query(), bar.case_insensitive());
        }
        cx.notify();
    }

    /// Step to the next older (`older`) or newer match.
    fn step_search(&mut self, older: bool, cx: &mut Context<Self>) {
        if older {
            self.view.search_prev();
        } else {
            self.view.search_next();
        }
        cx.notify();
    }

    fn bar_key(&mut self, key: BarKey, cx: &mut Context<Self>) {
        let Some(bar) = self.search.as_mut() else {
            return;
        };
        match key {
            BarKey::Older => self.step_search(true, cx),
            BarKey::Newer => self.step_search(false, cx),
            BarKey::Backspace => {
                if bar.backspace() {
                    self.run_search(cx);
                }
            }
            BarKey::Clear => {
                if bar.clear() {
                    self.run_search(cx);
                }
            }
            BarKey::Close => self.close_search(cx),
        }
    }

    /// New output while the find bar is open: re-scan soon (debounced).
    fn schedule_search_refresh(&mut self, cx: &mut Context<Self>) {
        if self.search.is_none() || self.search_refresh.is_some() {
            return;
        }
        let timer = cx.background_executor().timer(SEARCH_REFRESH);
        self.search_refresh = Some(cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |pane, cx| {
                pane.search_refresh = None;
                if pane.search.as_ref().is_some_and(|b| !b.query().is_empty()) {
                    pane.view.refresh_search();
                    cx.notify();
                }
            });
        }));
    }

    // ---- mouse (called from the element's window listeners) ----

    /// The viewer cell under `position` and the placement to map it with.
    fn pointer_cell(&self, position: Point<Pixels>) -> Option<(u16, u16, Placement)> {
        let metrics = self.metrics.as_ref()?;
        let g = self.geometry.as_ref()?;
        let (col, row) = metrics.cell_at(position, g.bounds.origin, g.viewer);
        Some((col, row, g.placement))
    }

    /// The link under `position`, if any.
    fn link_at(&self, position: Point<Pixels>) -> Option<Link> {
        let g = self.geometry.as_ref()?;
        if !g.bounds.contains(&position) {
            return None;
        }
        let (col, row, placement) = self.pointer_cell(position)?;
        let point = self.view.viewer_point_to_grid(&placement, col, row)?;
        self.view.link_at(point)
    }

    /// The link under the pointer while Cmd is held.
    fn link_under_pointer(&self) -> Option<Link> {
        if !self.cmd_down {
            return None;
        }
        self.link_at(self.last_pointer?)
    }

    fn update_hovered_link(&mut self, cx: &mut Context<Self>) {
        let link = self.link_under_pointer();
        if link != self.hovered_link {
            self.hovered_link = link;
            cx.notify();
        }
    }

    pub(crate) fn modifiers_changed(&mut self, modifiers: gpui::Modifiers, cx: &mut Context<Self>) {
        let link = crate::keys::link_mod(&modifiers);
        if link != self.cmd_down {
            self.cmd_down = link;
            self.update_hovered_link(cx);
        }
    }

    /// Paint the grid's default background as `surface` (the terminals' own
    /// unless set): a host whose pane sits beside a view on the main area's
    /// canvas (the Orchestrator pane) sets [`TerminalSurface::Canvas`] so no
    /// seam shows between them at any contrast. ANSI colors and the cells a
    /// program colors itself are unchanged.
    pub fn set_surface(&mut self, surface: TerminalSurface) {
        self.surface = surface;
    }

    /// What the grid's default background is.
    #[cfg(test)]
    pub(crate) fn surface(&self) -> TerminalSurface {
        self.surface
    }

    /// Set the padding the pane's host puts around it (the session view's
    /// insets, the Settings preview's), so the scrollbar runs down the
    /// padded area's right edge, over the padding. The grid is unchanged.
    /// Takes effect at the pane's next frame, so a host can set it as it
    /// renders.
    pub fn set_scrollbar_padding(&mut self, padding: scrollbar::Padding) {
        self.scrollbar_padding = padding;
    }

    /// The host's padding the scrollbar overlays (tests).
    #[cfg(test)]
    pub(crate) fn scrollbar_padding(&self) -> scrollbar::Padding {
        self.scrollbar_padding
    }

    /// The scrollbar's opacity in the last frame (tests).
    #[cfg(test)]
    pub(crate) fn scrollbar_opacity(&self) -> f32 {
        self.scrollbar_opacity
    }

    /// The clock the scrollbar's fades read.
    pub(crate) fn scrollbar_clock(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + self.clock_skew;
        #[cfg(not(test))]
        Instant::now()
    }

    /// The scrollbar's rail, when there is a scrollbar: on the normal
    /// screen, with history to scroll.
    fn scrollbar_rail(&self) -> Option<scrollbar::Rail> {
        let g = self.geometry.as_ref()?;
        let emu = self.view.emulator();
        if !self.view.scrollback_enabled() || emu.history_len() == 0 {
            return None;
        }
        Some(scrollbar::Rail::around(
            f32::from(g.bounds.right()),
            f32::from(g.bounds.top()),
            f32::from(g.bounds.bottom()),
            self.scrollbar_padding,
        ))
    }

    /// The strip along the area's right edge where the pointer reveals and
    /// grabs the scrollbar (window coordinates).
    pub(crate) fn scrollbar_track(&self) -> Option<Bounds<Pixels>> {
        Some(bounds_of(self.scrollbar_rail()?.hit()))
    }

    /// The thumb for the current scroll position, along the rail.
    pub(crate) fn scrollbar_thumb(&self) -> Option<scrollbar::Thumb> {
        let rail = self.scrollbar_rail()?;
        let emu = self.view.emulator();
        scrollbar::thumb(
            emu.history_len(),
            self.view.scroll_offset(),
            emu.size().rows as usize,
            rail.length(),
        )
    }

    /// Where the thumb is drawn (window coordinates).
    pub(crate) fn scrollbar_thumb_rect(&self) -> Option<Bounds<Pixels>> {
        let rail = self.scrollbar_rail()?;
        Some(bounds_of(rail.thumb_rect(self.scrollbar_thumb()?)))
    }

    /// What decides whether the scrollbar shows now.
    fn scrollbar_inputs(&self, cx: &App) -> scrollbar::Inputs {
        scrollbar::Inputs {
            always: !scrollbar::overlay(self.settings.scrollbar, scrollbar::SystemScrollbars::overlay(cx)),
            hovered: self.scrollbar_hovered,
            dragging: self.scrollbar_drag.is_some(),
            reduce_motion: cx.reduce_motion(),
        }
    }

    /// The scrollbar's opacity this frame (0 with no scrollbar). A change in
    /// the history or offset since the last frame is a scroll (the wheel,
    /// the keys, the thumb, a search step, output while scrolled back;
    /// output at the live bottom isn't one), which shows an overlay
    /// scrollbar. Asks for frames while it fades, and sets a timer for the
    /// fade out once a scroll's linger runs out.
    pub(crate) fn scrollbar_frame(&mut self, now: Instant, window: &mut Window, cx: &mut Context<Self>) -> f32 {
        let seen = self.scrollbar_rail().map(|_| (self.view.emulator().history_len(), self.view.scroll_offset()));
        if let (Some((history, offset)), Some((was_history, was_offset))) = (seen, self.scrollbar_seen) {
            if offset != was_offset || (offset > 0 && history != was_history) {
                self.scrollbar_visibility.scrolled(now);
            }
        }
        self.scrollbar_seen = seen;
        if seen.is_none() {
            self.scrollbar_opacity = 0.0;
            return 0.0;
        }
        let inputs = self.scrollbar_inputs(cx);
        let shown = self.scrollbar_visibility.frame(now, inputs);
        if shown.animating {
            crate::frame_trace::request(window, "terminal-scrollbar");
        }
        match self.scrollbar_visibility.hide_in(now, inputs) {
            Some(after) if self.scrollbar_hide.as_ref().is_none_or(|(at, _)| *at != now + after) => {
                let timer = cx.background_executor().timer(after);
                let task = cx.spawn(async move |this, cx| {
                    timer.await;
                    let _ = this.update(cx, |this, cx| {
                        this.scrollbar_hide = None;
                        cx.notify();
                    });
                });
                self.scrollbar_hide = Some((now + after, task));
            }
            Some(_) => {}
            None => self.scrollbar_hide = None,
        }
        self.scrollbar_opacity = shown.opacity;
        shown.opacity
    }

    /// The pointer left the window: it's off the scrollbar.
    pub(crate) fn mouse_exited(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.scrollbar_hovered) {
            cx.notify();
        }
    }

    pub(crate) fn scrollbar_active(&self) -> bool {
        self.scrollbar_drag.is_some()
    }

    /// Scroll to exactly `offset` lines above the live bottom.
    fn scroll_to_offset(&mut self, offset: usize, cx: &mut Context<Self>) {
        let current = self.view.scroll_offset();
        if offset > current {
            self.view.scroll_up(offset - current);
        } else if offset < current {
            self.view.scroll_down(current - offset);
        }
        cx.notify();
    }

    /// A press on the scrollbar: grab the thumb, or jump to the press on the
    /// track. Returns whether the scrollbar took it.
    fn scrollbar_press(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let Some(rail) = self.scrollbar_rail() else {
            return false;
        };
        if !rail.hit().contains(f32::from(position.x), f32::from(position.y)) {
            return false;
        }
        let Some(thumb) = self.scrollbar_thumb() else {
            return false;
        };
        let y = rail.along(f32::from(position.y));
        let grab = if y >= thumb.top && y <= thumb.top + thumb.height {
            y - thumb.top
        } else {
            let emu = self.view.emulator();
            let offset = scrollbar::offset_for_track_click(
                y,
                emu.history_len(),
                emu.size().rows as usize,
                rail.length(),
            );
            self.scroll_to_offset(offset, cx);
            thumb.height / 2.0
        };
        self.scrollbar_drag = Some(ScrollbarDrag { grab });
        cx.notify();
        true
    }

    fn scrollbar_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(drag), Some(rail)) = (self.scrollbar_drag, self.scrollbar_rail()) else {
            return;
        };
        let emu = self.view.emulator();
        let offset = scrollbar::offset_for_thumb_top(
            rail.along(f32::from(position.y)) - drag.grab,
            emu.history_len(),
            emu.size().rows as usize,
            rail.length(),
        );
        self.scroll_to_offset(offset, cx);
    }

    pub(crate) fn mouse_down(
        &mut self,
        button: GpuiMouseButton,
        position: Point<Pixels>,
        modifiers: gpui::Modifiers,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.last_pointer = Some(position);
        if button == GpuiMouseButton::Left {
            if self.scrollbar_press(position, cx) {
                return;
            }
            if crate::keys::link_mod(&modifiers) {
                if let Some(link) = self.link_at(position) {
                    #[cfg(feature = "visual-check")]
                    if let Some(sink) = self.link_sink.as_ref() {
                        sink.borrow_mut().push(link.target);
                        return;
                    }
                    if let (Some(far), shelbi_term::links::LinkTarget::Path { path, line, column }) =
                        (self.far.as_ref(), &link.target)
                    {
                        // The path is the far session's: open it there.
                        let file = shelbi_app::far::FarFile::Path {
                            candidates: shelbi_app::far::link_candidates(path, self.cwd.as_deref()),
                            line: *line,
                            column: *column,
                        };
                        let label = crate::views::far_editor::label_of(path);
                        crate::views::far_editor::open_from(far, file, label, cx, |_, e, cx| {
                            cx.emit(PaneEvent::Note(e));
                        });
                        return;
                    }
                    open::open(&link.target, self.cwd.clone(), cx);
                    return;
                }
            }
        }
        let Some(button) = map_button(button) else {
            return;
        };
        if button == MouseButton::Left {
            self.left_down = true;
        } else {
            self.other_down = Some(button);
        }
        self.last_motion_cell = None;
        let clicks = clicks.min(u8::MAX as usize) as u8;
        self.mouse(MouseAction::Press, button, position, modifiers, clicks, cx);
    }

    /// The pointer moved: a drag of the held button, a scrollbar drag, or a
    /// plain move (link hover, and motion for a program that tracks it).
    /// `hovered`: over the grid; `on_edge`: over the scrollbar's strip
    /// (which reaches past the grid into the host's padding).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn mouse_move(
        &mut self,
        position: Point<Pixels>,
        pressed: Option<GpuiMouseButton>,
        modifiers: gpui::Modifiers,
        hovered: bool,
        on_edge: bool,
        cx: &mut Context<Self>,
    ) {
        self.last_pointer = Some(position);
        if self.scrollbar_drag.is_some() {
            self.scrollbar_move(position, cx);
            return;
        }
        let over_scrollbar = (hovered || on_edge) && self.scrollbar_track().is_some_and(|t| t.contains(&position));
        if over_scrollbar != self.scrollbar_hovered {
            self.scrollbar_hovered = over_scrollbar;
            cx.notify();
        }
        match pressed.and_then(map_button) {
            Some(MouseButton::Left) if self.left_down => {
                self.mouse(MouseAction::Drag, MouseButton::Left, position, modifiers, 1, cx);
                self.update_autoscroll(position, modifiers, cx);
            }
            Some(b) if self.other_down == Some(b) => {
                self.mouse(MouseAction::Drag, b, position, modifiers, 1, cx);
            }
            None if hovered => {
                let link = crate::keys::link_mod(&modifiers);
                if self.cmd_down != link {
                    self.cmd_down = link;
                }
                self.update_hovered_link(cx);
                self.mouse(MouseAction::Move, MouseButton::Left, position, modifiers, 1, cx);
            }
            _ => {}
        }
    }

    pub(crate) fn mouse_up(
        &mut self,
        button: GpuiMouseButton,
        position: Point<Pixels>,
        modifiers: gpui::Modifiers,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if button == GpuiMouseButton::Left && self.scrollbar_drag.take().is_some() {
            // Let go wherever the drag took the pointer: off the edge, the
            // scrollbar no longer holds.
            self.scrollbar_hovered = self.scrollbar_track().is_some_and(|t| t.contains(&position));
            cx.notify();
            return;
        }
        let Some(button) = map_button(button) else {
            return;
        };
        if button == MouseButton::Left {
            self.autoscroll = None;
            if !std::mem::take(&mut self.left_down) {
                return;
            }
        } else if self.other_down.take() != Some(button) && !hovered {
            return;
        }
        self.last_motion_cell = None;
        self.mouse(MouseAction::Release, button, position, modifiers, 1, cx);
    }

    /// Start or stop scrolling while a selection drag is held past the top
    /// or bottom of the grid (normal screen only; the selection extends as
    /// the view moves under the pointer).
    fn update_autoscroll(&mut self, position: Point<Pixels>, modifiers: gpui::Modifiers, cx: &mut Context<Self>) {
        let Some(g) = self.geometry.as_ref() else {
            return;
        };
        let up = if position.y < g.bounds.top() {
            Some(true)
        } else if position.y >= g.bounds.bottom() {
            Some(false)
        } else {
            None
        };
        let Some(up) = up.filter(|_| self.gesture.is_selecting() && self.view.scrollback_enabled()) else {
            self.autoscroll = None;
            return;
        };
        if self.autoscroll.as_ref().is_some_and(|(dir, _)| *dir == up) {
            return;
        }
        let executor = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| loop {
            executor.timer(AUTOSCROLL_INTERVAL).await;
            let keep = this
                .update(cx, |pane, cx| {
                    if !pane.left_down || !pane.gesture.is_selecting() {
                        pane.autoscroll = None;
                        return false;
                    }
                    if up {
                        pane.view.scroll_up(1);
                    } else {
                        pane.view.scroll_down(1);
                    }
                    // Extend the selection to the edge row now under the
                    // pointer.
                    if let Some(at) = pane.last_pointer {
                        pane.last_motion_cell = None;
                        pane.mouse(MouseAction::Drag, MouseButton::Left, at, modifiers, 1, cx);
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !keep {
                return;
            }
        });
        self.autoscroll = Some((up, task));
    }

    pub(crate) fn scroll_wheel(
        &mut self,
        delta: ScrollDelta,
        position: Point<Pixels>,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        let Some(metrics) = self.metrics.as_ref() else {
            return;
        };
        let lines = match delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / f32::from(metrics.height),
        };
        self.wheel_carry += lines;
        let whole = self.wheel_carry.trunc();
        self.wheel_carry -= whole;
        let button = if whole > 0.0 {
            MouseButton::WheelUp
        } else {
            MouseButton::WheelDown
        };
        for _ in 0..(whole.abs() as usize).min(100) {
            self.mouse(MouseAction::Press, button, position, modifiers, 1, cx);
        }
    }

    fn mouse(
        &mut self,
        action: MouseAction,
        button: MouseButton,
        position: Point<Pixels>,
        modifiers: gpui::Modifiers,
        clicks: u8,
        cx: &mut Context<Self>,
    ) {
        let Some((col, row, placement)) = self.pointer_cell(position) else {
            return;
        };
        if matches!(action, MouseAction::Drag | MouseAction::Move) {
            // Motion is reported per cell, not per pixel.
            if self.last_motion_cell == Some((col, row)) {
                return;
            }
            self.last_motion_cell = Some((col, row));
        }
        let mods = Modifiers {
            shift: modifiers.shift,
            alt: modifiers.alt,
            ctrl: modifiers.control,
            sup: modifiers.platform,
        };
        let ev = MouseEvent {
            action,
            button,
            col,
            row,
            mods,
        };
        match self.gesture.handle_clicks(&mut self.view, &ev, &placement, clicks) {
            MouseOutcome::Forward(bytes) => {
                if let Some(io) = self.io.as_ref() {
                    io.input(bytes);
                }
            }
            MouseOutcome::Handled => cx.notify(),
            MouseOutcome::Copy(text) => {
                // A finished selection copies, as in the TUI. On Linux it is
                // the primary selection too, for a middle click anywhere.
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                cx.write_to_primary(ClipboardItem::new_string(text.clone()));
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                cx.notify();
            }
            // A middle click the program doesn't take pastes the primary
            // selection, as every Linux terminal does.
            // (gpui has the primary selection only where Linux does.)
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            MouseOutcome::Ignored if action == MouseAction::Press && button == MouseButton::Middle => {
                if let Some(text) = cx.read_from_primary().and_then(|item| item.text()) {
                    if !text.is_empty() && self.search.is_none() {
                        self.paste(text, cx);
                    }
                }
            }
            MouseOutcome::Ignored => {}
        }
    }

    // ---- cursor blink ----

    /// Note input or output: the cursor shows solid and (if the program asked
    /// for a blinking cursor and we're focused) blinks for a while.
    fn activity(&mut self, cx: &mut Context<Self>) {
        self.last_activity = Instant::now();
        self.blink_on = true;
        let wants_blink = self.focused && self.view.emulator().cursor().is_some_and(|c| c.blinking);
        if !wants_blink {
            self.blink_task = None;
            return;
        }
        if self.blink_task.is_some() {
            return;
        }
        let executor = cx.background_executor().clone();
        self.blink_task = Some(cx.spawn(async move |this, cx| loop {
            executor.timer(BLINK_INTERVAL).await;
            let keep = this
                .update(cx, |pane, cx| {
                    if pane.last_activity.elapsed() >= BLINK_IDLE_STOP || !pane.focused {
                        pane.blink_on = true;
                        pane.blink_task = None;
                        cx.notify();
                        return false;
                    }
                    pane.blink_on = !pane.blink_on;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !keep {
                return;
            }
        }));
    }

    // ---- accessibility ----

    /// The visible rows as AccessKit text runs under the pane's `Terminal`
    /// node, with the cursor as the text selection. Built only while an
    /// assistive technology is connected.
    fn a11y_children(&self, window: &Window) -> impl FnOnce(&mut gpui::A11ySubtreeBuilder) + 'static {
        use gpui::accesskit::{Node, Rect, TextPosition, TextSelection};
        let text = self.view.screen_text();
        let scale = window.scale_factor() as f64;
        let rows: Vec<Option<Rect>> = (0..text.rows.len())
            .map(|row| {
                let (m, g) = (self.metrics.as_ref()?, self.geometry.as_ref()?);
                let origin = element::grid_origin(g, m);
                // Rows outside a clipped window have no bounds on screen.
                let shown = (row as u16).checked_sub(g.placement.rows.src_start)?;
                if shown >= g.placement.rows.len {
                    return None;
                }
                let b = m.cell_bounds(origin, 0, shown, g.placement.cols.len);
                Some(Rect {
                    x0: f64::from(f32::from(b.left())) * scale,
                    y0: f64::from(f32::from(b.top())) * scale,
                    x1: f64::from(f32::from(b.right())) * scale,
                    y1: f64::from(f32::from(b.bottom())) * scale,
                })
            })
            .collect();
        move |builder| {
            let last = text.rows.len().saturating_sub(1);
            let mut row_runs = Vec::with_capacity(text.rows.len());
            for (i, row) in text.rows.iter().enumerate() {
                let runs = a11y::row_runs(row, i < last);
                let mut ids = Vec::with_capacity(runs.len());
                for (j, run) in runs.iter().enumerate() {
                    let id = builder.synthetic_node_id((i, j));
                    let mut node = Node::new(Role::TextRun);
                    node.set_value(run.value.clone());
                    node.set_character_lengths(run.character_lengths.clone());
                    node.set_word_starts(run.word_starts.clone());
                    if let Some(Some(bounds)) = rows.get(i) {
                        node.set_bounds(*bounds);
                    }
                    builder.push_child(id, node);
                    ids.push(id);
                }
                row_runs.push((runs, ids));
            }
            if let Some((row, index)) = text.cursor {
                if let Some((runs, ids)) = row_runs.get(row as usize) {
                    let (run, character_index) = a11y::caret(runs, index);
                    let caret = TextPosition {
                        node: ids[run],
                        character_index,
                    };
                    builder.parent_node().set_text_selection(TextSelection {
                        anchor: caret,
                        focus: caret,
                    });
                }
            }
        }
    }
}

fn event_len(ev: &SessionEvent) -> usize {
    match ev {
        SessionEvent::Output { data, .. } => data.len(),
        SessionEvent::Resync { replay, .. } => replay.len(),
        _ => 0,
    }
}

fn map_button(b: GpuiMouseButton) -> Option<MouseButton> {
    match b {
        GpuiMouseButton::Left => Some(MouseButton::Left),
        GpuiMouseButton::Middle => Some(MouseButton::Middle),
        GpuiMouseButton::Right => Some(MouseButton::Right),
        GpuiMouseButton::Navigate(_) => None,
    }
}

/// Yield once to the executor, so a long output flood interleaves with frames
/// and input instead of starving them.
#[derive(Default)]
struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalPane {
    /// The find bar overlay.
    fn render_search_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let bar = self.search.as_ref()?;
        let (text, marked_at) = bar.display();
        let status = bar.status(self.view.search_position());
        let (typed, marked) = match marked_at {
            Some(at) => (text[..at].to_string(), Some(text[at..].to_string())),
            None => (text, None),
        };
        let icon_button = |id: &'static str, icon: Icon, older: Option<bool>, cx: &mut Context<Self>| {
            div()
                .id(id)
                .debug_selector(move || format!("terminal-search-{id}"))
                .p_0p5()
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(theme.background_hover))
                .child(heroicon(icon).text_color(theme.icon))
                .on_click(cx.listener(move |this, _, _, cx| match older {
                    Some(older) => this.step_search(older, cx),
                    None => this.close_search(cx),
                }))
        };
        Some(
            div()
                .id("terminal-search")
                .debug_selector(|| "terminal-search".into())
                .occlude()
                .absolute()
                .top_2()
                .right(px(scrollbar::HIT_WIDTH + 8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .w(px(340.0))
                .px_2()
                .py_1()
                .map(|d| crate::theme::style::popover(d, theme))
                .type_style(Type::Base)
                .child(heroicon(icons::MAGNIFYING_GLASS).text_color(theme.icon))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_color(theme.text_loud)
                        .when(typed.is_empty() && marked.is_none(), |d| {
                            d.child(div().text_color(theme.muted).child("Find"))
                        })
                        .child(typed)
                        .when_some(marked, |d, m| d.child(div().underline().child(m)))
                        .child(div().w(px(2.0)).h(px(16.0)).rounded_full().bg(theme.focus_ring)),
                )
                .child(div().flex_none().type_style(Type::XSmall).text_color(theme.muted).child(status))
                .child(icon_button("older", icons::CHEVRON_UP, Some(true), cx))
                .child(icon_button("newer", icons::CHEVRON_DOWN, Some(false), cx))
                .child(icon_button("close", icons::X_MARK, None, cx)),
        )
    }

    /// The question a program's read of the clipboard waits on, along the
    /// pane's bottom edge.
    fn render_read_prompt(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        use crate::theme::style::{button, ButtonKind, ButtonSize};
        if !self.clipboard.asking() {
            return None;
        }
        let answer = |id: &'static str, label: &'static str, kind, allow: bool, cx: &mut Context<Self>| {
            button(id, label, kind, ButtonSize::Small, false, theme).debug_selector(move || id.into()).on_click(
                cx.listener(move |this, _, window, cx| {
                    match allow {
                        true => this.allow_read(cx),
                        false => this.deny_read(cx),
                    }
                    window.focus(&this.focus_handle, cx);
                }),
            )
        };
        let paste = if crate::keys::MAC { "⌘V" } else { "Ctrl+Shift+V" };
        Some(
            div()
                .id("terminal-clipboard-read")
                .debug_selector(|| "terminal-clipboard-read".into())
                .occlude()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                // Over the grid, so opaque.
                .bg(theme.opaque().sidebar)
                .border_t_1()
                .border_color(theme.divider)
                .type_style(Type::Small)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.0))
                        .text_color(theme.text_loud)
                        .child(READ_PROMPT)
                        .child(div().text_color(theme.muted).child(format!("{paste} allows it, Esc denies it."))),
                )
                .child(answer("clipboard-read-deny", "Deny", ButtonKind::Secondary, false, cx))
                .child(answer("clipboard-read-allow", "Allow", ButtonKind::Primary, true, cx)),
        )
    }

    /// The "Jump to bottom" button while scrolled up.
    fn render_jump_to_bottom(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let offset = self.view.scroll_offset();
        if offset == 0 {
            return None;
        }
        let label = if offset == 1 {
            "1 line below".to_string()
        } else {
            format!("{offset} lines below")
        };
        Some(
            div()
                .id("terminal-jump-to-bottom")
                .debug_selector(|| "terminal-jump-to-bottom".into())
                .occlude()
                .absolute()
                .bottom_3()
                .right(px(scrollbar::HIT_WIDTH + 8.0))
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .map(|d| crate::theme::style::popover(d, theme))
                .type_style(Type::XSmallMedium)
                .text_color(theme.text_loud)
                .cursor_pointer()
                .hover(|s| s.bg(theme.background))
                // The arrow at 16pt beside the X-Small label, centered on it
                // by the row's `items_center`.
                .child(
                    heroicon(icons::ARROW_DOWN_MENU)
                        .text_color(theme.icon)
                        .debug_selector(|| "terminal-jump-to-bottom-arrow".into()),
                )
                .child(div().debug_selector(|| "terminal-jump-to-bottom-label".into()).child(label))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.view.scroll_to_bottom();
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                })),
        )
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let notice = match &self.status {
            PaneStatus::Live => None,
            PaneStatus::Connecting => Some(format!("Connecting to {}…", self.selector)),
            PaneStatus::Exited(how) => Some(format!("{} {how}", self.title())),
            PaneStatus::Failed(why) => Some(why.clone()),
        };
        let a11y = window.is_a11y_active().then(|| self.a11y_children(window));
        let search_bar = self.render_search_bar(&theme, cx);
        let jump = self.render_jump_to_bottom(&theme, cx);
        let read_prompt = self.render_read_prompt(&theme, cx);
        let has_selection = self.view.selection().is_some_and(|s| !s.is_empty());
        div()
            .id("terminal-pane")
            .key_context("Terminal")
            .track_focus(&self.focus_handle)
            .role(Role::Terminal)
            .aria_label(self.title())
            .when_some(a11y, |d, children| d.a11y_synthetic_children(children))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_drop(cx.listener(Self::drop_paths))
            .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, _, cx| {
                this.modifiers_changed(e.modifiers, cx)
            }))
            // The Edit menu: Copy only with a selection (gray otherwise);
            // there is nothing to cut in a terminal.
            .when(has_selection, |d| {
                d.on_action(cx.listener(|this, _: &crate::menus::Copy, _, cx| this.copy(cx)))
            })
            .on_action(cx.listener(|this, _: &crate::menus::Paste, window, cx| this.paste_clipboard(window, cx)))
            .on_action(cx.listener(|this, _: &crate::menus::SelectAll, _, cx| this.select_all(cx)))
            .relative()
            .size_full()
            // The grid's default background: the terminal's own, which the
            // contrast setting doesn't move (the canvas around it may be
            // darker), or the canvas for a pane that shares it.
            .bg(theme.nested(theme.terminal_surface(self.surface)))
            .child(TerminalElement::new(cx.entity()))
            .children(search_bar)
            .children(jump)
            .children(read_prompt)
            .when_some(notice, |pane, notice| {
                pane.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .px_3()
                        .py_1p5()
                        // Over the grid: opaque, so the text under it can't
                        // show through.
                        .bg(theme.opaque().sidebar)
                        .border_t_1()
                        .border_color(theme.divider)
                        .text_color(theme.muted)
                        .type_style(Type::Small)
                        .child(notice),
                )
            })
    }
}

/// The UTF-16 length of `s`.
fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The byte range of UTF-16 range `range` in `s` (clamped).
fn utf16_to_byte_range(s: &str, range: Range<usize>) -> Range<usize> {
    let byte_at = |target: usize| {
        let mut units = 0;
        for (i, c) in s.char_indices() {
            if units >= target {
                return i;
            }
            units += c.len_utf16();
        }
        s.len()
    };
    let start = byte_at(range.start);
    start..byte_at(range.end).max(start)
}

impl EntityInputHandler for TerminalPane {
    /// The input method reads back the composition (the only "document" a
    /// terminal has to offer it).
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.composition.as_ref().map_or("", |c| c.text.as_str());
        let len = utf16_len(text);
        let range = range.start.min(len)..range.end.min(len);
        *adjusted_range = Some(range.clone());
        Some(text[utf16_to_byte_range(text, range)].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = match &self.composition {
            Some(c) => c.selected.clone(),
            None => 0..0,
        };
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.composition.as_ref().map(|c| 0..utf16_len(&c.text))
    }

    /// The input method abandoned the composition (cancel): drop it, send
    /// nothing.
    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.composition = None;
        if let Some(bar) = self.search.as_mut() {
            bar.set_marked(None);
        }
        cx.notify();
    }

    /// Committed text (a typed key, a finished composition, a dead-key
    /// result): to the find bar while it is open, else to the session.
    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composition = None;
        match self.search.as_mut() {
            Some(bar) => {
                if bar.insert(text) {
                    self.run_search(cx);
                }
            }
            None => self.send_input(text.as_bytes().to_vec(), cx),
        }
        cx.notify();
    }

    /// A composition in progress (or a dead key waiting for its letter):
    /// shown at the cursor, sent nowhere until committed.
    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composition = (!new_text.is_empty()).then(|| {
            let len = utf16_len(new_text);
            let selected = new_selected_range
                .map(|r| r.start.min(len)..r.end.min(len))
                .unwrap_or(len..len);
            Composition {
                text: new_text.to_string(),
                selected,
            }
        });
        if let Some(bar) = self.search.as_mut() {
            bar.set_marked(Some(new_text));
        }
        cx.notify();
    }

    /// Where the candidate window goes: under the composition's selected
    /// part, at the cursor cell (or the find bar while it is open).
    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let metrics = self.metrics.as_ref()?;
        if self.search.is_some() {
            // The bar sits at the top right; anchor the candidates there.
            let right = element_bounds.right() - px(scrollbar::HIT_WIDTH + 8.0);
            return Some(Bounds {
                origin: gpui::point(right - px(300.0), element_bounds.top() + px(8.0)),
                size: gpui::size(metrics.width, metrics.height + px(8.0)),
            });
        }
        let g = self.geometry.as_ref()?;
        let cursor = self.view.emulator().cursor()?;
        let origin = element::grid_origin(g, metrics);
        let text = self.composition.as_ref().map_or("", |c| c.text.as_str());
        let prefix = &text[utf16_to_byte_range(text, 0..range_utf16.start)];
        let cells = unicode_width::UnicodeWidthStr::width(prefix) as u16;
        let row = cursor.row.checked_sub(g.placement.rows.src_start)?;
        Some(metrics.cell_bounds(origin, cursor.col.saturating_add(cells), row, 1))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

/// A scrollbar rectangle as gpui bounds.
fn bounds_of(r: scrollbar::Rect) -> Bounds<Pixels> {
    Bounds {
        origin: gpui::point(px(r.x), px(r.y)),
        size: gpui::size(px(r.w), px(r.h)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_ranges_map_to_byte_ranges() {
        let s = "aé漢👍z";
        // UTF-16 units: a(1) é(1) 漢(1) 👍(2) z(1).
        assert_eq!(utf16_len(s), 6);
        assert_eq!(&s[utf16_to_byte_range(s, 0..2)], "aé");
        assert_eq!(&s[utf16_to_byte_range(s, 2..5)], "漢👍");
        assert_eq!(&s[utf16_to_byte_range(s, 5..6)], "z");
        assert_eq!(&s[utf16_to_byte_range(s, 4..99)], "z", "clamped, from inside a pair");
        let past_the_end = 9..12;
        assert_eq!(utf16_to_byte_range(s, past_the_end), s.len()..s.len());
    }

    /// 200 numbered lines: enough history to scroll up through.
    fn history(_size: Size) -> Vec<u8> {
        (0..200).flat_map(|i| format!("line {i}\r\n").into_bytes()).collect()
    }

    #[gpui::test]
    fn the_jump_to_bottom_pill_draws_a_16pt_arrow_centered_on_its_label(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext as _, Entity, Modifiers, VisualTestContext, WindowAppearance};
        use shelbi_state::ThemePreference;

        cx.update(|cx| cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark)));
        let window = cx.update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                cx.new(|cx| TerminalPane::canned("t".into(), history, window, cx))
            })
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let pane = window.root(&mut vcx).unwrap();
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("terminal-jump-to-bottom").is_none(), "no pill at the live bottom");

        pane.update(&mut vcx, |pane, cx| {
            pane.terminal_view_mut().scroll_up(18);
            cx.notify();
        });
        vcx.run_until_parked();
        let arrow = vcx.debug_bounds("terminal-jump-to-bottom-arrow").expect("the pill's arrow");
        let label = vcx.debug_bounds("terminal-jump-to-bottom-label").expect("the pill's label");
        assert_eq!(arrow.size, gpui::size(px(16.0), px(16.0)), "the arrow draws at 16x16");
        assert!(
            (arrow.center().y - label.center().y).abs() < px(0.5),
            "the arrow is centered on the label: {arrow:?} beside {label:?}"
        );

        let focused = |pane: &Entity<TerminalPane>, vcx: &mut VisualTestContext| {
            pane.update_in(vcx, |pane, window, _| pane.focus_handle_ref().is_focused(window))
        };
        assert!(!focused(&pane, &mut vcx), "the terminal starts unfocused");
        let pill = vcx.debug_bounds("terminal-jump-to-bottom").unwrap();
        vcx.simulate_click(pill.center(), Modifiers::default());
        vcx.run_until_parked();
        let offset = pane.update(&mut vcx, |pane, _| pane.terminal_view_mut().scroll_offset());
        assert_eq!(offset, 0, "the pill returns to the live bottom");
        assert!(focused(&pane, &mut vcx), "and refocuses the terminal");
        assert!(vcx.debug_bounds("terminal-jump-to-bottom").is_none(), "the pill goes once at the bottom");
    }
}
