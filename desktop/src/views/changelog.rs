//! The Changelog page: the project's record of what has shipped, as an
//! old-style blog over the shared model (`shelbi_app::changelog`). The TUI
//! draws the same [`ChangelogModel`].
//!
//! The Figma file has the sidebar row (the rocket, ⌘L, in the Navigation
//! component) but no page, so the page follows the app's other views: the
//! Issues Header's 52pt band with its Searchbox at the right, then the
//! entries newest first in one centered column of comfortable measure
//! ([`MEASURE`]). Each entry is its title (`Desktop/Heading`, loud), its
//! date (muted), its description through the app's Markdown renderer
//! (`markdown.rs`), and a chip per link, with a divider between entries.
//! Every link is a chip, so the description is drawn without the list of
//! bare links the changelog template ends it with
//! ([`ChangelogEntryView::prose`]).
//! The band's subtitle is the month of the entry at the top of the view, so
//! the date stays in sight however far down a long entry the reader is.
//!
//! A timeline strip is pinned to the page's left edge (the Figma frame's
//! "Timeline", [`STRIP_INSET`] in from the edge and under the band), a
//! minimap of the whole changelog: a short muted tick per entry on a
//! [`STRIP_PITCH`] pitch, every match and not only the shown pages, and a
//! longer link-blue tick with its name beside it for each of the project's
//! releases (its `releases:` tag glob), between the entries merged before
//! and after it ([`ChangelogModel::strip`]). The entry at the top of the
//! view (the one the band's month follows) draws its tick longer and loud.
//! While the magnifier is on (below) or the pointer is over the strip's
//! column, a label right of the ticks names the entry nearest the
//! pointer's height (its title over its day), gliding up and down with the
//! pointer. Nearest a release it fades out, the release's name being
//! beside its tick already, and back in at the next entry. When the ticks are taller than
//! the room they have, the strip slides up in step with the reader, its
//! last tick reaching the bottom as the last entry's top comes into view
//! ([`changelog::strip_offset`]). Only the ticks in the room are built, so
//! a long changelog stays cheap. A malformed `releases:` block is said over
//! the entries, which still show.
//!
//! The strip answers the pointer like a magnifier: each tick within
//! [`changelog::STRIP_REACH`] of it grows toward it by up to [`TICK_GROW`],
//! the nearest the most ([`changelog::strip_pull`]), every kind of tick in
//! its own color, a release's name riding out at its end. A click on a tick
//! springs its entry to the top of the view (a release's: the entry under
//! it), quickly when it is near and longer the farther it is, never past
//! [`spring::TIME_CAP`], loading the pages it needs, and makes it the
//! current tick (J/K still jump). The wheel over the strip's
//! column (the [`STRIP_CLEAR`] the entries keep from the edge) scrolls the
//! strip, not the entries; while the pointer is there the strip keeps its
//! own offset, and when it leaves the strip springs back to following the
//! reader. The motion is `changelog_strip.rs`'s.
//!
//! Reads never run on the UI thread: a background worker re-reads, through
//! the window's project source, when the changelog directory's stamp changes
//! since the last read (the source's `changelog`), polled on the
//! TUI's 750ms cadence, so an entry the orchestrator adds appears live. The
//! entries are a virtualized `gpui::list` that builds only the ones in
//! view; the model shows [`shelbi_app::changelog::PAGE_SIZE`] at a time and
//! the next page loads when the row under the last entry scrolls into view.
//!
//! Search (⌘F or `/`) narrows to the entries holding every word of the
//! query and highlights the words in the titles and descriptions (and draws
//! a matching link's chip in the Select style).
//!
//! Keys, listed in the footer: ↑/↓ scroll a line, Space / ⇧Space and
//! PgDn/PgUp a page, Home/End (⌘↑/⌘↓) the ends, J/K or ⌥↓/⌥↑ the next and
//! previous entry, ⌘F or `/` search, Esc clear the search.
//!
//! A video in a description plays where it sits on macOS, and is a card that
//! opens it elsewhere (`views::changelog_video`): right after a click on one,
//! Space is its play and pause.
//!
//! Links: an issue chip opens the issue in Shelbi (its detail on the board,
//! [`ChangelogEvent::OpenIssue`]); a PR or URL chip opens the browser. A PR
//! number with no known GitHub repository draws disabled.

use shelbi_app::nav::View;
use shelbi_app::source::{ProjectHandle, ProjectKey};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, prelude::*, px, AnyElement, App, ClickEvent, Context, DispatchPhase, Entity, EventEmitter,
    FocusHandle, Focusable, HighlightStyle, HitboxBehavior, KeyDownEvent, Keystroke, ListOffset,
    MouseExitEvent, MouseMoveEvent, Pixels, ScrollWheelEvent, SharedString, StyledText, Subscription, Task,
    Window,
};
use gpui_kit::base::text::{RangeHighlight, RenderedText, TextViewState};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState};
use shelbi_app::changelog::{
    self, ChangelogAttachment, ChangelogData, ChangelogEntryView, ChangelogLink, ChangelogModel, ImageSource,
    LinkKind, LinkTarget, Release, StripCaption, StripSlot,
};
use shelbi_app::changelog_files::{file_manager, is_program_name, short_name, shown_name, Opening};

use super::activity_list::{FeedList, OVERDRAW};
use super::activity_state::ItemKey;
use super::changelog_strip::{self as strip, Glide, StripLabel, StripMotion};
use super::changelog_video::Videos;
use super::overlay::lightbox::{Lightbox, LightboxImage};
use super::{board_scroll, markdown, version_tag};
use crate::assets::{icons, Icon};
use crate::panes::header::{self, PaneHeader};
use crate::theme::spring;
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// How often the view asks whether the changelog changed (the TUI's
/// cadence). The check is one directory listing, off the UI thread.
const REFRESH_INTERVAL: Duration = Duration::from_millis(750);
/// The least of the search field a narrow pane leaves: its magnifying glass.
const SEARCH_MIN_W: f32 = 32.0;
/// The search field's width.
const SEARCH_W: f32 = 220.0;
/// The column's widest: about 75 characters of `Desktop/Base`, a
/// comfortable measure for reading.
const MEASURE: f32 = 680.0;
/// The room above and below each entry, and either side of the column.
const ENTRY_PAD_Y: f32 = 32.0;
const PAGE_PAD_X: f32 = 32.0;
/// One step of ↑/↓.
const LINE_STEP: f32 = 40.0;
/// How much of the previous page Space leaves in view.
const PAGE_OVERLAP: f32 = 48.0;
/// The key-hint footer's height, its rule included (Activity's).
const FOOTER_H: f32 = 27.0;
/// The most characters of a file's name on its button; its middle goes first.
pub(super) const FILE_NAME_MAX: usize = 48;
/// The timeline strip (the Figma frame's "Timeline"): its inset from the
/// page's left edge and from the top and bottom of the room under the band,
/// and the pitch of its slots (a 1pt tick and 8pt of space).
const STRIP_INSET: f32 = 20.0;
const STRIP_PITCH: f32 = 9.0;
/// The ticks' lengths: an entry's, the current entry's, a release's.
const TICK_W: f32 = 8.0;
const TICK_CURRENT_W: f32 = 12.0;
const TICK_RELEASE_W: f32 = 20.0;
/// How much a tick grows at the most, with the pointer on its end: an
/// entry's to about 24pt, a release's to 36pt.
const TICK_GROW: f32 = 16.0;
/// A slot's click and hover target: as wide as a release's tick grown all
/// the way, so every tick near the pointer is inside its own.
const STRIP_HIT_W: f32 = TICK_RELEASE_W + TICK_GROW;
/// A release's name, this far right of its tick (`Desktop/X-Small`, 16pt
/// tall, centered on the tick).
const RELEASE_LABEL_GAP: f32 = 4.0;
const RELEASE_LABEL_H: f32 = 16.0;
/// How far the release names' layer reaches past the ticks' clip, above
/// and below: half a name, so a name centered on a tick at either edge of
/// the ticks' clip still paints whole.
const RELEASE_LABEL_OVERHANG: f32 = RELEASE_LABEL_H / 2.0;
/// How wide the strip draws (room for a release's name) and how far the
/// column of entries keeps clear of the page's edge, past the ticks.
const STRIP_W: f32 = 160.0 + TICK_GROW;
const STRIP_CLEAR: f32 = 56.0;
// The strip's column (where the wheel scrolls the strip) holds a slot's
// whole target.
const _: () = assert!(STRIP_INSET + STRIP_HIT_W <= STRIP_CLEAR);
// The release names' layer stays inside the body at its top: the ticks'
// clip starts half a slot above the first tick, and the layer half a name
// above that.
const _: () = assert!(STRIP_INSET - STRIP_PITCH / 2.0 - RELEASE_LABEL_OVERHANG >= 0.0);
/// The label naming the slot nearest the pointer: its left edge this far
/// past the end of a tick grown all the way (fixed, so it neither covers a
/// grown tick nor shifts as they grow), its widest (long titles wrap), and
/// its closest to the body's top and foot.
const LABEL_GAP: f32 = 12.0;
const LABEL_X: f32 = STRIP_INSET + STRIP_HIT_W + LABEL_GAP;
const LABEL_MAX_W: f32 = 280.0;
const LABEL_EDGE: f32 = 8.0;
/// An entry's height for the strip's walk to the last entry before the list
/// has measured any, and a version header's.
const ENTRY_H_GUESS: f32 = 240.0;
const VERSION_H_GUESS: f32 = 1.0 + VERSION_RULE_GAP + ButtonSize::Small.height();
/// A version header's tag: its fill and edge, `theme.link` at these
/// alphas, and the room right of its name (the left is the point's).
const VERSION_TAG_FILL: f32 = 0.12;
const VERSION_TAG_EDGE: f32 = 0.4;
const VERSION_TAG_PAD_R: f32 = 10.0;
/// The room between the tag and its date.
const VERSION_DATE_GAP: f32 = 10.0;
/// The room between the rule over a version header and its tag: an
/// entry's, as above the rule (the entry over it) and under the tag (the
/// entry under it), so the tag sits as far from the rule as from the
/// entries it heads.
const VERSION_RULE_GAP: f32 = ENTRY_PAD_Y;
/// The room under a version header when another one follows (an entry has
/// its own room above).
const VERSION_STACK_GAP: f32 = 8.0;

/// What the page asks of the window.
#[derive(Debug, Clone)]
pub enum ChangelogEvent {
    /// Show this issue's detail (on the Issues board).
    OpenIssue(String),
    /// Show this image in the window's lightbox (a click on a figure the
    /// column scaled down).
    /// It carries every image on the page, in order, to step through.
    OpenImage(crate::views::overlay::lightbox::Lightbox),
    /// Show the image menu for this image at `at` in the window (a
    /// right-click on a figure that draws its image).
    ImageMenu {
        source: shelbi_app::changelog::ImageSource,
        at: gpui::Point<Pixels>,
    },
    /// Print this HTML attachment, rendered (its Print… button): the file
    /// here, or on the project's machine to be copied first.
    PrintFile {
        name: String,
        source: shelbi_app::changelog::ImageSource,
    },
}

/// A key the page takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    LineDown,
    LineUp,
    PageDown,
    PageUp,
    Top,
    Bottom,
    NextEntry,
    PreviousEntry,
    Search,
    ClearSearch,
}

/// The page's key for `ks`, if it is one (see the module docs).
pub fn nav_for(ks: &Keystroke) -> Option<Nav> {
    let m = &ks.modifiers;
    let bare = !m.control && !m.alt && !m.platform && !m.function;
    let plain = bare && !m.shift;
    let only_alt = m.alt && !m.control && !m.platform && !m.shift;
    // The app modifier: ⌘, Ctrl+Shift on Linux.
    let only_cmd = crate::keys::is_app(m);
    Some(match ks.key.as_str() {
        "down" if only_alt => Nav::NextEntry,
        "up" if only_alt => Nav::PreviousEntry,
        "down" if only_cmd => Nav::Bottom,
        "up" if only_cmd => Nav::Top,
        "down" if plain => Nav::LineDown,
        "up" if plain => Nav::LineUp,
        "j" if plain => Nav::NextEntry,
        "k" if plain => Nav::PreviousEntry,
        "space" if bare && m.shift => Nav::PageUp,
        "space" if plain => Nav::PageDown,
        "pagedown" if plain => Nav::PageDown,
        "pageup" if plain => Nav::PageUp,
        "home" if plain => Nav::Top,
        "end" if plain => Nav::Bottom,
        "f" if only_cmd => Nav::Search,
        "/" if bare => Nav::Search,
        "escape" if plain => Nav::ClearSearch,
        _ => return None,
    })
}

/// The row to move to from the view's top, `top`, among the rows where
/// each entry's run starts (`starts`, ascending: [`changelog::entry_starts`],
/// an entry's own row or the first version header over it): the next
/// start below the top's row, or the start of the run the top is in (the
/// one before it when the top is already at its start).
pub fn entry_target(top: ListOffset, starts: &[usize], next: bool) -> Option<usize> {
    let at_start = top.offset_in_item <= px(4.0);
    let row = top.item_ix;
    if next {
        starts.iter().copied().find(|&s| s > row)
    } else {
        starts.iter().copied().rev().find(|&s| s < row || (s == row && !at_start))
    }
}

/// One entry's description, rendered by a text view the page keeps so it
/// can highlight the search's words in it.
struct Body {
    state: Entity<TextViewState>,
    /// The Markdown it was given.
    text: String,
    /// The rendered text and query it was last highlighted for.
    searched: Option<(RenderedText, String)>,
    _parsed: Subscription,
}

pub struct ChangelogView {
    model: ChangelogModel,
    focus: FocusHandle,
    needs_focus: bool,
    /// Reads when the changelog changed; `None` when it didn't.
    refresher: shelbi_app::Refresher<Option<ChangelogData>>,
    list: FeedList,
    /// The keys the list last synced to.
    synced: Vec<ItemKey>,
    /// The heights of the list's rows (entries and version headers) as
    /// last laid out, by row, at the list's width `heights_width`: the
    /// strip's walk to the last entry ([`changelog::strip_end`]) estimates
    /// the rest. A row is the strip's slot of the same index.
    heights: HashMap<usize, f32>,
    heights_width: f32,
    /// The room under the band and the reader's progress the strip was last
    /// drawn for: a layout that moves either draws it again.
    strip_drawn: (f32, f32),
    /// How tall the strip last drew and its room, for the wheel over it.
    strip_extent: (f32, f32),
    /// The page body's top-left in the window as last laid out (the
    /// offscreen checks point at the strip from it).
    #[cfg(feature = "visual-check")]
    body_origin: gpui::Point<Pixels>,
    /// Each release name the strip last drew: its slot and its top and
    /// foot down the names' layer, and the layer's and the ticks' clip's
    /// heights (the offscreen checks).
    #[cfg(feature = "visual-check")]
    names_drawn: (Vec<(usize, f32, f32)>, f32, f32),
    /// The span of the strip's ticks in the room as last drawn, from the
    /// page body's top (for whether the pointer is in their reach), or
    /// `None` when the page drew no strip.
    strip_span: Option<(f32, f32)>,
    /// The ticks' pull toward the pointer and the strip's own scroll under
    /// it.
    motion: StripMotion,
    /// The label beside the strip, what it says (kept while it
    /// fades out), and how tall it last laid out.
    label: StripLabel,
    label_caption: Option<StripCaption>,
    label_h: f32,
    /// The row a tick click went to (an entry's, or a release's header):
    /// what the current tick follows until the reader moves (at the list's
    /// end the list stops short of putting it at the top, and it is still
    /// the one picked).
    picked: Option<usize>,
    /// The scroll to a clicked tick's row, while it runs.
    glide: Option<Glide>,
    /// The row a click put at the view's top, until a layout shows it
    /// there: the list may have drawn it lower because the rows under it
    /// didn't fill the view, until the next page loaded.
    landing: Option<usize>,
    /// The strip's clock and the Reduce Motion setting (the window's; see
    /// [`ChangelogView::set_motion`]).
    clock: Rc<dyn Fn() -> Instant>,
    reduce_motion: Rc<dyn Fn() -> bool>,
    bodies: HashMap<String, Body>,
    videos: Entity<Videos>,
    /// The page rendered in the window's frame being drawn
    /// ([`Self::before_draw`], [`Self::after_draw`]).
    rendered: bool,
    /// The band's search field, made on first draw (an input needs the
    /// window).
    search_input: Option<Entity<InputState>>,
    /// A page load asked for by the row under the entries, not yet run.
    loading_more: bool,
    /// An entry to bring into view (the palette's Changelog result) once
    /// it's read.
    reveal: Option<String>,
    /// The set-up screen, while the project has no changelog yet (made on
    /// first draw: its fields need the window).
    setup: Option<Entity<super::changelog_storage::ChangelogStorageView>>,
    /// How the set-up screen asks the project's hub.
    ask: shelbi_app::changelog_storage::Ask,
    /// Read the changelog on the next tick whatever its stamp says (it was
    /// just set up somewhere new).
    force_read: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Why an attachment here didn't open when it was last clicked, by entry
    /// and path.
    unopened: HashMap<(String, String), String>,
    /// Whose changelog it is.
    project: ProjectKey,
    /// Its images and files, when it's on another machine.
    _far: Option<crate::far_files::Using>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

impl EventEmitter<ChangelogEvent> for ChangelogView {}

impl ChangelogView {
    pub fn new(project: &ProjectHandle, cx: &mut Context<Self>) -> Self {
        let source = project.source.clone();
        // The stamp of the last read: the next reads only when it changed.
        let last = Mutex::new(None);
        let force_read = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let forced = force_read.clone();
        let read = move |_| {
            let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
            if forced.swap(false, std::sync::atomic::Ordering::SeqCst) {
                *last = None;
            }
            let data = source.changelog(last.as_ref())?;
            *last = Some(data.stamp);
            Some(data)
        };
        // Tests read inline, on the test's thread: a tick asks for a read
        // and the next folds it in, with no worker thread to wait on.
        #[cfg(not(test))]
        let refresher = shelbi_app::spawn_worker(read);
        #[cfg(test)]
        let refresher = shelbi_app::inline_worker(read);
        refresher.request();
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(REFRESH_INTERVAL).await;
            if this.update(cx, |view, cx| view.tick(cx)).is_err() {
                break;
            }
        });
        let focus = cx.focus_handle();
        let videos = cx.new(|_| Videos::new(focus.clone()));
        ChangelogView {
            model: ChangelogModel::new(),
            focus,
            needs_focus: true,
            refresher,
            list: FeedList::new(),
            synced: Vec::new(),
            heights: HashMap::new(),
            heights_width: 0.0,
            strip_drawn: (0.0, 0.0),
            strip_extent: (0.0, 0.0),
            #[cfg(feature = "visual-check")]
            body_origin: gpui::Point::default(),
            #[cfg(feature = "visual-check")]
            names_drawn: (Vec::new(), 0.0, 0.0),
            strip_span: None,
            motion: StripMotion::default(),
            label: StripLabel::default(),
            label_caption: None,
            label_h: 0.0,
            picked: None,
            glide: None,
            landing: None,
            clock: Rc::new(Instant::now),
            reduce_motion: Rc::new(crate::platform::motion::reduce_motion),
            bodies: HashMap::new(),
            videos,
            rendered: false,
            search_input: None,
            loading_more: false,
            reveal: None,
            setup: None,
            ask: {
                let link = project.link.clone();
                std::sync::Arc::new(move |req| shelbi_app::changelog_storage::ask(&link, req))
            },
            force_read,
            unopened: HashMap::new(),
            project: project.link.key().clone(),
            _far: crate::far_files::using(&project.link, cx),
            _subscriptions: Vec::new(),
            _poll: poll,
        }
    }

    /// Run the strip's eases on `clock`, and drop them while
    /// `reduce_motion` says so (the window's, injectable for tests).
    pub fn set_motion(&mut self, clock: Rc<dyn Fn() -> Instant>, reduce_motion: Rc<dyn Fn() -> bool>) {
        self.clock = clock;
        self.reduce_motion = reduce_motion;
    }

    /// The window is dropping this view (a project switch): stop its
    /// background reads without waiting on one in flight.
    pub fn stop_workers(&mut self) {
        self.refresher.stop_without_waiting();
    }

    /// Whether the window should say when a frame doesn't show the page
    /// ([`Self::before_draw`]): a video was played on it.
    pub fn plays_video(&self, cx: &App) -> bool {
        self.videos.read(cx).is_held()
    }

    /// The window starts a frame, which may show the page or not.
    pub fn before_draw(&mut self) {
        self.rendered = false;
    }

    /// Every view of that frame has rendered: one without the page stops its
    /// videos.
    pub fn after_draw(&mut self, cx: &mut Context<Self>) {
        if !self.rendered {
            self.videos.update(cx, |v, _| v.leave());
        }
    }

    /// The page's videos, for tests to give a fake player.
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn videos(&self) -> &Entity<Videos> {
        &self.videos
    }

    /// Take keyboard focus on the next frame (the window calls this when the
    /// page is shown).
    pub fn request_focus(&mut self) {
        self.needs_focus = true;
    }

    /// Whether the view's own handle has the keys, for the window's tests.
    #[cfg(test)]
    pub(crate) fn has_keys(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// The set-up screen, made on first need. Once the hub has the
    /// changelog set up, the entries are read again at once.
    fn setup_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<super::changelog_storage::ChangelogStorageView> {
        use super::changelog_storage::{ChangelogStorageView, StorageEvent, StorageMode};
        if let Some(view) = &self.setup {
            return view.clone();
        }
        let ask = self.ask.clone();
        let view = cx.new(|cx| ChangelogStorageView::new(StorageMode::SetUp, ask, window, cx));
        self._subscriptions.push(cx.subscribe(&view, |this, _, event: &StorageEvent, cx| match event {
            StorageEvent::Applied => this.read_again(cx),
        }));
        self.setup = Some(view.clone());
        view
    }

    /// Read the changelog again on the next tick, whatever its stamp says.
    pub fn read_again(&mut self, cx: &mut Context<Self>) {
        self.force_read.store(true, std::sync::atomic::Ordering::SeqCst);
        self.refresher.request();
        cx.notify();
    }

    /// The set-up screen, while it shows (a test's).
    #[cfg(test)]
    pub(crate) fn setup(&self) -> Option<Entity<super::changelog_storage::ChangelogStorageView>> {
        self.setup.clone()
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if let Some(Some(data)) = self.refresher.latest() {
            self.model.set_data(data);
            self.unopened.clear();
            self.apply_reveal(cx);
            crate::far_files::recheck(&self.project, cx);
            cx.notify();
        }
        self.refresher.request();
    }

    /// The entry the page is at (the one at the top of the list): what
    /// Print prints here. `None` with no entries shown.
    pub fn current_entry(&self) -> Option<ChangelogEntryView> {
        let rows = self.model.rows();
        let k = changelog::entry_slot(&rows, self.top_row())?;
        match rows.get(k)? {
            StripSlot::Entry { entry, .. } => Some((*entry).clone()),
            StripSlot::Release(_) => None,
        }
    }

    /// The title of [`Self::current_entry`], without cloning the entry
    /// (every frame).
    pub fn current_title(&self) -> Option<String> {
        let rows = self.model.rows();
        let k = changelog::entry_slot(&rows, self.top_row())?;
        match rows.get(k)? {
            StripSlot::Entry { entry, .. } => Some(entry.title.clone()),
            StripSlot::Release(_) => None,
        }
    }

    /// Every entry of the last read, newest first, or `None` before the
    /// first (the palette searches them).
    pub fn entries(&self) -> Option<Vec<ChangelogEntryView>> {
        self.model.data().map(|d| d.entries.clone())
    }

    /// Show entry `id` (the palette's Changelog result): the search
    /// cleared and the entry at the top of the list. Waits for the first
    /// read if it hasn't landed.
    pub fn reveal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_search(window, cx);
        self.reveal = Some(id.to_string());
        self.apply_reveal(cx);
    }

    fn apply_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.reveal.clone() else {
            return;
        };
        if self.model.entry(&id).is_none() {
            return;
        }
        self.reveal = None;
        self.drop_pick();
        let position = |m: &ChangelogModel| m.visible().position(|e| e.id == id);
        while position(&self.model).is_none() && self.model.has_more() {
            self.model.load_more();
        }
        if let Some(ix) = position(&self.model) {
            self.sync_list();
            // The entry's own row, under any version header over it.
            let row = changelog::strip_current(&self.model.rows(), ix).unwrap_or(ix);
            self.list.state.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: Pixels::ZERO,
            });
        }
        cx.notify();
    }

    /// Fold in a read now (the offscreen checks drive the view by hand: their
    /// dispatcher doesn't run the poll timer).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn poll(&mut self, cx: &mut Context<Self>) {
        self.tick(cx);
    }

    /// The page's model, for the offscreen checks.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn model(&self) -> &ChangelogModel {
        &self.model
    }

    /// Type `query` into the search field, as the keyboard would (the
    /// offscreen checks; an input's `set_value` sends no change event).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn search_for(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_search(window, cx);
        if let Some(input) = &self.search_input {
            input.update(cx, |s, cx| s.set_value(query.to_string(), window, cx));
        }
        self.set_query(query.to_string(), cx);
    }

    /// Take a page key, as a key press would (the offscreen checks).
    #[cfg(feature = "visual-check")]
    pub fn press(&mut self, nav: Nav, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(nav, window, cx);
    }

    /// Where in the window to put the pointer to pull on the strip (the
    /// offscreen checks), just right of a tick's end, and the label the
    /// slot under it should show. [`HoverSlot::Release`] picks the release
    /// nearest the middle of the room (no label: its name is beside its
    /// tick); [`HoverSlot::Entry`] picks an entry next to that release, so
    /// the release's tick still pulls out with its name, else the entry
    /// nearest the middle.
    #[cfg(feature = "visual-check")]
    pub fn strip_hover_point(&self, slot: HoverSlot) -> Option<(gpui::Point<Pixels>, Option<StripCaption>)> {
        let (top, bottom) = self.strip_span?;
        let offset = self.motion.drawn();
        let slots = self.model.strip();
        let middle = (top + bottom) / 2.0;
        let y = |k: usize| STRIP_INSET + k as f32 * STRIP_PITCH - offset;
        let in_room = |k: usize| k < slots.len() && (top..=bottom).contains(&y(k));
        let is_release = |k: usize| matches!(slots[k], StripSlot::Release(_));
        let nearest = |release: bool| {
            (0..slots.len())
                .filter(|&k| in_room(k) && is_release(k) == release)
                .min_by(|&a, &b| (y(a) - middle).abs().total_cmp(&(y(b) - middle).abs()))
        };
        let release = nearest(true);
        let k = match slot {
            HoverSlot::Release => release?,
            HoverSlot::Entry => release
                .and_then(|r| [r + 1, r.wrapping_sub(1)].into_iter().find(|&k| in_room(k) && !is_release(k)))
                .or_else(|| nearest(false))?,
        };
        let at = self.body_origin + gpui::point(px(STRIP_INSET + 6.0), px(y(k) + 0.5));
        Some((at, slots[k].caption()))
    }

    /// The first slot's release name, if the strip drew one: whether it
    /// reaches past the ticks' clip (and so needs the names' own layer)
    /// and whether it draws whole in that layer (the offscreen checks).
    #[cfg(feature = "visual-check")]
    pub fn first_release_name(&self) -> Option<(bool, bool)> {
        let (drawn, layer_h, clip_h) = &self.names_drawn;
        let &(_, top, foot) = drawn.iter().find(|(k, ..)| *k == 0)?;
        let past = top < RELEASE_LABEL_OVERHANG || foot > RELEASE_LABEL_OVERHANG + clip_h;
        Some((past, top >= 0.0 && foot <= *layer_h))
    }

    /// What the strip's label says, while it shows (the offscreen checks).
    #[cfg(feature = "visual-check")]
    pub fn strip_label(&self) -> Option<StripCaption> {
        self.label.target().and(self.label_caption.clone())
    }

    /// How many version headers the list has in view (the offscreen
    /// checks).
    #[cfg(feature = "visual-check")]
    pub fn versions_in_view(&self) -> usize {
        let viewport = self.list.state.viewport_bounds();
        self.model
            .rows()
            .iter()
            .enumerate()
            .filter(|(k, row)| {
                matches!(row, StripSlot::Release(_))
                    && self
                        .list
                        .state
                        .bounds_for_item(*k)
                        .is_some_and(|b| b.bottom() > viewport.top() && b.top() < viewport.bottom())
            })
            .count()
    }

    /// The list's top, for the offscreen checks.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn scroll_top(&self) -> ListOffset {
        self.list.state.logical_scroll_top()
    }

    // ---- search -----------------------------------------------------------

    /// The band's search field: typing narrows the entries as it goes.
    fn search_field(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.search_input {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, input, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                let query = input.read(cx).value().to_string();
                this.set_query(query, cx);
            }
        });
        self._subscriptions.push(sub);
        self.search_input = Some(input.clone());
        input
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        if query == self.model.query() {
            return;
        }
        self.model.set_query(query);
        self.drop_pick();
        // A new search reads from the top.
        self.list.state.scroll_to(ListOffset::default());
        let ids: Vec<String> = self.bodies.keys().cloned().collect();
        for id in ids {
            self.highlight_body(&id, cx);
        }
        cx.notify();
    }

    /// Put the keyboard in the search field.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.search_field(window, cx);
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn search_focused(&self, window: &Window, cx: &App) -> bool {
        self.search_input
            .as_ref()
            .is_some_and(|s| s.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Empty the search, leaving the keyboard where it is.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.search_input {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.set_query(String::new(), cx);
    }

    /// Leave the search field for the entries: `clear` empties the search
    /// too (Esc), else it stays (Enter).
    fn leave_search(&mut self, clear: bool, window: &mut Window, cx: &mut Context<Self>) {
        if clear {
            self.clear_search(window, cx);
        }
        self.needs_focus = true;
        cx.notify();
    }

    /// Highlight the query's words in entry `id`'s description, once its
    /// text has rendered (a text view parses off the UI thread) and again
    /// whenever the text or the query changes.
    fn highlight_body(&mut self, id: &str, cx: &mut Context<Self>) {
        let query = self.model.query().to_string();
        let color = Theme::of(cx).search_match;
        let Some(body) = self.bodies.get_mut(id) else {
            return;
        };
        let text = body.state.read(cx).rendered_text();
        if body.searched.as_ref().is_some_and(|(t, q)| *t == text && *q == query) {
            return;
        }
        let ranges = changelog::match_ranges(text.as_str(), &query);
        body.searched = Some((text, query));
        body.state.update(cx, |s, cx| {
            if ranges.is_empty() {
                s.clear_range_highlights(cx);
            } else if s
                .set_range_highlights(ranges.into_iter().map(|r| RangeHighlight::new(r, color)), cx)
                .is_err()
            {
                // The text changed under the search; its next parse
                // searches again.
                s.clear_range_highlights(cx);
            }
        });
    }

    /// Entry `entry`'s description view, made the first time it is drawn.
    /// The lightbox for `clicked`: every image the page's entries (the
    /// ones shown, under a search too) draw as figures, in order, with
    /// `clicked` up. A neighbor's size is the image cache's when it has
    /// decoded it (the lightbox asks again when it's shown, and brings a
    /// remote project's over then), and an image with nothing to draw is
    /// left out.
    fn lightbox_from(&self, clicked: LightboxImage, cx: &mut App) -> Lightbox {
        let mut at = None;
        let mut images = Vec::new();
        for entry in self.model.visible() {
            for (alt, source) in markdown::figure_images(entry.prose(), &entry.images(&self.project)) {
                let source = match source {
                    ImageSource::Missing(_) | ImageSource::Outside | ImageSource::Unavailable => continue,
                    ImageSource::Far(file) if crate::far_files::failed(&file, cx).is_some() => continue,
                    source => crate::far_files::as_copied(source, cx),
                };
                let caption = alt.trim().to_string();
                if at.is_none() && source == clicked.source && caption == clicked.caption {
                    at = Some(images.len());
                    images.push(clicked.clone());
                    continue;
                }
                let (width, height) = markdown::cached_image_size(&source, cx).unwrap_or((0.0, 0.0));
                images.push(LightboxImage { source, width, height, caption });
            }
        }
        match at {
            Some(at) => Lightbox::new(images, at, clicked),
            None => Lightbox::single(clicked),
        }
    }

    fn body_state(&mut self, entry: &ChangelogEntryView, cx: &mut Context<Self>) -> Entity<TextViewState> {
        if let Some(body) = self.bodies.get_mut(&entry.id) {
            if body.text != entry.prose() {
                // The entry was edited on disk: the same view, the new text.
                body.text = entry.prose().to_string();
                body.searched = None;
                let text = body.text.clone();
                body.state.update(cx, |s, cx| s.set_text(&markdown::with_galleries(&text), cx));
            }
            return body.state.clone();
        }
        let text = entry.prose().to_string();
        let state = cx.new(|cx| TextViewState::markdown(&markdown::with_galleries(&text), cx));
        let id = entry.id.clone();
        let parsed = cx.observe(&state, move |this, _, cx| this.highlight_body(&id, cx));
        self.bodies.insert(
            entry.id.clone(),
            Body {
                state: state.clone(),
                text,
                searched: None,
                _parsed: parsed,
            },
        );
        state
    }

    // ---- keys and scrolling -------------------------------------------------

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The search field owns its keys (its Esc and Enter come in as
        // actions, caught in `render_search`).
        if self.search_focused(window, cx) {
            return;
        }
        let nav = nav_for(&ev.keystroke);
        // Right after a click on a video, Space is that video's.
        let toggled = self.videos.update(cx, |v, cx| {
            let space = nav == Some(Nav::PageDown) && ev.keystroke.key == "space";
            // Held down, it does nothing more.
            let toggled = space && if ev.is_held { v.is_armed() } else { v.space(window, cx) };
            if !toggled {
                v.disarm();
            }
            toggled
        });
        if toggled {
            return cx.stop_propagation();
        }
        let Some(nav) = nav else {
            return;
        };
        if nav == Nav::ClearSearch && self.model.query().is_empty() {
            // Nothing to clear: Esc is the window's.
            return;
        }
        cx.stop_propagation();
        self.navigate(nav, window, cx);
    }

    fn navigate(&mut self, nav: Nav, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(nav, Nav::Search | Nav::ClearSearch) {
            // The reader moves on from a picked tick.
            self.drop_pick();
        }
        let list = &self.list.state;
        let page = (list.viewport_bounds().size.height - px(PAGE_OVERLAP)).max(px(LINE_STEP));
        match nav {
            Nav::LineDown => list.scroll_by(px(LINE_STEP)),
            Nav::LineUp => list.scroll_by(px(-LINE_STEP)),
            Nav::PageDown => list.scroll_by(page),
            Nav::PageUp => list.scroll_by(-page),
            Nav::Top => list.scroll_to(ListOffset::default()),
            Nav::Bottom => list.scroll_to_end(),
            Nav::NextEntry | Nav::PreviousEntry => {
                let starts = changelog::entry_starts(&self.model.rows());
                let top = list.logical_scroll_top();
                match entry_target(top, &starts, nav == Nav::NextEntry) {
                    Some(ix) => list.scroll_to(ListOffset {
                        item_ix: ix,
                        offset_in_item: Pixels::ZERO,
                    }),
                    // Past the last entry: its end, and the next page.
                    None if nav == Nav::NextEntry => list.scroll_to_end(),
                    None => list.scroll_to(ListOffset::default()),
                }
            }
            Nav::Search => return self.focus_search(window, cx),
            Nav::ClearSearch => return self.clear_search(window, cx),
        }
        cx.notify();
    }

    /// The row under the entries is in view: show the next page.
    fn load_more(&mut self, cx: &mut Context<Self>) {
        self.loading_more = false;
        if self.model.has_more() {
            self.model.load_more();
            cx.notify();
        }
    }

    /// Tell the list what changed since it last drew: one item per row
    /// ([`ChangelogModel::rows`]: each shown entry by id and content, each
    /// version header by its release), then the row under them.
    fn sync_list(&mut self) {
        let error = self.model.releases_error();
        let has_more = self.model.has_more();
        let rows = self.model.rows();
        let mut keys: Vec<ItemKey> = (0..rows.len())
            .map(|k| {
                let error = error.filter(|_| k == 0);
                let after = after(&rows, k);
                match rows[k] {
                    StripSlot::Entry { entry, .. } => entry_key(entry, error, divided(after, has_more)),
                    StripSlot::Release(release) => ItemKey::of(
                        "changelog-version",
                        (&release.tag, &release.label, release.date, error, before(&rows, k), after),
                    ),
                }
            })
            .collect();
        keys.push(ItemKey::of("changelog-end", (self.model.has_more(), self.model.match_count())));
        if keys != self.synced {
            self.list.sync(&keys);
            let old = std::mem::replace(&mut self.synced, keys);
            // The rows before the one under them (the row whose place a
            // page load takes).
            let (kept, new) = (&old[..old.len().saturating_sub(1)], &self.synced[..self.synced.len() - 1]);
            let appended = kept.len() <= new.len() && kept.iter().zip(new).all(|(a, b)| a.ident == b.ident);
            if appended {
                // A page loaded under the rows: they stay where they were,
                // and so does a click going to one of them. Those that read
                // differently (the last one's divider) are measured again.
                for (k, _) in kept.iter().zip(new).enumerate().filter(|(_, (a, b))| a.content != b.content) {
                    self.heights.remove(&k);
                }
            } else {
                // The positions moved or the entries read differently.
                self.heights.clear();
                self.drop_pick();
            }
        }
    }

    /// Note the heights of the rows the list laid out, from the view's
    /// top down (those above it have no bounds), for the strip.
    fn measure_heights(&mut self) {
        let list = &self.list.state;
        let viewport = list.viewport_bounds();
        let width = viewport.size.width.as_f32();
        if width != self.heights_width {
            self.heights.clear();
            self.heights_width = width;
        }
        let loaded = self.model.rows().len();
        for ix in list.logical_scroll_top().item_ix..loaded {
            let Some(bounds) = list.bounds_for_item(ix) else {
                break;
            };
            self.heights.insert(ix, bounds.size.height.as_f32());
            if bounds.top() > viewport.bottom() {
                break;
            }
        }
    }

    /// The room the strip has under the band: the list's height less the
    /// strip's inset above and below.
    fn strip_room(&self) -> f32 {
        (self.list.state.viewport_bounds().size.height.as_f32() - 2.0 * STRIP_INSET).max(0.0)
    }

    /// The reader's progress through every match
    /// ([`changelog::strip_progress`]): the view's top in rows (a row per
    /// strip slot), against where it is when the last entry's top reaches
    /// the bottom, walked through the rows' measured heights and, where the
    /// list hasn't laid one out (or loaded its page), the average of its
    /// kind.
    fn strip_progress(&self) -> f32 {
        let list = &self.list.state;
        let slots = self.model.strip();
        let loaded = self.model.rows().len();
        let height = self.height_fn(&slots);
        let top = list.logical_scroll_top();
        let top = if top.item_ix >= loaded {
            loaded as f32
        } else {
            top.item_ix as f32 + top.offset_in_item.as_f32() / height(top.item_ix).max(1.0)
        };
        let viewport = list.viewport_bounds().size.height.as_f32();
        changelog::strip_progress(top, changelog::strip_end(slots.len(), viewport, height))
    }

    /// Each row's height as the list last laid it out, else the average of
    /// those of its kind it has (entries and version headers apart; a guess
    /// before it has any). `slots` says each row's kind.
    fn height_fn<'a>(&'a self, slots: &'a [StripSlot<'a>]) -> impl Fn(usize) -> f32 + 'a {
        let is_version = move |k: usize| matches!(slots.get(k), Some(StripSlot::Release(_)));
        let average = |version: bool, guess: f32| {
            let (sum, n) = self
                .heights
                .iter()
                .filter(|(k, _)| is_version(**k) == version)
                .fold((0.0, 0usize), |(sum, n), (_, h)| (sum + h, n + 1));
            if n == 0 {
                guess
            } else {
                sum / n as f32
            }
        };
        let (entry, version) = (average(false, ENTRY_H_GUESS), average(true, VERSION_H_GUESS));
        move |k: usize| {
            self.heights
                .get(&k)
                .copied()
                .unwrap_or(if is_version(k) { version } else { entry })
        }
    }

    fn open_link(&mut self, target: &LinkTarget, cx: &mut Context<Self>) {
        match target {
            LinkTarget::Issue(id) => cx.emit(ChangelogEvent::OpenIssue(id.clone())),
            LinkTarget::Url(url) => cx.open_url(url),
            LinkTarget::Unresolved => {}
        }
    }

    // ---- rendering --------------------------------------------------------

    /// The header: the page's name and the month in view on the left, the
    /// search field on the right.
    fn render_header(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let search = self.render_search(theme, window, cx).into_any_element();
        let mut head = PaneHeader::page(&View::Changelog);
        if let Some(subtitle) = self.subtitle() {
            head = head.left_note(header::note("changelog-subtitle", subtitle, theme));
        }
        head.right(search).render(theme, cx)
    }

    /// After the name: how many entries match a search, else the month of
    /// the entry at the top of the view.
    fn subtitle(&self) -> Option<String> {
        if !self.model.query().trim().is_empty() {
            let (n, total) = (self.model.match_count(), self.model.total());
            return Some(format!("{n} of {total} {}", if total == 1 { "entry" } else { "entries" }));
        }
        let entry = self.model.visible().nth(self.top_entry()).or_else(|| self.model.visible().last())?;
        Some(entry.date.format("%B %Y").to_string())
    }

    /// The header's search field (the Issues Header's): the input inside
    /// [`style::search_box`], `Search` while it is empty, the clear button
    /// while it isn't. Esc clears it and Enter keeps it, both handing the
    /// keyboard back to the entries.
    fn render_search(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.search_field(window, cx);
        let focused = input.read(cx).focus_handle(cx).is_focused(window);
        let empty = self.model.query().is_empty();
        let field = div()
            .debug_selector(|| "changelog-search-field".into())
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .type_style(Type::Small)
            .text_color(theme.foreground)
            .child(
                Input::new(&input)
                    .appearance(false)
                    .px(px(0.0))
                    .py(px(0.0))
                    .h_full()
                    .type_style(Type::Small),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .text_color(theme.form_hint)
                        .child("Search"),
                )
            });
        let focus = input.read(cx).focus_handle(cx);
        let refocus = focus.clone();
        header::gives_way(style::search_box("changelog-search", field, focused, theme), SEARCH_MIN_W)
            .w(px(SEARCH_W))
            .on_click(move |_, window, cx| window.focus(&focus, cx))
            .when(!empty, |d| {
                d.child(style::search_clear("changelog-search-clear", theme).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.clear_search(window, cx);
                        window.focus(&refocus, cx);
                        cx.stop_propagation();
                    },
                )))
            })
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.leave_search(true, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                this.leave_search(false, window, cx);
                cx.stop_propagation();
            }))
    }

    fn render_body(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // No strip until one draws (the placeholders have none).
        self.strip_span = None;
        let placeholder = |text: String| {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(theme.muted)
                .child(text)
                .into_any_element()
        };
        let Some(data) = self.model.data() else {
            return placeholder("Loading…".into());
        };
        if data.not_set_up {
            return self.setup_view(window, cx).into_any_element();
        }
        self.setup = None;
        if let Some(error) = &data.error {
            return placeholder(format!("Couldn't read the changelog: {error}"));
        }
        if self.model.total() == 0 {
            return style::empty_state(
                "changelog-empty",
                "Nothing has shipped yet. As work lands, the orchestrator writes it up here, newest first.",
                None,
                theme,
            )
            .into_any_element();
        }
        if self.model.match_count() == 0 {
            let clear = style::button("changelog-clear-search", "Clear search", ButtonKind::Secondary, ButtonSize::Base, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.clear_search(window, cx)));
            return style::empty_state(
                "changelog-no-match",
                format!("No entries match \u{201c}{}\u{201d}.", self.model.query().trim()),
                Some(clear),
                theme,
            )
            .into_any_element();
        }
        self.sync_list();
        // A glide to a clicked tick's entry: this frame's place, before the
        // list lays out.
        if self.step_glide() {
            crate::frame_trace::request(window, "changelog-glide");
        }
        let list = gpui::list(
            self.list.state.clone(),
            cx.processor(|this, ix: usize, window, cx| this.render_item(ix, window, cx)),
        );
        let (strip, label) = self.render_strip(theme, window, cx);
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(board_scroll::wheel_list(list, &self.list.state).debug_selector(|| "changelog-entries".into()))
            .child(self.strip_wheel(cx))
            .child(strip)
            .child(self.strip_probe(cx))
            .children(label)
            .into_any_element()
    }

    /// The timeline strip, pinned over the list's left edge: only the slots
    /// in its room are built, each a [`STRIP_PITCH`] tall target around its
    /// tick (a click goes to its entry, or a release's header), each tick
    /// grown toward the pointer; a release's name beside its tick takes the
    /// same click. And the label naming the slot nearest the pointer, while
    /// it shows.
    fn render_strip(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> (AnyElement, Option<AnyElement>) {
        self.measure_heights();
        let room = self.strip_room();
        let progress = self.strip_progress();
        self.strip_drawn = (room, progress);
        let now = (self.clock)();
        let slots = self.model.strip();
        // The current tick: the entry at the view's top, or the one the
        // version header there heads (a row is the slot of its index).
        let current = changelog::entry_slot(&slots, self.top_row());
        let length = strip_length(slots.len());
        let follow = changelog::strip_offset(length, room, progress);
        let offset = self.motion.offset(follow, (length - room).max(0.0), now);
        self.motion.drew(offset);
        self.strip_extent = (length, room);
        // The ticks' span down the room, from the body's top.
        let last_y = slots.len().saturating_sub(1) as f32 * STRIP_PITCH - offset;
        let span = (STRIP_INSET, STRIP_INSET + last_y.clamp(0.0, room));
        self.strip_span = Some(span);
        // The strip may have moved under a still pointer, onto a release
        // or off one: the label goes or comes back as it would for a move.
        let target = self.label_target(&slots);
        self.label.point(target, now, (self.reduce_motion)());
        if self.motion.moving(now) || self.label.moving(now) {
            crate::frame_trace::request(window, "changelog-strip");
        }
        // The entry nearest the pointer (among those in the room), named
        // while the label shows; the last one named while it fades.
        if let Some(y) = self.label.target() {
            if let Some(caption) = changelog::slot_at(y, span, offset, STRIP_PITCH, slots.len()).and_then(|k| slots[k].caption()) {
                self.label_caption = Some(caption);
            }
        }
        let label = self.render_label(now, theme, cx);
        let pull = self.motion.pull(now);
        // A slot's tick sits `ix * pitch - offset` down the room; the
        // strip's box starts half a slot above it, so a slot's box starts
        // there too.
        let hit_above = ((STRIP_PITCH - 1.0) / 2.0).floor();
        let first = ((offset / STRIP_PITCH).floor() as usize).saturating_sub(1);
        let last = (((offset + room) / STRIP_PITCH).ceil() as usize + 2).min(slots.len());
        // A release's name is centered on its tick, so near the top or foot
        // of the room it reaches past the ticks' clip: the names draw in a
        // layer of their own that reaches [`RELEASE_LABEL_OVERHANG`] further
        // each way, each while its tick shows.
        let clip_h = room + STRIP_PITCH;
        let mut names: Vec<AnyElement> = Vec::new();
        #[cfg(feature = "visual-check")]
        let mut drawn = Vec::new();
        let ticks: Vec<AnyElement> = (first.min(last)..last)
            .map(|k| {
                let y = k as f32 * STRIP_PITCH - offset;
                let (rest, color, label) = match slots[k] {
                    changelog::StripSlot::Release(r) => {
                        let named = release_named(k, |j| matches!(slots[j], changelog::StripSlot::Release(_))).then(|| (r.label.clone(), r.tag.clone()));
                        (TICK_RELEASE_W, theme.link, named)
                    }
                    _ if Some(k) == current => (TICK_CURRENT_W, theme.text_loud, None),
                    _ => (TICK_W, theme.input_border, None),
                };
                // Pulled from the tick's left end (its line's middle), in
                // the body's space.
                let grow = pull.map_or(0.0, |((x, py), strength)| {
                    let dy = py - (STRIP_INSET + y + 0.5);
                    strength * changelog::strip_pull((x - STRIP_INSET).hypot(dy))
                });
                let width = rest + grow * TICK_GROW;
                let selector = match slots[k] {
                    changelog::StripSlot::Release(r) => format!("changelog-release-{}", r.tag),
                    _ if Some(k) == current => "changelog-tick-current".to_string(),
                    _ => format!("changelog-tick-{k}"),
                };
                let slot_selector = format!("changelog-slot-{k}");
                // The tick's line, down the ticks' clip.
                let line = y + hit_above;
                if let Some((label, tag)) = label.filter(|_| line + 1.0 > 0.0 && line < clip_h) {
                    #[cfg(feature = "visual-check")]
                    {
                        let top = RELEASE_LABEL_OVERHANG + line - RELEASE_LABEL_H / 2.0;
                        drawn.push((k, top, top + RELEASE_LABEL_H));
                    }
                    names.push(
                        div()
                            .id(SharedString::from(format!("changelog-release-name-{k}")))
                            .debug_selector(move || format!("changelog-release-label-{tag}"))
                            .absolute()
                            .left(px(width + RELEASE_LABEL_GAP))
                            .top(px(RELEASE_LABEL_OVERHANG + line - RELEASE_LABEL_H / 2.0))
                            .h(px(RELEASE_LABEL_H))
                            .whitespace_nowrap()
                            .type_style(Type::XSmall)
                            .text_color(theme.link)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick(k, cx)))
                            .child(label)
                            .into_any_element(),
                    );
                }
                div()
                    .id(SharedString::from(format!("changelog-slot-{k}")))
                    .debug_selector(move || slot_selector)
                    .absolute()
                    .left_0()
                    .top(px(y))
                    .w(px(STRIP_HIT_W))
                    .h(px(STRIP_PITCH))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.pick(k, cx)))
                    .child(
                        div()
                            .debug_selector(move || selector)
                            .absolute()
                            .left_0()
                            .top(px(hit_above))
                            .w(px(width))
                            .h(px(1.0))
                            .bg(color),
                    )
                    .into_any_element()
            })
            .collect();
        let strip = div()
            .debug_selector(|| "changelog-strip".into())
            .absolute()
            .left(px(STRIP_INSET))
            .top(px(STRIP_INSET - hit_above))
            .w(px(STRIP_W))
            .h(px(clip_h))
            .overflow_hidden()
            .children(ticks);
        let names = div()
            .debug_selector(|| "changelog-strip-names".into())
            .absolute()
            .left(px(STRIP_INSET))
            .top(px(STRIP_INSET - hit_above - RELEASE_LABEL_OVERHANG))
            .w(px(STRIP_W))
            .h(px(clip_h + 2.0 * RELEASE_LABEL_OVERHANG))
            .overflow_hidden()
            .children(names);
        #[cfg(feature = "visual-check")]
        {
            self.names_drawn = (drawn, clip_h + 2.0 * RELEASE_LABEL_OVERHANG, clip_h);
        }
        // Both over the list's left edge, the names above the ticks.
        let strip = div().absolute().top_0().left_0().size_full().child(strip).child(names).into_any_element();
        (strip, label)
    }

    /// The label naming the slot nearest the pointer, while it shows: a
    /// tooltip's surface right of the strip's grown ticks, its middle at
    /// the label's height and all of it inside the body. It takes no
    /// pointer events (no hitbox), so it never stands between a click and
    /// what's under it.
    fn render_label(&self, now: Instant, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let opacity = self.label.opacity(now);
        if opacity <= 0.0 {
            return None;
        }
        let caption = self.label_caption.clone()?;
        let body = self.list.state.viewport_bounds().size;
        let max_w = LABEL_MAX_W.min(body.width.as_f32() - LABEL_X - LABEL_EDGE).max(0.0);
        let top = changelog::label_top(self.label.y(), self.label_h, LABEL_EDGE, body.height.as_f32() - LABEL_EDGE);
        // How tall it laid out (a long title wraps): placed by it the next
        // frame.
        let this = cx.entity().downgrade();
        let measure = canvas(
            move |bounds, _, cx| {
                let h = bounds.size.height.as_f32();
                let _ = this.update(cx, |this, cx| {
                    if (h - this.label_h).abs() > 0.5 {
                        this.label_h = h;
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        Some(
            style::tooltip_box(theme)
                .debug_selector(|| "changelog-strip-label".into())
                .absolute()
                .left(px(LABEL_X))
                .top(px(top))
                .max_w(px(max_w))
                .opacity(opacity)
                .child(div().debug_selector(|| "changelog-strip-label-title".into()).child(caption.title))
                .child(
                    div()
                        .debug_selector(|| "changelog-strip-label-date".into())
                        .text_color(theme.muted)
                        .child(caption.date),
                )
                .child(measure)
                .into_any_element(),
        )
    }

    /// The strip's column, under its ticks: the wheel over it scrolls the
    /// strip ([`StripMotion::wheel`]), and the list under it never sees it
    /// (its hitbox blocks the list's), whether or not the strip has
    /// anywhere to go.
    fn strip_wheel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let wheel = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::BlockMouse),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |e: &ScrollWheelEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    cx.stop_propagation();
                    // Down the wheel (a negative delta) goes toward the end.
                    let delta = -e.delta.pixel_delta(window.line_height()).y.as_f32();
                    let _ = this.update(cx, |this, cx| this.wheel_strip(delta, cx));
                });
            },
        )
        .size_full();
        div()
            .debug_selector(|| "changelog-strip-column".into())
            .absolute()
            .top_0()
            .left_0()
            .w(px(STRIP_CLEAR))
            .h_full()
            .child(wheel)
    }

    /// After the list lays out: note the room the strip has and the
    /// entries' heights, and draw again if the strip drew for another room
    /// or progress (the first frame, before the list knew its height; a
    /// scroll that measured entries the strip had only estimated). Over the
    /// whole body, it follows the pointer for the strip (on top, so it sees
    /// the pointer over the ticks and the entries both, but under anything
    /// that covers the page).
    fn strip_probe(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let pointer = this.clone();
        canvas(
            move |bounds, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    #[cfg(feature = "visual-check")]
                    {
                        this.body_origin = bounds.origin;
                    }
                    this.measure_heights();
                    if this.settle_glide() {
                        cx.notify();
                    }
                    let now = (this.strip_room(), this.strip_progress());
                    if (now.0 - this.strip_drawn.0).abs() > 0.5 || (now.1 - this.strip_drawn.1).abs() > 1e-4 {
                        cx.notify();
                    }
                });
                window.insert_hitbox(bounds, HitboxBehavior::Normal)
            },
            move |bounds, hitbox, window, _| {
                let exit = pointer.clone();
                let wheel = pointer.clone();
                let over = hitbox.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let at = hitbox.is_hovered(window).then(|| {
                        let p = e.position - bounds.origin;
                        (p.x.as_f32(), p.y.as_f32())
                    });
                    let _ = pointer.update(cx, |this, cx| this.point_at(at, cx));
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = exit.update(cx, |this, cx| this.point_at(None, cx));
                    }
                });
                // The wheel over the entries (the strip's column takes its
                // own first): the reader moves on from a picked tick.
                window.on_mouse_event(move |e: &ScrollWheelEvent, phase, window, cx| {
                    let on_entries = (e.position.x - bounds.origin.x).as_f32() >= STRIP_CLEAR;
                    if phase == DispatchPhase::Capture && on_entries && over.should_handle_scroll(window) {
                        let _ = wheel.update(cx, |this, _| this.drop_pick());
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The pointer moved to `at` on the page's body (`None`: off it).
    fn point_at(&mut self, at: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let near = match (at, self.strip_span) {
            (Some(at), Some(span)) => changelog::within_reach(at, STRIP_INSET, span),
            _ => false,
        };
        // How far the pointer is from the strip's column (the body's full
        // height at its left edge, so only across): it keeps the strip held
        // within [`strip::STRIP_HOLD_REACH`] of it.
        let away = match at {
            Some((x, _)) if self.strip_span.is_some() => (x - STRIP_CLEAR).max(0.0),
            _ => f32::INFINITY,
        };
        let (now, reduce) = ((self.clock)(), (self.reduce_motion)());
        let moved = self.motion.point(at, near, away, now, reduce);
        // The label shows while the ticks pull (the pointer within reach of
        // one, over the column or off it among the entries) or the pointer
        // is over the column, naming the slot they center on: while that's
        // an entry (a release's name is beside its tick).
        let slots = self.model.strip();
        let label = self.label.point(self.label_target(&slots), now, reduce);
        if moved | label {
            cx.notify();
        }
    }

    /// The height the strip's label closes on: the pointer's, where it
    /// names a slot and that slot is an entry ([`changelog::label_target`],
    /// from where the strip last drew).
    fn label_target(&self, slots: &[StripSlot<'_>]) -> Option<f32> {
        let span = self.strip_span?;
        let at = self.motion.named().map(|(_, y)| y);
        changelog::label_target(at, span, self.motion.drawn(), STRIP_PITCH, slots.len(), |k| {
            matches!(slots[k], StripSlot::Entry { .. })
        })
    }

    /// The wheel over the strip's column moved it `delta` toward its end.
    fn wheel_strip(&mut self, delta: f32, cx: &mut Context<Self>) {
        let (length, room) = self.strip_extent;
        if self.motion.wheel(delta, length, room) {
            cx.notify();
        }
    }

    /// Slot `k` was clicked: its row to the top of the view (an entry's,
    /// or a release's version header, the entry it heads under it), past
    /// the shown pages if it is, and the entry's tick the current one. The
    /// list springs there ([`Glide`]: longer the farther it is; mid-glide,
    /// on at the speed it had), or lands at once under Reduce Motion.
    fn pick(&mut self, k: usize, cx: &mut Context<Self>) {
        // The entry whose page holds the row.
        let Some(ix) = changelog::strip_target(&self.model.strip(), k) else {
            return;
        };
        while self.model.visible().count() <= ix && self.model.has_more() {
            self.model.load_more();
        }
        // And the pages under it, as far as the list measures past the
        // view: the row under the entries isn't drawn while the list closes
        // on the row, so the list doesn't stop to load them, nor draw the
        // row lower because the rows under it don't fill the view.
        let viewport = self.list.state.viewport_bounds().size.height.as_f32();
        while self.model.has_more() && self.height_below(k) < viewport + OVERDRAW {
            self.model.load_more();
        }
        self.sync_list();
        // A glide under way hands its speed on to this one.
        let under_way = self.glide.take();
        self.landing = None;
        let top = self.list.state.logical_scroll_top();
        let gap = {
            let slots = self.model.strip();
            let height = self.height_fn(&slots);
            strip::glide_gap((top.item_ix, top.offset_in_item.as_f32()), k, spring::reach(), height)
        };
        if (self.reduce_motion)() || gap.abs() < 0.5 {
            self.land(k);
        } else {
            self.glide = Some(Glide::new(k, gap, (self.clock)(), under_way.as_ref()));
            self.step_glide();
        }
        self.picked = Some(k);
        cx.notify();
    }

    /// Put the list where the running glide is now (or, once it has
    /// landed, its row at the top until a layout shows it there); true
    /// while it runs.
    fn step_glide(&mut self) -> bool {
        if let Some(mut glide) = self.glide {
            let slots = self.model.strip();
            let rows = self.model.rows().len();
            let Some(before) = glide.step((self.clock)()) else {
                self.glide = None;
                self.land(glide.target);
                return false;
            };
            let (ix, into) = strip::glide_top(glide.target, before, rows, self.height_fn(&slots));
            self.glide = Some(glide);
            self.list.state.scroll_to(ListOffset {
                item_ix: ix,
                offset_in_item: px(into),
            });
            return true;
        }
        if let Some(k) = self.landing {
            self.land(k);
        }
        false
    }

    /// Row `k` to the view's top, until a layout shows it there.
    fn land(&mut self, k: usize) {
        self.landing = Some(k);
        self.list.state.scroll_to(ListOffset {
            item_ix: k,
            offset_in_item: Pixels::ZERO,
        });
    }

    /// After the list lays out: tell a running glide where its row really
    /// is (true when that moves it), and let go of a landed row once it is
    /// at the top, or there are no more pages to fill the view under it.
    fn settle_glide(&mut self) -> bool {
        let list = &self.list.state;
        let viewport = list.viewport_bounds();
        let top = viewport.top();
        if let Some(glide) = self.glide.as_mut() {
            // Only a row in the view: the list laid out every row over it
            // this frame (past it, it may add up heights it last had).
            let at = list.logical_scroll_top();
            let actual = (glide.target >= at.item_ix)
                .then(|| list.bounds_for_item(glide.target))
                .flatten()
                .filter(|b| b.top() < viewport.bottom())
                .map(|b| (b.top() - top).as_f32());
            return actual.is_some_and(|actual| glide.correct(actual));
        }
        if let Some(k) = self.landing {
            let landed = list.bounds_for_item(k).is_some_and(|b| (b.top() - top).abs() < px(0.5));
            if landed || !self.model.has_more() {
                self.landing = None;
            }
        }
        false
    }

    /// How tall the loaded rows from `k` down are, where laid out, else
    /// estimated.
    fn height_below(&self, k: usize) -> f32 {
        let rows = self.model.rows();
        let height = self.height_fn(&rows);
        (k..rows.len()).map(height).sum()
    }

    /// The reader moved on: the picked tick is no longer the current one,
    /// and a glide to it stops where it is.
    fn drop_pick(&mut self) {
        self.picked = None;
        self.glide = None;
        self.landing = None;
    }

    /// The row the page is at: the one a tick click picked until the
    /// reader moves on, else the one at the view's top (never past the last
    /// row: the one under the entries isn't).
    fn top_row(&self) -> usize {
        let loaded = self.model.rows().len();
        match self.picked {
            Some(k) if k < loaded => k,
            _ => self.list.state.logical_scroll_top().item_ix.min(loaded.saturating_sub(1)),
        }
    }

    /// The entry the page is at, by position among the shown ones: the
    /// one at [`Self::top_row`], or the one under the version header there
    /// (the band's month and the strip's current tick follow it).
    fn top_entry(&self) -> usize {
        let rows = self.model.rows();
        match changelog::entry_slot(&rows, self.top_row()).map(|k| rows[k]) {
            Some(StripSlot::Entry { ix, .. }) => ix,
            _ => 0,
        }
    }

    /// Item `k`: a row ([`ChangelogModel::rows`]: an entry or a version
    /// header), or the row under them, in the centered column (kept clear
    /// of the timeline strip when the page is narrow).
    fn render_item(&mut self, k: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let has_more = self.model.has_more();
        let (row, before, after) = {
            let rows = self.model.rows();
            let row = rows.get(k).map(|row| match *row {
                StripSlot::Entry { ix, entry } => Ok((ix, entry.clone())),
                StripSlot::Release(release) => Err(release.clone()),
            });
            (row, before(&rows, k), after(&rows, k))
        };
        let error = (k == 0).then(|| self.model.releases_error().map(str::to_string)).flatten();
        let inner = match row {
            Some(row) => {
                let body = match row {
                    Ok((ix, entry)) => self.render_entry(ix, &entry, divided(after, has_more), &theme, cx).into_any_element(),
                    Err(release) => render_version(&release, before, after, &theme),
                };
                div()
                    .flex()
                    .flex_col()
                    .when_some(error, |d, error| d.child(release_error(&error, &theme)))
                    .child(body)
                    .into_any_element()
            }
            None => {
                if has_more && !self.loading_more {
                    // In view (or nearly): the next page, after this frame.
                    self.loading_more = true;
                    cx.defer_in(window, |this, _, cx| this.load_more(cx));
                }
                self.render_end(&theme).into_any_element()
            }
        };
        // The column centered between the page's padding, its left side
        // never nearer the edge than the strip's clearance.
        div()
            .w_full()
            .flex()
            .flex_row()
            .px(px(PAGE_PAD_X))
            .child(div().flex_1().min_w(px(STRIP_CLEAR - PAGE_PAD_X)))
            .child(div().flex_shrink_1().min_w_0().w(px(MEASURE)).child(inner))
            .child(div().flex_1())
            .into_any_element()
    }

    /// Entry `ix`: its title, date, description, files and links, over a
    /// divider when `divided`.
    fn render_entry(
        &mut self,
        ix: usize,
        entry: &ChangelogEntryView,
        divided: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query = self.model.query().to_string();
        let highlight = HighlightStyle {
            background_color: Some(theme.search_match),
            ..Default::default()
        };
        let title_marks: Vec<(Range<usize>, HighlightStyle)> = changelog::match_ranges(&entry.title, &query)
            .into_iter()
            .map(|r| (r, highlight))
            .collect();
        let body = (!entry.prose().is_empty()).then(|| {
            let state = self.body_state(entry, cx);
            let page = cx.entity().downgrade();
            let open: markdown::OnImage = std::sync::Arc::new(move |action, _, cx| {
                let _ = page.update(cx, |page, cx| {
                    let event = match action {
                        markdown::ImageAction::Open { image, from } => {
                            ChangelogEvent::OpenImage(page.lightbox_from(image, cx).growing_from(from))
                        }
                        markdown::ImageAction::Menu { source, at } => ChangelogEvent::ImageMenu { source, at },
                    };
                    cx.emit(event);
                });
            });
            markdown::body_with_state(&state, theme, Some(entry.images(&self.project)), Some(open), Some(&self.videos))
        });
        let files: Vec<AnyElement> = entry
            .listed_attachments()
            .enumerate()
            .map(|(fi, file)| self.render_attachment(ix, fi, entry, file, theme, cx))
            .collect();
        let chips: Vec<AnyElement> = entry
            .links
            .iter()
            .enumerate()
            .map(|(li, link)| self.render_chip(ix, li, link, &query, theme, cx))
            .collect();
        let id = entry.id.clone();
        div()
            .id(SharedString::from(format!("changelog-entry-{id}")))
            .debug_selector(move || format!("changelog-entry-{id}"))
            .flex()
            .flex_col()
            .py(px(ENTRY_PAD_Y))
            .when(divided, |d| d.border_b_1().border_color(theme.divider))
            .child(
                div()
                    .type_style(Type::Heading)
                    .text_color(theme.text_loud)
                    .child(StyledText::new(entry.title.clone()).with_highlights(title_marks)),
            )
            .child(
                div()
                    .mt(px(4.0))
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(entry.date_label()),
            )
            .when_some(body, |d, body| d.child(div().mt(px(16.0)).type_style(Type::Base).child(body)))
            .when(!files.is_empty(), |d| {
                d.child(
                    div()
                        .mt(px(16.0))
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.0))
                        .child(div().type_style(Type::Small).text_color(theme.muted).child("Attachments"))
                        .children(files),
                )
            })
            .when(!chips.is_empty(), |d| {
                d.child(div().mt(px(16.0)).flex().flex_row().flex_wrap().gap(px(6.0)).children(chips))
            })
    }

    /// A link's chip: the Button at Small with the link kind's icon. One
    /// whose label holds a searched word draws in the Select style; a PR
    /// with nowhere to go draws disabled.
    fn render_chip(
        &self,
        ix: usize,
        li: usize,
        link: &ChangelogLink,
        query: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("changelog-link-{ix}-{li}");
        let content = ButtonContent::label(link.label.clone()).left(link_icon(link.kind));
        if link.target == LinkTarget::Unresolved {
            return style::disabled_content_button(id, content, ButtonKind::Secondary, ButtonSize::Small, theme)
                .tooltip(style::tooltip("No GitHub repository is known for this project"))
                .into_any_element();
        }
        let kind = if changelog::match_ranges(&link.label, query).is_empty() {
            ButtonKind::Secondary
        } else {
            ButtonKind::Select
        };
        let target = link.target.clone();
        let tip = match &link.target {
            LinkTarget::Issue(_) => "Open the issue".to_string(),
            LinkTarget::Url(url) => url.clone(),
            LinkTarget::Unresolved => String::new(),
        };
        style::content_button(id, content, kind, ButtonSize::Small, false, theme)
            .tooltip(style::tooltip(tip))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_link(&target, cx)))
            .into_any_element()
    }

    /// An attachment's row: the Button at Small with the document icon and
    /// the file's name, its size beside it in the muted role. A click opens
    /// the file with the system opener, or shows a program in its folder
    /// ([`Opening`]); in a remote window it's copied here first. The row says
    /// so, or why the file didn't open.
    fn render_attachment(
        &self,
        ix: usize,
        fi: usize,
        entry: &ChangelogEntryView,
        file: &ChangelogAttachment,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = format!("changelog-file-{ix}-{fi}");
        let content = ButtonContent::label(short_name(&file.name, FILE_NAME_MAX, |_| 1)).left(icons::DOCUMENT_TEXT);
        let note;
        let button = match entry.dir.clone() {
            Some(dir) => {
                let (key, path) = ((entry.id.clone(), file.path.clone()), file.path.clone());
                note = self.unopened.get(&key).cloned();
                style::content_button(id, content, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                    .tooltip(style::tooltip(shown_name(&dir.join(&path).display().to_string())))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        match Opening::in_changelog(&dir, &path) {
                            Ok(opening) => {
                                this.unopened.remove(&key);
                                carry_out(opening, cx);
                            }
                            Err(why) => {
                                this.unopened.insert(key.clone(), why);
                            }
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            }
            None => {
                let far = entry.far_attachment(&self.project, file);
                note = crate::far_files::note(&far, cx);
                let host = shelbi_app::remote_window::bare_host(self.project.host().unwrap_or_default());
                let then = if is_program_name(&file.name) {
                    format!("show it in {}", file_manager())
                } else {
                    "open it".to_string()
                };
                style::content_button(id, content, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                    .tooltip(style::tooltip(format!("Copy it from {host} and {then}")))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let view = cx.entity_id();
                        crate::far_files::open(&far, view, |path, cx| open_file(&path, cx), cx);
                    }))
                    .into_any_element()
            }
        };
        let note = note.unwrap_or_else(|| file.size_label());
        let said = note.clone();
        // An HTML file prints rendered (`print-documents`): from here, or
        // copied from the project's machine first.
        let print = shelbi_app::print::is_html_name(&file.name).then(|| {
            let source = match &entry.dir {
                Some(_) => entry.image_source(&file.path),
                None => shelbi_app::changelog::ImageSource::Far(entry.far_attachment(&self.project, file)),
            };
            let name = file.name.clone();
            style::content_button(
                format!("changelog-file-print-{ix}-{fi}"),
                ButtonContent::label("Print\u{2026}"),
                ButtonKind::Ghost,
                ButtonSize::Small,
                false,
                theme,
            )
            .tooltip(style::tooltip(format!("Print {name} as it shows in a browser")))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(ChangelogEvent::PrintFile { name: name.clone(), source: source.clone() });
            }))
        });
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(button)
            .children(print)
            .child(
                div()
                    .debug_selector(move || format!("changelog-file-note: {said}"))
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(note),
            )
            .into_any_element()
    }

    /// Under the entries: the next page on its way, or where the log starts.
    fn render_end(&self, theme: &Theme) -> impl IntoElement {
        let total = self.model.match_count();
        let text = if self.model.has_more() {
            "Loading more…".to_string()
        } else if total == 1 {
            "That\u{2019}s the whole changelog: 1 entry".to_string()
        } else if self.model.query().trim().is_empty() {
            format!("That\u{2019}s the whole changelog: {total} entries")
        } else {
            format!("{total} entries match")
        };
        div()
            .debug_selector(|| "changelog-end".into())
            .py(px(ENTRY_PAD_Y))
            .type_style(Type::XSmall)
            .text_color(theme.muted)
            .child(text)
    }

    fn render_footer(&self, theme: &Theme) -> impl IntoElement {
        let hints = footer_hints();
        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .h(px(FOOTER_H))
            .px_4()
            .border_t_1()
            .border_color(theme.divider)
            .type_style(Type::XSmall)
            .text_color(theme.muted)
            .child(div().flex_1().truncate().child(hints))
    }
}

/// The footer's key hints, each chord as this platform writes it: ⌥↓ and
/// ⌘F on macOS, Alt+Down and Ctrl+Shift+F on Linux.
fn footer_hints() -> String {
    let label = |spec: &str| {
        crate::keys::chord_label(&shelbi_state::keymap::KeyChord::parse(spec).expect("a footer chord"))
    };
    format!(
        "\u{2191}/\u{2193} scroll   space page   j/k or {}/{} next/previous entry   home/end top/bottom   {} search   esc clear",
        label("alt-down"),
        label("alt-up"),
        crate::keys::app_label("super-f"),
    )
}

/// A link kind's chip icon: the Issues view's stack for an issue, the
/// Figma file's pull-request drawing for a PR, the globe for any other URL.
pub fn link_icon(kind: LinkKind) -> Icon {
    match kind {
        LinkKind::Issue => icons::RECTANGLE_STACK,
        LinkKind::Pr => icons::PULL_REQUEST,
        LinkKind::Url => icons::GLOBE_ALT,
    }
}

/// Open the changelog's file at `path`, or a copy of one, as its button does.
pub(super) fn open_file(path: &std::path::Path, cx: &mut App) {
    carry_out(Opening::of(path), cx);
}

/// Open a file with the system opener, or show it in the file manager. A test
/// records it instead.
fn carry_out(opening: Opening, cx: &mut App) {
    #[cfg(test)]
    {
        let _ = cx;
        let (files, path) = match opening {
            Opening::Open(path) => (&tests::OPENED_FILES, path),
            Opening::Reveal(path) => (&tests::REVEALED_FILES, path),
        };
        files.with(|o| o.borrow_mut().push(path));
    }
    #[cfg(not(test))]
    match opening {
        Opening::Open(path) => cx.open_with_system(&path),
        Opening::Reveal(path) => cx.reveal_path(&path),
    }
}

/// An entry's list key: its id, and what it reads (an edited entry is
/// re-measured in place), with the releases' error over the first and
/// whether it draws its divider.
fn entry_key(entry: &ChangelogEntryView, error: Option<&str>, divided: bool) -> ItemKey {
    let ident = ItemKey::of("changelog-entry", &entry.id).ident;
    let content = ItemKey::of(
        "changelog-entry",
        (&entry.title, &entry.description, entry.links.len(), entry.attachments.len(), error, divided),
    )
    .content;
    ItemKey { ident, content }
}

/// What comes after a row in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum After {
    Entry,
    Version,
    /// No row (yet): the row under the entries.
    End,
}

/// What comes before a version header in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Before {
    /// Nothing: it heads the list.
    Top,
    Entry,
    /// Another version header, with no entry between: they stack under
    /// one rule.
    Version,
}

/// What comes before row `k` of `rows`.
fn before(rows: &[StripSlot<'_>], k: usize) -> Before {
    match k.checked_sub(1).map(|j| &rows[j]) {
        None => Before::Top,
        Some(StripSlot::Entry { .. }) => Before::Entry,
        Some(StripSlot::Release(_)) => Before::Version,
    }
}

/// What follows row `k` of `rows`.
fn after(rows: &[StripSlot<'_>], k: usize) -> After {
    match rows.get(k + 1) {
        Some(StripSlot::Entry { .. }) => After::Entry,
        Some(StripSlot::Release(_)) => After::Version,
        None => After::End,
    }
}

/// Whether an entry draws the divider under it: between it and the next
/// entry, and over the row under them while more pages are to come. A
/// version header under it draws its own rule in the divider's place, so
/// there is never a double line.
fn divided(after: After, has_more: bool) -> bool {
    match after {
        After::Entry => true,
        After::Version => false,
        After::End => has_more,
    }
}

/// A release's version header between the entries around it: a rule
/// across the column, the entry divider's, then a tag and the day it was
/// tagged. The tag is a shipping tag's outline ([`version_tag`]: a point on
/// the left, its edges at 45°, with a hole punched near it) in the strip's
/// release color, a faint fill and a stronger edge, holding the release's
/// name in a link chip's type, at a link chip's height; the day sits beside
/// it, spelled out and muted as an entry's date line is. Nothing follows
/// them on their line.
///
/// The rule takes the divider's place (the entry above draws none), with
/// an entry's room over it and [`VERSION_RULE_GAP`] under it, as much as
/// the entry under the tag has over its title: the header heads the
/// entries under it. The first row keeps an entry's room above its rule,
/// clear of the band. The tag's tooltip spells the day out, with the git
/// tag when the name reads otherwise ([`changelog::release_tooltip`]).
///
/// Each release is its own row (a row per strip slot), so releases with no
/// entry between them stack one tag under another, [`VERSION_STACK_GAP`]
/// apart, under the first one's rule.
fn render_version(release: &Release, before: Before, after: After, theme: &Theme) -> AnyElement {
    let size = ButtonSize::Small;
    let tag = &release.tag;
    let selector = |part: &str| {
        let s = format!("changelog-version-{part}{tag}");
        move || s.clone()
    };
    let label = div()
        .id(SharedString::from(format!("changelog-version-tag-{tag}")))
        .debug_selector(selector("label-"))
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h(px(size.height()))
        .pl(px(version_tag::text_x(size.height())))
        .pr(px(VERSION_TAG_PAD_R))
        .type_style(size.text())
        .text_color(theme.link)
        .child(version_tag::tag_shape(
            theme.link.opacity(VERSION_TAG_FILL),
            theme.link.opacity(VERSION_TAG_EDGE),
        ))
        .child(div().whitespace_nowrap().child(release.label.clone()))
        .tooltip(style::tooltip(changelog::release_tooltip(release)));
    let ruled = before != Before::Version;
    div()
        .debug_selector(selector(""))
        .flex()
        .flex_col()
        .when(before == Before::Top, |d| d.pt(px(ENTRY_PAD_Y)))
        .when(after == After::Version, |d| d.pb(px(VERSION_STACK_GAP)))
        .when(ruled, |d| {
            d.child(
                div()
                    .debug_selector(selector("rule-"))
                    .w_full()
                    .h(px(1.0))
                    .mb(px(VERSION_RULE_GAP))
                    .bg(theme.divider),
            )
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .child(label)
                .child(
                    div()
                        .debug_selector(selector("day-"))
                        .flex_none()
                        .ml(px(VERSION_DATE_GAP))
                        .whitespace_nowrap()
                        .type_style(Type::Small)
                        .text_color(theme.muted)
                        .child(changelog::release_date(release)),
                ),
        )
        .into_any_element()
}

/// Whether the release at slot `k` draws its name beside its tick: every
/// other one of releases in adjacent slots (the first, the third, ...), as
/// a name is taller than the pitch and two in a row would print over each
/// other. The label by the pointer still names each.
fn release_named(k: usize, is_release: impl Fn(usize) -> bool) -> bool {
    let run = (0..=k).rev().take_while(|&j| is_release(j)).count();
    run % 2 == 1
}

/// How tall the strip's `slots` stand, from the first tick's top to the
/// last one's foot.
fn strip_length(slots: usize) -> f32 {
    match slots {
        0 => 0.0,
        n => (n - 1) as f32 * STRIP_PITCH + 1.0,
    }
}

/// Why the releases couldn't be read, over the entries (a malformed
/// `releases:` block): the page still shows everything else.
fn release_error(error: &str, theme: &Theme) -> AnyElement {
    div()
        .debug_selector(|| "changelog-releases-error".into())
        .pt(px(ENTRY_PAD_Y))
        .type_style(Type::Small)
        .text_color(theme.warning)
        .child(format!("Couldn\u{2019}t read the releases: {error}"))
        .into_any_element()
}

impl Render for ChangelogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_focus {
            self.needs_focus = false;
            window.focus(&self.focus, cx);
        }
        self.rendered = true;
        let theme = Theme::of(cx);
        let header = self.render_header(&theme, window, cx);
        let body = self.render_body(&theme, window, cx);
        div()
            .id("changelog")
            .track_focus(&self.focus)
            .key_context("Changelog")
            .on_key_down(cx.listener(Self::on_key))
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.videos.update(cx, |v, _| v.disarm())))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(theme.nested(theme.canvas))
            .type_style(Type::Base)
            .text_color(theme.foreground)
            .child(header)
            .child(body)
            .child(self.render_footer(&theme))
    }
}

/// Which kind of slot [`ChangelogView::strip_hover_point`] points at (the
/// offscreen checks).
#[cfg(feature = "visual-check")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoverSlot {
    /// An entry, beside a release when one is in the room.
    Entry,
    /// The release nearest the middle of the room.
    Release,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::{point, size, Bounds, TestAppContext, VisualTestContext};
    use shelbi_state::changelog::{add_entry, NewEntry, PrRef};

    thread_local! {
        /// The files [`carry_out`] was asked to open.
        pub(crate) static OPENED_FILES: std::cell::RefCell<Vec<std::path::PathBuf>> =
            const { std::cell::RefCell::new(Vec::new()) };
        /// The files it was asked to show in the file manager.
        pub(crate) static REVEALED_FILES: std::cell::RefCell<Vec<std::path::PathBuf>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn nav(spec: &str) -> Option<Nav> {
        nav_for(&Keystroke::parse(&crate::keys::test_keys::app_spec(spec)).unwrap())
    }

    #[test]
    fn the_footer_names_this_platforms_chords() {
        let hints = footer_hints();
        if crate::keys::MAC {
            assert!(hints.contains("⌥↓/⌥↑") && hints.contains("⌘F search"), "{hints}");
        } else {
            assert!(hints.contains("Alt+Down/Alt+Up") && hints.contains("Ctrl+Shift+F search"), "{hints}");
            assert!(!hints.contains('⌘') && !hints.contains('⌥'), "no Mac glyphs on Linux: {hints}");
        }
    }

    #[test]
    fn the_page_keys() {
        assert_eq!(nav("down"), Some(Nav::LineDown));
        assert_eq!(nav("up"), Some(Nav::LineUp));
        assert_eq!(nav("j"), Some(Nav::NextEntry));
        assert_eq!(nav("k"), Some(Nav::PreviousEntry));
        assert_eq!(nav("alt-down"), Some(Nav::NextEntry));
        assert_eq!(nav("alt-up"), Some(Nav::PreviousEntry));
        assert_eq!(nav("cmd-down"), Some(Nav::Bottom));
        assert_eq!(nav("cmd-up"), Some(Nav::Top));
        assert_eq!(nav("home"), Some(Nav::Top));
        assert_eq!(nav("end"), Some(Nav::Bottom));
        assert_eq!(nav("space"), Some(Nav::PageDown));
        assert_eq!(nav("shift-space"), Some(Nav::PageUp));
        assert_eq!(nav("pagedown"), Some(Nav::PageDown));
        assert_eq!(nav("pageup"), Some(Nav::PageUp));
        assert_eq!(nav("cmd-f"), Some(Nav::Search));
        assert_eq!(nav("/"), Some(Nav::Search));
        assert_eq!(nav("escape"), Some(Nav::ClearSearch));
        // The window's chords and other keys pass by.
        assert_eq!(nav("cmd-l"), None);
        assert_eq!(nav("cmd-j"), None);
        assert_eq!(nav("shift-j"), None);
        assert_eq!(nav("x"), None);
    }

    #[test]
    fn next_and_previous_entry_from_the_top() {
        let at = |item_ix, offset: f32| ListOffset {
            item_ix,
            offset_in_item: px(offset),
        };
        // Entries only: a row each.
        let plain = [0, 1, 2];
        assert_eq!(entry_target(at(0, 0.0), &plain, true), Some(1));
        assert_eq!(entry_target(at(1, 120.0), &plain, true), Some(2));
        assert_eq!(entry_target(at(2, 0.0), &plain, true), None, "past the last");
        // Back: to the start of the entry the top is in, then the one before.
        assert_eq!(entry_target(at(2, 120.0), &plain, false), Some(2));
        assert_eq!(entry_target(at(2, 0.0), &plain, false), Some(1));
        assert_eq!(entry_target(at(0, 0.0), &plain, false), None);
        assert_eq!(entry_target(at(0, 0.0), &[], true), None);
        // From the row under the entries (the end row): back to the last.
        assert_eq!(entry_target(at(3, 10.0), &plain, false), Some(2));

        // Version headers: rows v4, new, v3, v2, mid, old. An entry under
        // headers starts at the first of them.
        let headed = [0, 2, 5];
        assert_eq!(entry_target(at(0, 0.0), &headed, true), Some(2), "the next entry's headers to the top");
        assert_eq!(entry_target(at(1, 40.0), &headed, true), Some(2));
        assert_eq!(entry_target(at(3, 0.0), &headed, true), Some(5), "from inside a run of headers: the next entry");
        assert_eq!(entry_target(at(4, 80.0), &headed, true), Some(5));
        assert_eq!(entry_target(at(5, 0.0), &headed, true), None);
        assert_eq!(entry_target(at(4, 80.0), &headed, false), Some(2), "back to the headers over the entry");
        assert_eq!(entry_target(at(3, 0.0), &headed, false), Some(2), "inside the run: its first header");
        assert_eq!(entry_target(at(2, 0.0), &headed, false), Some(0));
        assert_eq!(entry_target(at(0, 0.0), &headed, false), None);
    }

    fn entry(title: &str, issues: &[&str], body: &str) -> NewEntry {
        NewEntry {
            title: title.into(),
            date: shelbi_state::changelog::now(),
            author: "orchestrator".into(),
            issues: issues.iter().map(|s| s.to_string()).collect(),
            prs: vec![PrRef::Url("https://github.com/a/b/pull/12".into())],
            urls: vec![],
            description: body.into(),
        }
    }

    /// Fold in what is on disk and draw. The page reads inline under test
    /// ([`shelbi_app::inline_worker`]), so this needs no thread or clock: the
    /// first tick asks for a read (it runs before `request` returns) and the
    /// second folds it into the model, as two ticks of the poll would.
    fn settle(view: &Entity<ChangelogView>, cx: &mut VisualTestContext) {
        for _ in 0..2 {
            view.update(cx, |v, cx| v.tick(cx));
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }
    }

    fn model<R>(view: &Entity<ChangelogView>, cx: &VisualTestContext, read: impl Fn(&ChangelogModel) -> R) -> R {
        view.read_with(cx, |v, _| read(&v.model))
    }

    #[gpui::test]
    fn reveal_clears_the_search_and_brings_the_entry_to_the_top(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "clr";
        let mut ids = Vec::new();
        for i in 0..8 {
            let body = "A paragraph that takes some room.\n\n".repeat(4);
            let mut new = entry(&format!("Entry {i}"), &[], &body);
            // Each a minute after the last, so the first is the oldest.
            new.date -= chrono::Duration::minutes(10 - i);
            ids.push(add_entry(project, new).unwrap().id);
        }

        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let handle = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx)))
                .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        // Asked before the first read lands: it waits for it.
        let oldest = ids[0].clone();
        vcx.update(|window, cx| view.update(cx, |v, cx| v.search_for("entry 7", window, cx)));
        vcx.update(|window, cx| view.update(cx, |v, cx| v.reveal(&oldest, window, cx)));
        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| m.total()), 8, "the first read lands");
        let (query, at, top) = view.read_with(&vcx, |v, _| {
            let at = v.model().visible().position(|e| e.id == oldest);
            (v.model().query().to_string(), at, v.scroll_top().item_ix)
        });
        assert_eq!(query, "", "the search is cleared");
        assert_eq!(at, Some(7), "the oldest entry, newest first");
        assert!(top > 0, "scrolled down to it (the list stops at its end): {top}");

        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[gpui::test]
    fn an_entrys_image_shows_inline_and_its_files_open(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "cla";
        let src = home.join("src");
        std::fs::create_dir_all(&src).unwrap();
        // A real 1x1 PNG, so the image decodes.
        std::fs::write(
            src.join("shot.png"),
            [
                0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
                0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
                0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
                0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
                0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
            ],
        )
        .unwrap();
        std::fs::write(src.join("bench.csv"), "a,b\n").unwrap();
        let added = add_entry(project, entry("Board scrolls", &["dt-board"], "Smooth.")).unwrap();
        let files = shelbi_state::changelog::prepare_attachments(&[
            shelbi_state::changelog::NewAttachment {
                source: src.join("shot.png"),
                attach_as: shelbi_state::changelog::AttachAs::Image,
                alt: Some("The board after".into()),
            },
            shelbi_state::changelog::NewAttachment {
                source: src.join("bench.csv"),
                attach_as: shelbi_state::changelog::AttachAs::File,
                alt: None,
            },
        ])
        .unwrap();
        let (stored_entry, stored) = shelbi_state::changelog::attach_files(&added, &files).unwrap();

        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let handle = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx)))
                .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| m.total()), 1);

        // The image paragraph is a figure.
        let start = stored_entry.body.find("![").unwrap();
        let figure: &'static str = Box::leak(format!("changelog-figure-{start}-0").into_boxed_str());
        assert!(vcx.debug_bounds(figure).is_some(), "the image draws as a figure");
        // Only the file is listed, and a click opens it.
        assert!(vcx.debug_bounds("changelog-file-0-1").is_none(), "the inline image isn't listed");
        let file = vcx.debug_bounds("changelog-file-0-0").expect("the file's row");
        OPENED_FILES.with(|o| o.borrow_mut().clear());
        vcx.simulate_click(file.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        let opened = OPENED_FILES.with(|o| o.borrow().clone());
        assert_eq!(opened, [shelbi_core::platform::canonicalize(&stored[1].absolute).unwrap()]);

        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[gpui::test]
    fn a_program_is_shown_in_its_folder_and_a_file_outside_the_changelog_doesnt_open(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "clo";
        let dir = shelbi_state::changelog::changelog_dir(project).unwrap();
        std::fs::create_dir_all(dir.join("assets/e")).unwrap();
        std::fs::write(dir.join("assets/e/setup.command"), "echo hi").unwrap();
        std::fs::write(home.join("other.txt"), "x").unwrap();
        let outside = home.join("other.txt").display().to_string();
        let file = |path: &str| format!("  - path: '{path}'\n    name: notes.txt\n    size: 7\n");
        let files = file("assets/e/setup.command") + &file(&outside);
        let text = format!(
            "---\ntitle: E\ndate: 2026-12-01T10:00:00Z\nauthor: a\nattachments:\n{files}---\n![Out](<{outside}.png>)\n"
        );
        std::fs::write(dir.join("e.md"), text).unwrap();

        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let source = shelbi_orchestrator::source::local_handle(project);
        let handle = cx
            .update(|cx| cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&source, cx))))
            .unwrap();
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        settle(&view, &mut vcx);
        let names = view.read_with(&vcx, |v, _| {
            v.entries().unwrap()[0].attachments.iter().map(|a| a.name.clone()).collect::<Vec<_>>()
        });
        assert_eq!(names, ["setup.command", "other.txt"], "the files' own names");
        assert!(vcx.debug_bounds("figure-says: Image is outside the changelog\u{2019}s folder").is_some());

        let taken = |files: &'static std::thread::LocalKey<std::cell::RefCell<Vec<std::path::PathBuf>>>| files.take();
        taken(&OPENED_FILES);
        taken(&REVEALED_FILES);
        for row in ["changelog-file-0-0", "changelog-file-0-1"] {
            let at = vcx.debug_bounds(row).expect("the file's row").center();
            vcx.simulate_click(at, gpui::Modifiers::none());
            vcx.run_until_parked();
        }
        let script = shelbi_core::platform::canonicalize(dir.join("assets/e/setup.command")).unwrap();
        assert_eq!(taken(&REVEALED_FILES), [script]);
        assert!(taken(&OPENED_FILES).is_empty());
        let why = "changelog-file-note: The file is outside the changelog\u{2019}s folder";
        assert!(vcx.debug_bounds(why).is_some());

        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A click on an image the column scaled down asks the window for the
    /// lightbox, with the stored file at its own size and its caption; the
    /// same click on one drawn at its own size asks for nothing, and the
    /// page stays where it was scrolled.
    #[gpui::test]
    fn a_click_on_a_scaled_down_image_asks_for_the_lightbox(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "clz";
        let src = home.join("src");
        std::fs::create_dir_all(&src).unwrap();
        // Far wider than the column, and narrower than it.
        image::RgbaImage::from_pixel(2400, 300, image::Rgba([40, 80, 120, 255]))
            .save(src.join("wide.png"))
            .unwrap();
        image::RgbaImage::from_pixel(80, 40, image::Rgba([120, 80, 40, 255]))
            .save(src.join("small.png"))
            .unwrap();
        let added = add_entry(project, entry("Lightbox", &[], "Click to zoom.")).unwrap();
        let image = |name: &str, alt: &str| shelbi_state::changelog::NewAttachment {
            source: src.join(name),
            attach_as: shelbi_state::changelog::AttachAs::Image,
            alt: Some(alt.into()),
        };
        let files =
            shelbi_state::changelog::prepare_attachments(&[image("wide.png", "The wide one"), image("small.png", "A chip")])
                .unwrap();
        let (stored_entry, stored) = shelbi_state::changelog::attach_files(&added, &files).unwrap();

        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let handle = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx)))
                .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = opened.clone();
        let menus = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let asked = menus.clone();
        vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &ChangelogEvent, _| match ev {
                ChangelogEvent::OpenImage(image) => seen.borrow_mut().push(image.clone()),
                ChangelogEvent::ImageMenu { source, at } => asked.borrow_mut().push((source.clone(), *at)),
                ChangelogEvent::OpenIssue(_) | ChangelogEvent::PrintFile { .. } => {}
            })
            .detach();
        });
        // The read, then the images' decode (off the UI thread).
        for _ in 0..3 {
            settle(&view, &mut vcx);
        }

        // Each image is a figure: of one paragraph, or of one each.
        let starts: Vec<usize> = stored_entry.body.match_indices("![").map(|(at, _)| at).collect();
        let selector = |start: usize, ix: usize| -> &'static str {
            Box::leak(format!("changelog-figure-{start}-{ix}-image").into_boxed_str())
        };
        let wide = vcx.debug_bounds(selector(starts[0], 0)).expect("the wide image is drawn");
        assert!(wide.size.width.as_f32() < 2400.0, "scaled to the column: {wide:?}");
        let small = vcx
            .debug_bounds(selector(starts[1], 0))
            .or_else(|| vcx.debug_bounds(selector(starts[0], 1)))
            .expect("the small image is drawn");
        assert_eq!(small.size.width.as_f32(), 80.0, "at its own size");
        let scroll = |vcx: &VisualTestContext| view.read_with(vcx, |v, _| {
            let top = v.scroll_top();
            (top.item_ix, top.offset_in_item)
        });
        let top = scroll(&vcx);

        vcx.simulate_click(small.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert!(opened.borrow().is_empty(), "a full-size image isn't a zoom target");

        vcx.simulate_click(wide.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        let shown = |file: &shelbi_state::changelog::StoredAttachment, (width, height): (f32, f32), caption: &str| {
            crate::views::overlay::lightbox::LightboxImage {
                source: shelbi_app::changelog::ImageSource::File(file.absolute.clone()),
                width,
                height,
                caption: caption.into(),
            }
        };
        let lightboxes = opened.borrow().clone();
        assert_eq!(lightboxes.len(), 1);
        assert_eq!(*lightboxes[0].current(), shown(&stored[0], (2400.0, 300.0), "The wide one"));
        // It steps through every image on the page, the small one (decoded,
        // so its size is known) after the wide one.
        assert_eq!(
            lightboxes[0].images(),
            [shown(&stored[0], (2400.0, 300.0), "The wide one"), shown(&stored[1], (80.0, 40.0), "A chip")]
        );
        assert_eq!(lightboxes[0].position(), 0);
        assert_eq!(scroll(&vcx), top, "the page didn't move");

        // A right-click on either asks for the image menu at the pointer,
        // and neither opens the lightbox nor moves the page.
        opened.borrow_mut().clear();
        for (image, file) in [(wide, &stored[0]), (small, &stored[1])] {
            let at = image.center();
            vcx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
            vcx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::none());
            vcx.run_until_parked();
            assert_eq!(
                menus.borrow_mut().drain(..).collect::<Vec<_>>(),
                [(shelbi_app::changelog::ImageSource::File(file.absolute.clone()), at)]
            );
        }
        assert!(opened.borrow().is_empty(), "a right-click never opens the lightbox");
        assert_eq!(scroll(&vcx), top, "the page didn't move");

        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_pr_chip_draws_the_figma_pull_request_icon() {
        assert_eq!(link_icon(LinkKind::Pr), icons::PULL_REQUEST);
        assert_eq!(icons::PULL_REQUEST.path(), "icons/figma/pull-request.svg");
        // The issue and generic link chips keep their Heroicons.
        assert_eq!(link_icon(LinkKind::Issue), icons::RECTANGLE_STACK);
        assert_eq!(link_icon(LinkKind::Url), icons::GLOBE_ALT);
        // One size across the entry's chips.
        for kind in [LinkKind::Issue, LinkKind::Url] {
            assert_eq!(link_icon(LinkKind::Pr).size(), link_icon(kind).size(), "{kind:?}");
        }
    }

    #[gpui::test]
    fn the_page_reads_live_searches_and_opens_issues(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "cl";
        add_entry(project, entry("A faster board", &["dt-board-perf"], "Only the cards in view are built.")).unwrap();
        add_entry(project, entry("Contact Us", &["dt-feedback"], "Send a note.")).unwrap();

        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let handle = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx)))
                .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let seen = opened.clone();
        vcx.update(|_, cx| {
            cx.subscribe(&view, move |_, ev: &ChangelogEvent, _| {
                if let ChangelogEvent::OpenIssue(id) = ev {
                    seen.borrow_mut().push(id.clone());
                }
            })
            .detach();
        });

        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| m.total()), 2, "the first read lands");
        let titles: Vec<String> = view.read_with(&vcx, |v, _| v.model.visible().map(|e| e.title.clone()).collect());
        assert_eq!(titles, ["Contact Us", "A faster board"], "newest first");
        assert!(vcx.debug_bounds("changelog-entries").is_some());
        assert!(vcx.debug_bounds("changelog-end").is_some(), "the row under the entries");

        // The first entry's issue chip opens the issue in Shelbi.
        let chip = vcx.debug_bounds("changelog-link-0-0").expect("the issue chip");
        // Its PR chip sits beside it: the same height, on the same line.
        let pr = vcx.debug_bounds("changelog-link-0-1").expect("the PR chip");
        assert_eq!(pr.size.height, chip.size.height, "the PR chip is the issue chip's height");
        assert_eq!(pr.center().y, chip.center().y, "the PR chip lines up with the issue chip");
        vcx.simulate_click(chip.center(), gpui::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(*opened.borrow(), ["dt-feedback"]);

        // An entry added outside the page appears on its own.
        add_entry(project, entry("Changelog view", &["changelog-desktop"], "Blog layout.")).unwrap();
        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| m.total()), 3, "the new entry appears live");

        // ⌘F, then a query: the entries narrow, the subtitle counts them.
        vcx.simulate_keystrokes(&crate::keys::test_keys::app_spec("cmd-f"));
        view.update_in(&mut vcx, |v, window, cx| {
            assert!(v.search_focused(window, cx), "⌘F puts the keyboard in the search");
            v.search_for("board", window, cx);
        });
        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| m.match_count()), 1);
        assert_eq!(view.read_with(&vcx, |v, _| v.subtitle()).as_deref(), Some("1 of 3 entries"));
        // A query nothing matches says so, with a way back.
        view.update_in(&mut vcx, |v, window, cx| v.search_for("zzz", window, cx));
        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| m.match_count()), 0);
        assert!(vcx.debug_bounds("changelog-no-match").is_some());
        // Esc in the entries clears it.
        view.update_in(&mut vcx, |v, window, cx| v.navigate(Nav::ClearSearch, window, cx));
        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| (m.query().to_string(), m.match_count())), (String::new(), 3));

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `git` in `repo`, its dates `at`.
    fn git(repo: &std::path::Path, args: &[&str], at: chrono::DateTime<chrono::FixedOffset>) {
        let date = at.to_rfc3339();
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[gpui::test]
    fn the_timeline_ticks_each_entry_and_marks_releases_between_them(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "tl";
        let now = shelbi_state::changelog::now();
        // A repository tagged between the two entries.
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], now);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "x"], now - chrono::Duration::hours(1));
        git(&repo, &["tag", "-a", "-m", "x", "v1.0.0"], now - chrono::Duration::hours(1));
        let yaml = |releases: &str| {
            format!(
                "repo: {}\nmachines: []\norchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\n{releases}",
                repo.display()
            )
        };
        let config = home.join("projects").join(format!("{project}.yaml"));
        std::fs::write(&config, yaml("releases:\n  tags: \"v*.*.*\"\n  label: \"Shelbi {version}\"\n")).unwrap();
        let mut older = entry("Before the release", &[], "Shipped in 1.0.");
        older.date = now - chrono::Duration::hours(2);
        add_entry(project, older).unwrap();
        add_entry(project, entry("After the release", &[], "Ships next.")).unwrap();

        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let handle = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx)))
                .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        let ids: Vec<String> = view.read_with(&vcx, |v, _| v.model.visible().map(|e| e.id.clone()).collect());
        assert_eq!(ids.len(), 2);

        // The strip: pinned STRIP_INSET in from the list's left edge and
        // under the band, the newest entry's tick first (current: the
        // longer, loud one), then the release between the entry after it
        // and the one before it, then the older entry, a pitch apart.
        let list = vcx.debug_bounds("changelog-entries").expect("the list");
        let current = vcx.debug_bounds("changelog-tick-current").expect("the current entry's tick");
        let release = vcx.debug_bounds("changelog-release-v1.0.0").expect("the release's tick");
        let older = vcx.debug_bounds("changelog-tick-2").expect("the older entry's tick");
        assert_eq!(current.origin.x, list.origin.x + px(STRIP_INSET));
        assert_eq!(current.origin.y, list.origin.y + px(STRIP_INSET));
        assert_eq!((current.size.width, current.size.height), (px(TICK_CURRENT_W), px(1.0)));
        assert_eq!((release.size.width, release.origin.x), (px(TICK_RELEASE_W), current.origin.x));
        assert_eq!((older.size.width, older.origin.x), (px(TICK_W), current.origin.x));
        assert_eq!(release.origin.y - current.origin.y, px(STRIP_PITCH));
        assert_eq!(older.origin.y - release.origin.y, px(STRIP_PITCH));
        let caption = view.read_with(&vcx, |v, _| v.model.data().unwrap().releases[0].label.clone());
        assert_eq!(caption, "Shelbi 1.0.0");
        // A slot's hover target is its whole pitch, not the 1pt tick.
        let slot = vcx.debug_bounds("changelog-slot-1").expect("the release's slot");
        assert_eq!(slot.size.height, px(STRIP_PITCH));
        assert!(slot.top() < release.top() && release.bottom() < slot.bottom());
        // Two ticks fit with room to spare: the strip stays put.
        assert_eq!(view.read_with(&vcx, |v, _| v.strip_drawn.1), 0.0);
        // The entries no longer carry a gutter: the column starts clear of
        // the strip and the release's name.
        let after = vcx.debug_bounds(Box::leak(format!("changelog-entry-{}", ids[0]).into_boxed_str())).expect("newest");
        assert!(after.left() >= list.left() + px(STRIP_CLEAR), "{after:?}");
        assert!(vcx.debug_bounds("changelog-rule-0").is_none() && vcx.debug_bounds("changelog-tick-0").is_none());

        // The pointer over the release's slot: no label (its name is
        // beside its tick), and no tooltip either.
        vcx.simulate_mouse_move(point(slot.left() + px(2.0), slot.top() + px(1.0)), None, gpui::Modifiers::none());
        vcx.executor().advance_clock(Duration::from_millis(600));
        redraw(&mut vcx);
        assert!(vcx.debug_bounds("tooltip").is_none(), "no per-tick tooltip");
        assert_eq!(view.read_with(&vcx, |v, _| v.label.target()), None, "no label for a release");
        assert!(vcx.debug_bounds("changelog-strip-label").is_none());
        // The pointer there pulls the release's tick out, its name riding
        // out at its end.
        redraw(&mut vcx);
        let grown = vcx.debug_bounds("changelog-release-v1.0.0").expect("the release's tick");
        let label = vcx.debug_bounds("changelog-release-label-v1.0.0").expect("the release's name");
        assert!(grown.size.width > px(TICK_RELEASE_W + TICK_GROW * 0.9), "{grown:?}");
        assert_eq!(label.left(), grown.right() + px(RELEASE_LABEL_GAP));
        // A click on the release's name (past its slot's target) goes to
        // the entry under it, as one on its tick does, whose tick is then
        // the current one (the list is too short to put it at the top, and
        // it is still the one picked).
        let on_name = label.center();
        assert!(on_name.x > slot.right(), "{label:?} {slot:?}");
        vcx.simulate_click(on_name, gpui::Modifiers::none());
        redraw(&mut vcx);
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 1);
        let older_slot = vcx.debug_bounds("changelog-slot-2").expect("the older entry's slot");
        let current = vcx.debug_bounds("changelog-tick-current").expect("the current tick");
        assert!(older_slot.top() < current.top() && current.bottom() < older_slot.bottom(), "{older_slot:?} {current:?}");
        vcx.simulate_mouse_move(point(list.right() - px(4.0), list.bottom() - px(4.0)), None, gpui::Modifiers::none());
        vcx.run_until_parked();

        assert!(vcx.debug_bounds("changelog-releases-error").is_none());

        // A malformed glob: said over the entries, which still show.
        std::fs::write(&config, yaml("releases:\n  tags: \"v[0\"\n")).unwrap();
        add_entry(project, entry("A third", &[], "Re-read.")).unwrap();
        settle(&view, &mut vcx);
        assert_eq!(model(&view, &vcx, |m| m.total()), 3);
        assert!(vcx.debug_bounds("changelog-releases-error").is_some());
        assert!(vcx.debug_bounds("changelog-release-v1.0.0").is_none());
        let error = model(&view, &vcx, |m| m.releases_error().map(str::to_string)).unwrap();
        assert!(error.starts_with("releases.tags `v[0`"), "{error}");

        // No block: ticks only.
        std::fs::write(&config, yaml("")).unwrap();
        add_entry(project, entry("A fourth", &[], "Re-read.")).unwrap();
        settle(&view, &mut vcx);
        assert!(vcx.debug_bounds("changelog-releases-error").is_none());
        assert!(vcx.debug_bounds("changelog-release-v1.0.0").is_none());
        assert!(vcx.debug_bounds("changelog-tick-current").is_some());
        assert!(vcx.debug_bounds("changelog-tick-1").is_some());

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Draw `view` again and let the strip's probe settle it.
    fn redraw(cx: &mut VisualTestContext) {
        for _ in 0..3 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn the_strip_covers_every_entry_and_slides_with_the_reader(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "strip";
        let now = shelbi_state::changelog::now();
        let count = changelog::PAGE_SIZE + 20;
        for i in 0..count {
            let mut e = entry(&format!("Entry {i}"), &[], "Short.");
            e.date = now - chrono::Duration::minutes(i as i64);
            add_entry(project, e).unwrap();
        }
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(900.0), px(600.0)));
        let handle = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| cx.new(|cx| ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx)),
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        redraw(&mut vcx);

        // One page shown, every entry on the strip.
        assert_eq!(model(&view, &vcx, |m| m.visible().count()), changelog::PAGE_SIZE);
        assert_eq!(model(&view, &vcx, |m| m.strip().len()), count);
        let list = vcx.debug_bounds("changelog-entries").expect("the list");
        let room_top = list.top() + px(STRIP_INSET);
        let room_bottom = list.bottom() - px(STRIP_INSET);
        assert!(strip_length(count) > (room_bottom - room_top).as_f32(), "the ticks overflow the room");
        // At the top: unmoved, the first tick at the room's top.
        let first = vcx.debug_bounds("changelog-tick-current").expect("the current tick");
        assert_eq!(first.top(), room_top);
        // Only the ticks in the room are built.
        assert!(vcx.debug_bounds(Box::leak(format!("changelog-slot-{}", count - 1).into_boxed_str())).is_none());

        // To the end, loading each page on the way.
        for _ in 0..4 {
            view.update(&mut vcx, |v, cx| {
                v.list.state.scroll_to_end();
                cx.notify();
            });
            redraw(&mut vcx);
        }
        assert_eq!(model(&view, &vcx, |m| m.visible().count()), count, "every page loaded");
        let last_tick = Box::leak(format!("changelog-tick-{}", count - 1).into_boxed_str());
        let last = vcx.debug_bounds(last_tick).expect("the last tick");
        assert_eq!(last.bottom(), room_bottom, "past the last entry's point, the last tick sits at the bottom");
        assert_eq!(view.read_with(&vcx, |v, _| v.strip_drawn.1), 1.0);

        // The last entry's top just at the view's bottom: the last tick
        // reaches the room's bottom there, and not a step before.
        let viewport = view.read_with(&vcx, |v, _| v.list.state.viewport_bounds());
        let at = |vcx: &mut VisualTestContext| {
            view.read_with(vcx, |v, _| v.list.state.bounds_for_item(count - 1)).map(|b| b.top() - viewport.bottom())
        };
        // Up until the last entry is out of view, then onto its point.
        view.update(&mut vcx, |v, cx| {
            v.list.state.scroll_by(-(viewport.size.height));
            cx.notify();
        });
        redraw(&mut vcx);
        let below = at(&mut vcx).expect("the last entry is laid out under the view");
        assert!(below > Pixels::ZERO, "{below:?}");
        let progress = view.read_with(&vcx, |v, _| v.strip_drawn.1);
        assert!(progress < 1.0, "{progress}");
        let last = vcx.debug_bounds(last_tick).map(|b| b.bottom());
        // Still under the room's bottom (clipped), on its way up.
        assert!(last.is_none_or(|b| b > room_bottom), "short of the bottom: {last:?}");
        view.update(&mut vcx, |v, cx| {
            v.list.state.scroll_by(below);
            cx.notify();
        });
        redraw(&mut vcx);
        assert!(at(&mut vcx).is_some_and(|d| d.abs() < px(0.5)), "{:?}", at(&mut vcx));
        let progress = view.read_with(&vcx, |v, _| v.strip_drawn.1);
        assert!((progress - 1.0).abs() < 1e-3, "{progress}");
        let last = vcx.debug_bounds(last_tick).expect("the last tick");
        assert!((last.bottom() - room_bottom).abs() < px(0.5), "{last:?} {room_bottom:?}");
        // The current tick follows the entry at the view's top.
        let top = view.read_with(&vcx, |v, _| v.list.state.logical_scroll_top().item_ix);
        assert!(top > 0);
        let slot = vcx.debug_bounds(Box::leak(format!("changelog-slot-{top}").into_boxed_str())).expect("its slot");
        let current = vcx.debug_bounds("changelog-tick-current").expect("the current tick");
        assert!(slot.top() < current.top() && current.bottom() < slot.bottom(), "{slot:?} {current:?}");
        assert_eq!(current.size.width, px(TICK_CURRENT_W));

        // A search narrows the strip to the matches.
        view.update_in(&mut vcx, |v, window, cx| v.search_for("Entry 7", window, cx));
        redraw(&mut vcx);
        let matches = model(&view, &vcx, |m| m.match_count());
        assert!(0 < matches && matches < count, "{matches}");
        assert_eq!(model(&view, &vcx, |m| m.strip().len()), matches);
        assert!(vcx.debug_bounds("changelog-tick-current").is_some());

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A tick's drawn bounds by its slot, current or not.
    fn tick_at(cx: &mut VisualTestContext, k: usize) -> Bounds<Pixels> {
        let slot = cx.debug_bounds(Box::leak(format!("changelog-slot-{k}").into_boxed_str())).expect("the slot");
        cx.debug_bounds(Box::leak(format!("changelog-tick-{k}").into_boxed_str()))
            .or_else(|| cx.debug_bounds("changelog-tick-current").filter(|t| slot.top() < t.top() && t.bottom() < slot.bottom()))
            .expect("the slot's tick")
    }

    fn wheel(cx: &mut VisualTestContext, at: gpui::Point<Pixels>, dy: f32) {
        cx.simulate_event(gpui::ScrollWheelEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(dy))),
            modifiers: gpui::Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
        });
        redraw(cx);
    }

    /// A release's name is centered on its tick, so it reaches half a name
    /// past the ticks' clip at either end of the room: it draws whole, in
    /// the names' own layer, at the top (a release newer than every entry,
    /// the first slot, at rest) and at the foot (a release's tick on the
    /// last line the strip draws).
    #[gpui::test]
    fn a_release_name_at_either_end_of_the_strip_draws_whole(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "strip-names";
        let now = shelbi_state::changelog::now();
        let count = 120;
        for i in 0..count {
            let mut e = entry(&format!("Entry {i}"), &[], "Short.");
            e.date = now - chrono::Duration::minutes(i as i64 + 1);
            add_entry(project, e).unwrap();
        }
        // Two releases: one older than entry 59 and newer than entry 60
        // (slot 61), one newer than every entry (slot 0).
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], now);
        for (tag, at) in [("v1.3.0", now - chrono::Duration::seconds(60 * 60 + 30)), ("v1.4.0", now)] {
            git(&repo, &["commit", "-q", "--allow-empty", "-m", tag], at);
            git(&repo, &["tag", "-a", "-m", tag, tag], at);
        }
        std::fs::write(
            home.join("projects").join(format!("{project}.yaml")),
            format!(
                "repo: {}\nmachines: []\norchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\nreleases:\n  tags: \"v*.*.*\"\n  label: \"TestFlight {{version}}-1\"\n",
                repo.display()
            ),
        )
        .unwrap();
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let reduce = Rc::new(std::cell::Cell::new(false));
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(900.0), px(600.0)));
        let handle = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| {
                        let mut v = ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx);
                        let (c, r) = (clock.clone(), reduce.clone());
                        v.set_motion(Rc::new(move || c.get()), Rc::new(move || r.get()));
                        v
                    })
                },
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        redraw(&mut vcx);
        let slots: Vec<String> = model(&view, &vcx, |m| {
            m.strip()
                .iter()
                .map(|s| match s {
                    StripSlot::Release(r) => r.tag.clone(),
                    StripSlot::Entry { ix, .. } => ix.to_string(),
                })
                .collect()
        });
        assert_eq!((slots[0].as_str(), slots[61].as_str(), slots.len()), ("v1.4.0", "v1.3.0", count + 2));

        let list = vcx.debug_bounds("changelog-entries").expect("the list");
        let ticks = vcx.debug_bounds("changelog-strip").expect("the ticks' clip");
        let names = vcx.debug_bounds("changelog-strip-names").expect("the names' layer");
        // The names' layer reaches half a name past the ticks' clip each
        // way, and stays inside the list.
        assert_eq!(names.top(), ticks.top() - px(RELEASE_LABEL_OVERHANG));
        assert_eq!(names.bottom(), ticks.bottom() + px(RELEASE_LABEL_OVERHANG));
        assert!(list.top() <= names.top() && names.bottom() <= list.bottom(), "{list:?} {names:?}");
        let whole = |name: Bounds<Pixels>| names.top() <= name.top() && name.bottom() <= names.bottom();

        // At the top, at rest: the first slot's tick where it always is,
        // and its name, centered on it, past the ticks' clip but whole.
        let tick = vcx.debug_bounds("changelog-release-v1.4.0").expect("the first release's tick");
        assert_eq!(tick.top(), list.top() + px(STRIP_INSET));
        let name = vcx.debug_bounds("changelog-release-label-v1.4.0").expect("the first release's name");
        assert_eq!(name.size.height, px(RELEASE_LABEL_H));
        assert_eq!(name.top(), tick.top() - px(RELEASE_LABEL_H / 2.0));
        assert!(name.top() < ticks.top(), "it would be cut off in the ticks' clip: {name:?} {ticks:?}");
        assert!(whole(name), "{name:?} {names:?}");

        // At the foot: the strip wheeled until the other release's tick is
        // on the last line the ticks' clip draws.
        let over = point(list.left() + px(10.0), list.top() + px(200.0));
        vcx.simulate_mouse_move(over, None, gpui::Modifiers::none());
        redraw(&mut vcx);
        let at = vcx.debug_bounds("changelog-release-v1.3.0").map_or(list.top() + px(STRIP_INSET + 61.0 * STRIP_PITCH), |t| t.top());
        wheel(&mut vcx, over, -(at - (ticks.bottom() - px(1.0))).as_f32());
        let tick = vcx.debug_bounds("changelog-release-v1.3.0").expect("the other release's tick");
        assert_eq!(tick.bottom(), ticks.bottom());
        let name = vcx.debug_bounds("changelog-release-label-v1.3.0").expect("its name");
        assert!(name.bottom() > ticks.bottom(), "it would be cut off in the ticks' clip: {name:?} {ticks:?}");
        assert!(whole(name), "{name:?} {names:?}");
        // A pitch further down, its tick is past the clip, and its name
        // goes with it.
        wheel(&mut vcx, over, STRIP_PITCH);
        assert!(vcx.debug_bounds("changelog-release-label-v1.3.0").is_none());

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[gpui::test]
    fn the_strip_grows_toward_the_pointer_goes_to_a_clicked_tick_and_takes_the_wheel(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "strip-pointer";
        let now = shelbi_state::changelog::now();
        let count = changelog::PAGE_SIZE + 20;
        for i in 0..count {
            let mut e = entry(&format!("Entry {i}"), &[], "Short.");
            e.date = now - chrono::Duration::minutes(i as i64);
            add_entry(project, e).unwrap();
        }
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let reduce = Rc::new(std::cell::Cell::new(false));
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(900.0), px(600.0)));
        let handle = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| {
                        let mut v = ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx);
                        let (c, r) = (clock.clone(), reduce.clone());
                        v.set_motion(Rc::new(move || c.get()), Rc::new(move || r.get()));
                        v
                    })
                },
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        redraw(&mut vcx);
        let advance = |vcx: &mut VisualTestContext, by: Duration| {
            clock.set(clock.get() + by);
            redraw(vcx);
        };
        let list = vcx.debug_bounds("changelog-entries").expect("the list");
        let tick_x = list.left() + px(STRIP_INSET);
        // Tick `k`'s line, down the window, at strip offset `offset`.
        let tick_y = |k: usize, offset: f32| list.top() + px(STRIP_INSET + k as f32 * STRIP_PITCH - offset);
        let width = |vcx: &mut VisualTestContext, k: usize| tick_at(vcx, k).size.width.as_f32();
        let overflow = strip_length(count) - view.read_with(&vcx, |v, _| v.strip_room());
        assert!(overflow > 120.0, "{overflow}");
        // At rest with the pointer away.
        assert_eq!(width(&mut vcx, 10), TICK_W);

        // Near tick 10: it grows the most, its neighbours less, and a tick
        // 100pt or more away not at all.
        let near = point(tick_x + px(4.0), tick_y(10, 0.0) + px(0.5));
        vcx.simulate_mouse_move(near, None, gpui::Modifiers::none());
        redraw(&mut vcx);
        // (Layout snaps to whole pixels: within half of one.)
        let full = TICK_W + TICK_GROW * changelog::strip_pull(4.0);
        assert!((width(&mut vcx, 10) - full).abs() <= 0.5, "{} {full}", width(&mut vcx, 10));
        let (w12, w14) = (width(&mut vcx, 12), width(&mut vcx, 14));
        assert!(full > w12 && w12 > w14 && w14 > TICK_W, "{full} {w12} {w14}");
        let w14_expected = TICK_W + TICK_GROW * changelog::strip_pull(4.0f32.hypot(4.0 * STRIP_PITCH));
        assert!((w14 - w14_expected).abs() <= 0.5, "{w14} {w14_expected}");
        assert_eq!(width(&mut vcx, 22), TICK_W, "12 slots (108pt) away");
        // The current tick grows from its own length, in its own color.
        let current = vcx.debug_bounds("changelog-tick-current").expect("the current tick");
        let w0 = TICK_CURRENT_W + TICK_GROW * changelog::strip_pull(4.0f32.hypot(10.0 * STRIP_PITCH));
        assert!((current.size.width.as_f32() - w0).abs() <= 0.5, "{current:?} {w0}");
        // The pointer moving along drives it frame by frame.
        vcx.simulate_mouse_move(point(tick_x + px(4.0), tick_y(14, 0.0) + px(0.5)), None, gpui::Modifiers::none());
        redraw(&mut vcx);
        assert!((width(&mut vcx, 14) - full).abs() <= 0.5);
        assert!(width(&mut vcx, 10) < full);

        // Out of reach at a jump: the ticks ease back to rest.
        let away = point(list.right() - px(40.0), tick_y(14, 0.0));
        vcx.simulate_mouse_move(away, None, gpui::Modifiers::none());
        redraw(&mut vcx);
        assert!((width(&mut vcx, 14) - full).abs() <= 0.5, "not snapped back");
        advance(&mut vcx, Duration::from_millis(40));
        let mid = width(&mut vcx, 14);
        assert!(TICK_W < mid && mid < full, "{mid}");
        advance(&mut vcx, Duration::from_millis(115));
        assert_eq!(width(&mut vcx, 14), TICK_W);

        // The wheel over the strip's column scrolls the strip, not the
        // entries.
        let column = vcx.debug_bounds("changelog-strip-column").expect("the strip's column");
        assert_eq!((column.left(), column.size.width), (list.left(), px(STRIP_CLEAR)));
        let over = point(list.left() + px(10.0), list.top() + px(200.0));
        vcx.simulate_mouse_move(over, None, gpui::Modifiers::none());
        redraw(&mut vcx);
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        wheel(&mut vcx, over, -60.0);
        let after = view.read_with(&vcx, |v, _| v.scroll_top());
        assert_eq!((after.item_ix, after.offset_in_item), (top.item_ix, top.offset_in_item), "the entries stay");
        assert_eq!(tick_at(&mut vcx, 30).top(), tick_y(30, 60.0));
        wheel(&mut vcx, over, 100.0);
        assert_eq!(tick_at(&mut vcx, 30).top(), tick_y(30, 0.0), "not above its start");

        // A click on a tick: its entry springs to the top, its tick current
        // at once, and the strip held so the tick stays under the pointer.
        wheel(&mut vcx, over, -60.0);
        let slot = vcx.debug_bounds("changelog-slot-30").expect("tick 30's slot");
        vcx.simulate_click(slot.center(), gpui::Modifiers::none());
        redraw(&mut vcx);
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 30);
        assert!(view.read_with(&vcx, |v, _| v.glide.is_some()), "on its way");
        advance(&mut vcx, Duration::from_millis(100));
        let midway = view.read_with(&vcx, |v, _| v.scroll_top());
        assert!(0 < midway.item_ix && midway.item_ix < 30, "partway: {midway:?}");
        advance(&mut vcx, spring::TIME_CAP);
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        assert_eq!((top.item_ix, top.offset_in_item), (30, Pixels::ZERO));
        assert_eq!(vcx.debug_bounds("changelog-slot-30"), Some(slot), "held under the pointer");
        assert!(vcx.debug_bounds("changelog-tick-30").is_none(), "tick 30 is the current one");
        let current = vcx.debug_bounds("changelog-tick-current").expect("the current tick");
        assert!(slot.top() < current.top() && current.bottom() < slot.bottom(), "{slot:?} {current:?}");

        // The last tick, past the loaded pages: the strip wheeled to its
        // end, the pages load and the list goes to the end, the tick
        // current.
        assert!(model(&view, &vcx, |m| m.visible().count()) < count);
        wheel(&mut vcx, over, -1000.0);
        let last = vcx.debug_bounds(Box::leak(format!("changelog-slot-{}", count - 1).into_boxed_str())).expect("the last slot");
        vcx.simulate_click(last.center(), gpui::Modifiers::none());
        redraw(&mut vcx);
        advance(&mut vcx, spring::TIME_CAP);
        assert_eq!(model(&view, &vcx, |m| m.visible().count()), count, "its page loaded");
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), count - 1);
        let current = vcx.debug_bounds("changelog-tick-current").expect("the current tick");
        assert!(last.top() < current.top() && current.bottom() < last.bottom(), "{last:?} {current:?}");
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        assert!(top.item_ix > 30, "the list went to its end: {top:?}");

        // Home while the pointer is still over the strip: it stays where
        // it was; off its column but within reach, it still does, and the
        // wheel there scrolls the entries; out of reach, it springs back to
        // following the reader (at the top again: offset 0).
        view.update_in(&mut vcx, |v, window, cx| v.navigate(Nav::Top, window, cx));
        redraw(&mut vcx);
        let held = tick_at(&mut vcx, count - 1).top();
        assert_eq!(held, last.top() + px(((STRIP_PITCH - 1.0) / 2.0).floor()));
        let within = point(list.left() + px(STRIP_CLEAR + strip::STRIP_HOLD_REACH - 1.0), list.top() + px(200.0));
        vcx.simulate_mouse_move(within, None, gpui::Modifiers::none());
        redraw(&mut vcx);
        advance(&mut vcx, spring::TIME_CAP);
        assert_eq!(tick_at(&mut vcx, count - 1).top(), held, "held within reach");
        wheel(&mut vcx, within, -120.0);
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        assert!(top.item_ix > 0 || top.offset_in_item > Pixels::ZERO, "the entries scrolled: {top:?}");
        advance(&mut vcx, spring::TIME_CAP);
        assert_eq!(tick_at(&mut vcx, count - 1).top(), held, "the strip stayed");
        view.update_in(&mut vcx, |v, window, cx| v.navigate(Nav::Top, window, cx));
        advance(&mut vcx, spring::TIME_CAP);
        let out = point(list.left() + px(STRIP_CLEAR + strip::STRIP_HOLD_REACH + 1.0), list.top() + px(200.0));
        vcx.simulate_mouse_move(out, None, gpui::Modifiers::none());
        redraw(&mut vcx);
        assert_eq!(tick_at(&mut vcx, 30).top(), tick_y(30, overflow));
        advance(&mut vcx, Duration::from_millis(50));
        let y = tick_at(&mut vcx, 30).top();
        assert!(tick_y(30, overflow) < y && y < tick_y(30, 0.0), "{y:?}");
        advance(&mut vcx, spring::TIME_CAP);
        assert_eq!(tick_at(&mut vcx, 30).top(), tick_y(30, 0.0));

        // Elsewhere, the wheel scrolls the entries as before.
        wheel(&mut vcx, out, -120.0);
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        assert!(top.item_ix > 0 || top.offset_in_item > Pixels::ZERO, "{top:?}");

        // Under Reduce Motion a click lands at once, and the ticks still
        // grow.
        reduce.set(true);
        let slot = vcx.debug_bounds("changelog-slot-5").expect("tick 5's slot");
        vcx.simulate_mouse_move(slot.center(), None, gpui::Modifiers::none());
        redraw(&mut vcx);
        assert!(width(&mut vcx, 6) > TICK_W + TICK_GROW / 2.0, "{}", width(&mut vcx, 6));
        vcx.simulate_click(slot.center(), gpui::Modifiers::none());
        redraw(&mut vcx);
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        assert_eq!((top.item_ix, top.offset_in_item), (5, Pixels::ZERO));

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[gpui::test]
    fn a_label_names_the_slot_nearest_the_pointer_and_follows_it(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "strip-label";
        let now = shelbi_state::changelog::now();
        let long = "The Changelog minimap reaches toward your pointer, takes you to an entry when you click it, and names the one you are nearest";
        let count = 40;
        for i in 0..count {
            let title = if i == 3 { long.to_string() } else { format!("Entry {i}") };
            let mut e = entry(&title, &[], "Short.");
            e.date = now - chrono::Duration::minutes(i as i64);
            add_entry(project, e).unwrap();
        }
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let reduce = Rc::new(std::cell::Cell::new(false));
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(900.0), px(600.0)));
        let handle = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| {
                        let mut v = ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx);
                        let (c, r) = (clock.clone(), reduce.clone());
                        v.set_motion(Rc::new(move || c.get()), Rc::new(move || r.get()));
                        v
                    })
                },
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        redraw(&mut vcx);
        let advance = |vcx: &mut VisualTestContext, by: Duration| {
            clock.set(clock.get() + by);
            redraw(vcx);
        };
        let moved = |vcx: &mut VisualTestContext, at: gpui::Point<Pixels>| {
            vcx.simulate_mouse_move(at, None, gpui::Modifiers::none());
            redraw(vcx);
        };
        let list = vcx.debug_bounds("changelog-entries").expect("the list");
        let column_x = list.left() + px(10.0);
        // Tick `k`'s line, down the window (the strip fits: offset 0).
        let tick_y = |k: usize| list.top() + px(STRIP_INSET + k as f32 * STRIP_PITCH + 0.5);
        let label = |vcx: &mut VisualTestContext| vcx.debug_bounds("changelog-strip-label");
        let caption = |vcx: &mut VisualTestContext| view.read_with(vcx, |v, _| v.label_caption.clone());
        let slot_caption = |vcx: &mut VisualTestContext, k: usize| view.read_with(vcx, |v, _| v.model.strip()[k].caption());
        let opacity = |vcx: &mut VisualTestContext| view.read_with(vcx, |v, _| v.label.opacity(clock.get()));
        // (Layout snaps to whole pixels.)
        let near = |a: Pixels, b: Pixels| (a - b).abs() <= px(1.0);
        assert!(label(&mut vcx).is_none(), "no label with the pointer away");

        // Over the column at tick 10: the label fades in at the pointer,
        // naming entry 10, its title over its day.
        moved(&mut vcx, point(column_x, tick_y(10)));
        advance(&mut vcx, strip::LABEL_FADE / 2);
        let shown = label(&mut vcx).expect("the label fades in");
        let half = opacity(&mut vcx);
        assert!(0.3 < half && half < 0.7, "{half}");
        assert!(near(shown.center().y, tick_y(10)), "at the pointer, no slide in: {shown:?}");
        advance(&mut vcx, strip::LABEL_FADE);
        assert_eq!(opacity(&mut vcx), 1.0);
        let named = caption(&mut vcx).expect("it names a slot");
        assert_eq!(slot_caption(&mut vcx, 10).as_ref(), Some(&named));
        assert_eq!(named.title, "Entry 10");
        assert!(!named.date.is_empty());
        assert!(vcx.debug_bounds("changelog-strip-label-date").is_some(), "the day on its own line");
        // Right of the ticks grown all the way, clear of the one under the
        // pointer.
        let shown = label(&mut vcx).unwrap();
        assert_eq!(shown.left(), list.left() + px(LABEL_X));
        let tick = tick_at(&mut vcx, 10);
        assert!(shown.left() >= tick.right() + px(LABEL_GAP) - px(0.5), "{shown:?} {tick:?}");
        // No tooltip besides it, however long the pointer rests.
        vcx.executor().advance_clock(Duration::from_millis(800));
        redraw(&mut vcx);
        assert!(vcx.debug_bounds("tooltip").is_none(), "no per-tick tooltip");

        // Down to tick 14: the text swaps at once and the label glides
        // after the pointer, settled in about a tenth of a second.
        let from = label(&mut vcx).unwrap().center().y;
        moved(&mut vcx, point(column_x, tick_y(14) + px(2.0)));
        assert_eq!(caption(&mut vcx).unwrap().title, "Entry 14");
        assert!(near(label(&mut vcx).unwrap().center().y, from), "not there yet");
        advance(&mut vcx, Duration::from_millis(16));
        let y = label(&mut vcx).unwrap().center().y;
        assert!(from + px(4.0) < y && y < tick_y(14) - px(4.0), "on its way: {y:?}");
        advance(&mut vcx, Duration::from_millis(150));
        assert!(near(label(&mut vcx).unwrap().center().y, tick_y(14) + px(2.0)), "on the pointer");
        assert_eq!(opacity(&mut vcx), 1.0, "no re-fade on a new slot");
        // Between two ticks: the nearer one; past halfway, the next.
        moved(&mut vcx, point(column_x, tick_y(14) + px(5.0)));
        assert_eq!(caption(&mut vcx).unwrap().title, "Entry 15");
        // Below the last tick: the last.
        moved(&mut vcx, point(column_x, tick_y(count - 1) + px(60.0)));
        assert_eq!(caption(&mut vcx).unwrap().title, format!("Entry {}", count - 1));
        // Still over the column but past the magnifier's reach below the
        // strip: still the last, the ticks at rest.
        moved(&mut vcx, point(column_x, tick_y(count - 1) + px(changelog::STRIP_REACH + 20.0)));
        assert!(!view.read_with(&vcx, |v, _| v.motion.near()), "out of the ticks' reach");
        advance(&mut vcx, Duration::from_millis(200));
        assert!(label(&mut vcx).is_some());
        assert_eq!(caption(&mut vcx).unwrap().title, format!("Entry {}", count - 1));

        // Off the column among the entries, 60pt right of the strip and in
        // the magnifier's reach: the ticks pull and the label shows, naming
        // the slot they center on, at its usual x.
        let width = |vcx: &mut VisualTestContext, k: usize| tick_at(vcx, k).size.width.as_f32();
        let off_x = list.left() + px(STRIP_INSET + 60.0);
        assert!(off_x > list.left() + px(STRIP_CLEAR), "off the column");
        moved(&mut vcx, point(off_x, tick_y(12)));
        advance(&mut vcx, Duration::from_millis(200));
        assert!(view.read_with(&vcx, |v, _| v.motion.near()), "the magnifier is on");
        assert!(width(&mut vcx, 12) > TICK_W, "tick 12 pulled: {}", width(&mut vcx, 12));
        assert!(width(&mut vcx, 12) > width(&mut vcx, 14), "the pull centers on tick 12");
        assert_eq!(caption(&mut vcx).unwrap().title, "Entry 12");
        let shown = label(&mut vcx).expect("shown off the column");
        assert_eq!(shown.left(), list.left() + px(LABEL_X), "its x stays");
        assert!(near(shown.center().y, tick_y(12)), "at the pointer's height: {shown:?}");
        assert_eq!(opacity(&mut vcx), 1.0);
        // Down among the entries: it follows, naming the next slots.
        moved(&mut vcx, point(off_x, tick_y(16)));
        assert_eq!(caption(&mut vcx).unwrap().title, "Entry 16");
        advance(&mut vcx, Duration::from_millis(200));
        assert!(near(label(&mut vcx).unwrap().center().y, tick_y(16)));
        // Out of reach across (150pt right of the strip): it fades as the
        // ticks start easing back.
        moved(&mut vcx, point(list.left() + px(STRIP_INSET + 150.0), tick_y(16)));
        assert!(!view.read_with(&vcx, |v, _| v.motion.near()));
        assert_eq!(view.read_with(&vcx, |v, _| v.label.target()), None, "fading with the ticks");
        advance(&mut vcx, strip::LABEL_FADE / 2);
        assert!(opacity(&mut vcx) < 1.0);
        advance(&mut vcx, strip::LABEL_FADE);
        assert!(label(&mut vcx).is_none(), "gone, never without the magnifier off the column");
        // Back in reach off the column: shown again.
        moved(&mut vcx, point(off_x, tick_y(16)));
        advance(&mut vcx, strip::LABEL_FADE);
        assert_eq!(opacity(&mut vcx), 1.0);

        // A long title wraps at the label's widest.
        moved(&mut vcx, point(column_x, tick_y(3)));
        advance(&mut vcx, Duration::from_millis(200));
        assert_eq!(caption(&mut vcx).unwrap().title, long);
        let wrapped = label(&mut vcx).unwrap();
        let title = vcx.debug_bounds("changelog-strip-label-title").unwrap();
        assert!(wrapped.size.width <= px(LABEL_MAX_W + 0.5), "{wrapped:?}");
        assert!(title.size.height >= px(2.0 * 16.0), "several lines: {title:?}");

        // Near the body's top and foot: kept inside it.
        moved(&mut vcx, point(column_x, list.top() + px(1.0)));
        advance(&mut vcx, Duration::from_millis(200));
        let top = label(&mut vcx).unwrap();
        assert!(near(top.top(), list.top() + px(LABEL_EDGE)), "{top:?}");
        moved(&mut vcx, point(column_x, list.bottom() - px(1.0)));
        advance(&mut vcx, Duration::from_millis(200));
        let foot = label(&mut vcx).unwrap();
        assert!(near(foot.bottom(), list.bottom() - px(LABEL_EDGE)), "{foot:?} {list:?}");

        // A click on a tick still goes to its entry.
        let slot = vcx.debug_bounds("changelog-slot-20").expect("tick 20's slot");
        moved(&mut vcx, slot.center());
        vcx.simulate_click(slot.center(), gpui::Modifiers::none());
        advance(&mut vcx, spring::TIME_CAP);
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 20);
        assert_eq!(caption(&mut vcx).unwrap().title, "Entry 20");

        // Out of the column: it fades out where it is.
        let at = label(&mut vcx).unwrap();
        moved(&mut vcx, point(list.left() + px(400.0), slot.center().y));
        assert_eq!(label(&mut vcx), Some(at), "still there");
        advance(&mut vcx, strip::LABEL_FADE / 2);
        assert!(label(&mut vcx).is_some() && opacity(&mut vcx) < 1.0);
        advance(&mut vcx, strip::LABEL_FADE);
        assert!(label(&mut vcx).is_none(), "gone");

        // Under Reduce Motion: there at once, exactly at the pointer, and
        // gone at once.
        reduce.set(true);
        moved(&mut vcx, point(column_x, tick_y(8)));
        assert!(near(label(&mut vcx).expect("shown at once").center().y, tick_y(8)));
        assert_eq!(opacity(&mut vcx), 1.0);
        moved(&mut vcx, point(column_x, tick_y(25)));
        assert!(near(label(&mut vcx).unwrap().center().y, tick_y(25)), "with the pointer exactly");
        moved(&mut vcx, point(list.left() + px(400.0), tick_y(25)));
        assert!(label(&mut vcx).is_none(), "gone at once");

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[gpui::test]
    fn the_label_fades_out_nearest_a_release_and_back_in_at_an_entry(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "strip-label-release";
        let now = shelbi_state::changelog::now();
        // Entries an hour apart, a release tagged between the second and
        // the third: slots entry 0, entry 1, the release, entry 2, entry 3.
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let tagged = now - chrono::Duration::minutes(90);
        git(&repo, &["init", "-q", "-b", "main"], tagged);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "x"], tagged);
        git(&repo, &["tag", "-a", "-m", "x", "v1.0.0"], tagged);
        let config = home.join("projects").join(format!("{project}.yaml"));
        std::fs::write(
            &config,
            format!(
                "repo: {}\nmachines: []\norchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\nreleases:\n  tags: \"v*.*.*\"\n",
                repo.display()
            ),
        )
        .unwrap();
        for i in 0..4 {
            let mut e = entry(&format!("Entry {i}"), &[], "Short.");
            e.date = now - chrono::Duration::hours(i);
            add_entry(project, e).unwrap();
        }
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(900.0), px(600.0)));
        let handle = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| {
                        let mut v = ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx);
                        let c = clock.clone();
                        v.set_motion(Rc::new(move || c.get()), Rc::new(|| false));
                        v
                    })
                },
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        redraw(&mut vcx);
        let is_release = view.read_with(&vcx, |v, _| v.model.strip().iter().map(|s| matches!(s, StripSlot::Release(_))).collect::<Vec<_>>());
        assert_eq!(is_release, [false, false, true, false, false]);
        let advance = |vcx: &mut VisualTestContext, by: Duration| {
            clock.set(clock.get() + by);
            redraw(vcx);
        };
        let moved = |vcx: &mut VisualTestContext, at: gpui::Point<Pixels>| {
            vcx.simulate_mouse_move(at, None, gpui::Modifiers::none());
            redraw(vcx);
        };
        let list = vcx.debug_bounds("changelog-entries").expect("the list");
        let column_x = list.left() + px(10.0);
        let tick_y = |k: usize| list.top() + px(STRIP_INSET + k as f32 * STRIP_PITCH + 0.5);
        let label = |vcx: &mut VisualTestContext| vcx.debug_bounds("changelog-strip-label");
        let title = |vcx: &mut VisualTestContext| view.read_with(vcx, |v, _| v.label_caption.clone().map(|c| c.title));
        let opacity = |vcx: &mut VisualTestContext| view.read_with(vcx, |v, _| v.label.opacity(clock.get()));
        let target = |vcx: &mut VisualTestContext| view.read_with(vcx, |v, _| v.label.target());

        // Nearest an entry: the label shows, naming it.
        moved(&mut vcx, point(column_x, tick_y(1)));
        advance(&mut vcx, strip::LABEL_FADE * 2);
        assert_eq!(opacity(&mut vcx), 1.0);
        assert_eq!(title(&mut vcx).as_deref(), Some("Entry 1"));
        let at = label(&mut vcx).expect("shown for an entry");

        // Nearest the release: it fades out where it is, still naming the
        // entry (never the release), as it does off the column.
        moved(&mut vcx, point(column_x, tick_y(2)));
        assert_eq!(target(&mut vcx), None);
        assert_eq!(label(&mut vcx), Some(at), "no jump: still there");
        advance(&mut vcx, strip::LABEL_FADE / 2);
        let half = opacity(&mut vcx);
        assert!(0.3 < half && half < 0.7, "fading: {half}");
        assert_eq!(title(&mut vcx).as_deref(), Some("Entry 1"));
        advance(&mut vcx, strip::LABEL_FADE);
        assert!(label(&mut vcx).is_none(), "gone nearest the release");
        // Anywhere in the release's slot: still none. Its name is still
        // printed beside its tick.
        moved(&mut vcx, point(column_x, tick_y(2) + px(STRIP_PITCH * 0.4)));
        advance(&mut vcx, strip::LABEL_FADE);
        assert!(label(&mut vcx).is_none());
        assert!(vcx.debug_bounds("changelog-release-label-v1.0.0").is_some(), "the release's name");

        // Nearest the next entry: it fades back in, naming it.
        moved(&mut vcx, point(column_x, tick_y(3)));
        assert_eq!(title(&mut vcx).as_deref(), Some("Entry 2"));
        advance(&mut vcx, strip::LABEL_FADE / 2);
        let half = opacity(&mut vcx);
        assert!(0.3 < half && half < 0.7, "fading in: {half}");
        advance(&mut vcx, strip::LABEL_FADE);
        assert_eq!(opacity(&mut vcx), 1.0);

        // Across the release and back mid-fade: the fade turns from where
        // it was, never dropping out or snapping in (no flicker).
        moved(&mut vcx, point(column_x, tick_y(2)));
        advance(&mut vcx, strip::LABEL_FADE / 2);
        let before = opacity(&mut vcx);
        assert!(0.0 < before && before < 1.0, "{before}");
        moved(&mut vcx, point(column_x, tick_y(1)));
        assert!((opacity(&mut vcx) - before).abs() < 0.05, "from where it was: {before} {}", opacity(&mut vcx));
        assert_eq!(title(&mut vcx).as_deref(), Some("Entry 1"));
        advance(&mut vcx, strip::LABEL_FADE);
        assert_eq!(opacity(&mut vcx), 1.0);

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[gpui::test]
    fn a_version_header_heads_the_entries_each_release_comes_before(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "versions";
        let now = shelbi_state::changelog::now();
        let hours = |h: f64| now - chrono::Duration::minutes((h * 60.0) as i64);
        // Entry i an hour older than entry i - 1, from an hour back.
        let count = 12;
        for i in 0..count {
            // Entries 0, 3 and 8 match a search for "alpha".
            let word = if [0, 3, 8].contains(&i) { " alpha" } else { "" };
            let mut e = entry(&format!("Entry {i}{word}"), &[], "Short.");
            e.date = hours(i as f64 + 1.0);
            add_entry(project, e).unwrap();
        }
        // v9 newer than every entry, v8 and v7 between entries 2 and 3, v6
        // between 6 and 7, v0 older than every entry.
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], now);
        for (tag, ago) in [("v0", 20.0), ("v6", 7.5), ("v7", 3.6), ("v8", 3.3), ("v9", 0.5)] {
            git(&repo, &["commit", "-q", "--allow-empty", "-m", tag], hours(ago));
            git(&repo, &["tag", "-a", "-m", tag, tag], hours(ago));
        }
        std::fs::write(
            home.join("projects").join(format!("{project}.yaml")),
            format!(
                "repo: {}\nmachines: []\norchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\nreleases:\n  tags: \"v*\"\n",
                repo.display()
            ),
        )
        .unwrap();
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(900.0), px(600.0)));
        let handle = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| {
                        let mut v = ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx);
                        let c = clock.clone();
                        v.set_motion(Rc::new(move || c.get()), Rc::new(|| false));
                        v
                    })
                },
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        redraw(&mut vcx);
        let rows = |vcx: &VisualTestContext| -> Vec<String> {
            model(&view, vcx, |m| {
                m.rows()
                    .iter()
                    .map(|s| match s {
                        StripSlot::Entry { ix, .. } => ix.to_string(),
                        StripSlot::Release(r) => r.tag.clone(),
                    })
                    .collect()
            })
        };
        let ids: Vec<String> = view.read_with(&vcx, |v, _| v.model.visible().map(|e| e.id.clone()).collect());
        let entry_at = |vcx: &mut VisualTestContext, i: usize| {
            vcx.debug_bounds(Box::leak(format!("changelog-entry-{}", ids[i]).into_boxed_str()))
        };
        let version = |vcx: &mut VisualTestContext, tag: &str| {
            vcx.debug_bounds(Box::leak(format!("changelog-version-{tag}").into_boxed_str()))
        };

        // A row per entry and per release between them, as the strip's
        // slots: the newest heading the list, two stacked in one gap, none
        // for the release older than every entry.
        let all = ["v9", "0", "1", "2", "v8", "v7", "3", "4", "5", "6", "v6", "7", "8", "9", "10", "11"];
        assert_eq!(rows(&vcx), all);
        assert_eq!(model(&view, &vcx, |m| m.strip().len()), all.len());
        let list = vcx.debug_bounds("changelog-entries").expect("the list");
        // The newest release over the first entry, clear of the band: an
        // entry's room, the rule across the column, as much room again,
        // then its tag (a link chip's height) at the column's edge and its
        // day beside it, spelled out. Nothing after the day.
        let v9 = version(&mut vcx, "v9").expect("the newest release's header");
        let label = vcx.debug_bounds("changelog-version-label-v9").expect("its tag");
        let day = vcx.debug_bounds("changelog-version-day-v9").expect("its day");
        let rule = vcx.debug_bounds("changelog-version-rule-v9").expect("its rule");
        let first = entry_at(&mut vcx, 0).expect("the first entry");
        assert_eq!(v9.top(), list.top());
        assert_eq!(rule.top(), v9.top() + px(ENTRY_PAD_Y));
        assert_eq!(rule.size.height, px(1.0));
        assert_eq!((rule.left(), rule.right()), (first.left(), first.right()), "across the column");
        assert_eq!(label.top(), rule.bottom() + px(VERSION_RULE_GAP), "the tag under the rule");
        assert_eq!(VERSION_RULE_GAP, ENTRY_PAD_Y, "as far from the rule as from the entry under it");
        assert_eq!(label.size.height, px(ButtonSize::Small.height()), "a link chip's height");
        assert_eq!(v9.bottom(), label.bottom(), "nothing under the tag but the entry's own room");
        assert_eq!(v9.bottom(), first.top(), "right over the entry it heads");
        assert_eq!(label.left(), first.left(), "in the column");
        assert_eq!(day.left(), label.right() + px(VERSION_DATE_GAP));
        assert_eq!(day.center().y, label.center().y);
        assert!(rule.bottom() < label.top() && rule.bottom() < day.top(), "the rule over the line, not on it");
        assert!(day.right() < first.right(), "the day ends the line");
        // The tag's tooltip spells the day out.
        vcx.simulate_mouse_move(label.center(), None, gpui::Modifiers::none());
        vcx.executor().advance_clock(Duration::from_millis(600));
        redraw(&mut vcx);
        assert!(vcx.debug_bounds("tooltip").is_some(), "the tag's tooltip");
        vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, gpui::Modifiers::none());
        assert!(version(&mut vcx, "v0").is_none(), "older than every entry: no header");
        // The header's spot never doubles the line: entry 2, over v8,
        // draws no divider, so it stands a rule shorter than entry 1 (the
        // same text, over entry 2).
        let (one, two) = (entry_at(&mut vcx, 1).expect("entry 1"), entry_at(&mut vcx, 2).expect("entry 2"));
        assert_eq!(one.size.height - two.size.height, px(1.0));
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 0, "a header at the top: its entry is current");
        assert!(vcx.debug_bounds("changelog-slot-1").zip(vcx.debug_bounds("changelog-tick-current")).is_some_and(|(s, t)| s.top() < t.top() && t.bottom() < s.bottom()));

        // J steps entry to entry, an entry under headers coming into view
        // with them over it; K steps back the same way.
        let press = |vcx: &mut VisualTestContext, nav: Nav| {
            view.update_in(vcx, |v, window, cx| v.navigate(nav, window, cx));
            redraw(vcx);
            view.read_with(vcx, |v, _| v.scroll_top())
        };
        let top = press(&mut vcx, Nav::NextEntry);
        assert_eq!((top.item_ix, top.offset_in_item), (2, Pixels::ZERO));
        press(&mut vcx, Nav::NextEntry);
        let top = press(&mut vcx, Nav::NextEntry);
        assert_eq!((top.item_ix, top.offset_in_item), (4, Pixels::ZERO), "v8 and v7 over entry 3");
        assert_eq!(version(&mut vcx, "v8").map(|b| b.top()), Some(list.top()));
        let (v8, v7, three) = (
            version(&mut vcx, "v8").unwrap(),
            version(&mut vcx, "v7").unwrap(),
            entry_at(&mut vcx, 3).unwrap(),
        );
        // Stacked: one tag under the other under the first one's rule, a
        // small gap between them.
        assert_eq!(v8.bottom(), v7.top());
        assert_eq!(v7.bottom(), three.top());
        assert!(vcx.debug_bounds("changelog-version-rule-v8").is_some());
        assert!(vcx.debug_bounds("changelog-version-rule-v7").is_none(), "one rule over the stack");
        assert_eq!(v8.size.height - v7.size.height, px(1.0 + VERSION_RULE_GAP + VERSION_STACK_GAP));
        let (t8, t7) = (
            vcx.debug_bounds("changelog-version-label-v8").unwrap(),
            vcx.debug_bounds("changelog-version-label-v7").unwrap(),
        );
        assert_eq!(t7.top() - t8.bottom(), px(VERSION_STACK_GAP));
        assert_eq!(t7.left(), t8.left());
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 3);
        let top = press(&mut vcx, Nav::NextEntry);
        assert_eq!(top.item_ix, 7);
        let top = press(&mut vcx, Nav::PreviousEntry);
        assert_eq!((top.item_ix, top.offset_in_item), (4, Pixels::ZERO));
        // The month under the page's name follows the entry, not the header.
        assert_eq!(view.read_with(&vcx, |v, _| v.subtitle()), Some(view.read_with(&vcx, |v, _| v.model.visible().nth(3).unwrap().date.format("%B %Y").to_string())));

        // A click on a release's tick glides its header to the top; the
        // entry it heads is the current one.
        let slot = vcx.debug_bounds("changelog-slot-10").expect("v6's slot");
        vcx.simulate_click(slot.center(), gpui::Modifiers::none());
        redraw(&mut vcx);
        clock.set(clock.get() + spring::TIME_CAP);
        redraw(&mut vcx);
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        assert_eq!((top.item_ix, top.offset_in_item), (10, Pixels::ZERO));
        assert_eq!(version(&mut vcx, "v6").map(|b| b.top()), Some(list.top()));
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 7);
        let current = vcx.debug_bounds("changelog-tick-current").expect("the current tick");
        let seven = vcx.debug_bounds("changelog-slot-11").expect("entry 7's slot");
        assert!(seven.top() < current.top() && current.bottom() < seven.bottom(), "{seven:?} {current:?}");
        // An entry's tick still puts the entry itself at the top.
        let slot = vcx.debug_bounds("changelog-slot-6").expect("entry 3's slot");
        vcx.simulate_click(slot.center(), gpui::Modifiers::none());
        redraw(&mut vcx);
        clock.set(clock.get() + spring::TIME_CAP);
        redraw(&mut vcx);
        let top = view.read_with(&vcx, |v, _| v.scroll_top());
        assert_eq!((top.item_ix, top.offset_in_item), (6, Pixels::ZERO));
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 3);

        // The reader's progress counts the header rows: 1 just as the last
        // entry's top reaches the view's bottom.
        let viewport = view.read_with(&vcx, |v, _| v.list.state.viewport_bounds());
        view.update(&mut vcx, |v, cx| {
            v.drop_pick();
            v.list.state.scroll_to_end();
            cx.notify();
        });
        redraw(&mut vcx);
        assert_eq!(view.read_with(&vcx, |v, _| v.strip_drawn.1), 1.0);
        view.update(&mut vcx, |v, cx| {
            v.list.state.scroll_by(-viewport.size.height);
            cx.notify();
        });
        redraw(&mut vcx);
        let last = all.len() - 1;
        let below = view
            .read_with(&vcx, |v, _| v.list.state.bounds_for_item(last))
            .map(|b| b.top() - viewport.bottom())
            .expect("the last entry laid out under the view");
        assert!(view.read_with(&vcx, |v, _| v.strip_drawn.1) < 1.0);
        view.update(&mut vcx, |v, cx| {
            v.list.state.scroll_by(below);
            cx.notify();
        });
        redraw(&mut vcx);
        let progress = view.read_with(&vcx, |v, _| v.strip_drawn.1);
        assert!((progress - 1.0).abs() < 1e-3, "{progress}");

        // A search: headers only between the matching entries.
        view.update_in(&mut vcx, |v, window, cx| v.search_for("alpha", window, cx));
        redraw(&mut vcx);
        assert_eq!(rows(&vcx), ["v9", "0", "v8", "v7", "1", "v6", "2"]);
        assert!(version(&mut vcx, "v8").is_some());
        assert!(version(&mut vcx, "v0").is_none());

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A click on a far tick lands its row's top exactly at the view's
    /// top, through rows of every height (tall images, long bodies, short
    /// ones) measured only on the way, past the pages loaded, and near the
    /// end of one (where the row under the entries loads the next page
    /// mid-glide); release ticks and entry ticks both, down and up.
    #[gpui::test]
    fn a_click_on_a_far_tick_lands_its_row_exactly_at_the_top(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        let project = "landing";
        let now = shelbi_state::changelog::now();
        let hours = |h: f64| now - chrono::Duration::minutes((h * 60.0) as i64);
        let src = home.join("src");
        std::fs::create_dir_all(&src).unwrap();
        image::RgbaImage::from_pixel(500, 640, image::Rgba([40, 80, 120, 255]))
            .save(src.join("tall.png"))
            .unwrap();
        // Entry i an hour older than entry i - 1: every fourth from 12 on
        // with a tall image, every fourth after it a long body, the rest
        // short; the last few of the first page short, so the rows under
        // the release over entry 46 don't fill the view.
        let count = changelog::PAGE_SIZE + 20;
        let long = "A paragraph that runs on for a while about what shipped.\n\n".repeat(8);
        for i in 0..count {
            let body = if i >= 13 && i % 4 == 1 && i < 46 { long.as_str() } else { "Short." };
            let mut e = entry(&format!("Entry {i}"), &[], body);
            e.date = hours(i as f64 + 1.0);
            let added = add_entry(project, e).unwrap();
            if i >= 12 && i % 4 == 0 && i < 46 || (52..60).contains(&i) {
                let files = shelbi_state::changelog::prepare_attachments(&[shelbi_state::changelog::NewAttachment {
                    source: src.join("tall.png"),
                    attach_as: shelbi_state::changelog::AttachAs::Image,
                    alt: Some("A tall one".into()),
                }])
                .unwrap();
                shelbi_state::changelog::attach_files(&added, &files).unwrap();
            }
        }
        // v3 between entries 10 and 11, v2 between 45 and 46 (near the end
        // of the first page), v1 between 60 and 61 (past it).
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"], now);
        for (tag, ago) in [("v1", 61.5), ("v2", 46.5), ("v3", 11.5)] {
            git(&repo, &["commit", "-q", "--allow-empty", "-m", tag], hours(ago));
            git(&repo, &["tag", "-a", "-m", tag, tag], hours(ago));
        }
        std::fs::write(
            home.join("projects").join(format!("{project}.yaml")),
            format!(
                "repo: {}\nmachines: []\norchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\nreleases:\n  tags: \"v*\"\n",
                repo.display()
            ),
        )
        .unwrap();
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let clock = Rc::new(std::cell::Cell::new(Instant::now()));
        let reduce = Rc::new(std::cell::Cell::new(false));
        // Tall enough for every tick to fit the strip's room.
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(900.0), px(900.0)));
        let handle = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|cx| {
                        let mut v = ChangelogView::new(&shelbi_orchestrator::source::local_handle(project), cx);
                        let (c, r) = (clock.clone(), reduce.clone());
                        v.set_motion(Rc::new(move || c.get()), Rc::new(move || r.get()));
                        v
                    })
                },
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        redraw(&mut vcx);
        let rows = model(&view, &vcx, |m| m.strip().len());
        assert_eq!(rows, count + 3);
        assert!(view.read_with(&vcx, |v, _| v.strip_extent.0 <= v.strip_extent.1), "every tick in the room");
        let ids: Vec<String> = model(&view, &vcx, |m| m.data().unwrap().entries.iter().map(|e| e.id.clone()).collect());
        // The rows: entries 0 to 10, v3, 11 to 45, v2, 46 to 60, v1, the rest.
        let row_of_entry = |i: usize| i + [11, 46, 61].iter().filter(|&&r| i >= r).count();
        let (v3, v2, v1) = (11, 47, 63);
        let row_selector = |k: usize| -> &'static str {
            let name = match k {
                11 => "changelog-version-v3".to_string(),
                47 => "changelog-version-v2".to_string(),
                63 => "changelog-version-v1".to_string(),
                _ => {
                    let i = (0..count).find(|&i| row_of_entry(i) == k).expect("an entry's row");
                    format!("changelog-entry-{}", ids[i])
                }
            };
            Box::leak(name.into_boxed_str())
        };
        // Back to the first page, at the top.
        let reset = |vcx: &mut VisualTestContext| {
            view.update_in(vcx, |v, window, cx| {
                v.search_for("zzz", window, cx);
                v.search_for("", window, cx);
            });
            redraw(vcx);
            assert_eq!(model(&view, vcx, |m| m.visible().count()), changelog::PAGE_SIZE);
            let top = view.read_with(vcx, |v, _| v.scroll_top());
            assert_eq!((top.item_ix, top.offset_in_item), (0, Pixels::ZERO));
        };
        let frame = Duration::from_millis(16);
        // Click slot `k` and run frames until well past the glide: the
        // row's top below the view's at each frame it is laid out.
        let glide_to = |vcx: &mut VisualTestContext, k: usize| -> Vec<Option<f32>> {
            let slot = vcx.debug_bounds(Box::leak(format!("changelog-slot-{k}").into_boxed_str())).expect("the slot");
            vcx.simulate_click(slot.center(), gpui::Modifiers::none());
            let at = |vcx: &mut VisualTestContext| {
                view.read_with(vcx, |v, _| {
                    let top = v.list.state.viewport_bounds().top();
                    v.list.state.bounds_for_item(k).map(|b| (b.top() - top).as_f32())
                })
            };
            let mut seen = Vec::new();
            redraw(vcx);
            seen.push(at(vcx));
            let mut run = Duration::ZERO;
            while run < spring::TIME_CAP + 4 * frame {
                clock.set(clock.get() + frame);
                run += frame;
                redraw(vcx);
                seen.push(at(vcx));
            }
            seen
        };
        let landed = |vcx: &mut VisualTestContext, k: usize, what: &str| {
            let top = view.read_with(vcx, |v, _| v.scroll_top());
            assert_eq!((top.item_ix, top.offset_in_item), (k, Pixels::ZERO), "{what}: the row at the top");
            let list = view.read_with(vcx, |v, _| v.list.state.viewport_bounds());
            let row = vcx.debug_bounds(row_selector(k)).expect("the row is drawn");
            assert!((row.top() - list.top()).abs() <= px(1.0), "{what}: {row:?} at the top of {list:?}");
        };
        // The glide eased in and ended where it was going, within its time
        // cap: no jump at the end to make up for heights it guessed.
        let smooth = |seen: &[Option<f32>], what: &str| {
            let frames = (spring::TIME_CAP.as_millis() / frame.as_millis()) as usize;
            let landed = seen.iter().position(|y| y.is_some_and(|y| y.abs() < 0.5)).expect("it lands");
            assert!(landed > 2 && landed <= frames + 1, "{what}: landed within its cap: {seen:?}");
            let mid = seen[landed / 2].expect("laid out halfway");
            assert!(mid.abs() > 1.0, "{what}: still on its way halfway: {seen:?}");
            let before = seen[landed - 1].expect("laid out");
            assert!(before.abs() < 6.0, "{what}: no jump at the end: {seen:?}");
            assert!(seen[landed..].iter().all(|y| y.is_some_and(|y| y.abs() < 0.5)), "{what}: stays: {seen:?}");
        };

        // From the top, the release near the end of the first page, the
        // tall rows over it measured only on the way.
        let seen = glide_to(&mut vcx, v2);
        landed(&mut vcx, v2, "v2 from the top");
        smooth(&seen, "v2 from the top");
        let frames_to = |seen: &[Option<f32>]| seen.iter().position(|y| y.is_some_and(|y| y.abs() < 0.5)).unwrap();
        let far = frames_to(&seen);
        assert_eq!(view.read_with(&vcx, |v, _| v.top_entry()), 46);

        // From the top, the release past the first page: its page loads.
        reset(&mut vcx);
        let seen = glide_to(&mut vcx, v1);
        assert_eq!(model(&view, &vcx, |m| m.visible().count()), count, "its page loaded");
        landed(&mut vcx, v1, "v1 past the first page");
        smooth(&seen, "v1 past the first page");

        // From there, up to an entry over the tall rows.
        let up = row_of_entry(14);
        let seen = glide_to(&mut vcx, up);
        landed(&mut vcx, up, "entry 14 from v1");
        assert!(seen.last().unwrap().is_some_and(|y| y.abs() < 0.5), "{seen:?}");

        // From the top, an entry tick near the end of the first page.
        reset(&mut vcx);
        let down = row_of_entry(48);
        let seen = glide_to(&mut vcx, down);
        landed(&mut vcx, down, "entry 48 from the top");
        smooth(&seen, "entry 48 from the top");
        // And from there, the release far up.
        let seen = glide_to(&mut vcx, v3);
        landed(&mut vcx, v3, "v3 from entry 48");
        assert!(seen.last().unwrap().is_some_and(|y| y.abs() < 0.5), "{seen:?}");
        // The next row, just under: there in a few frames, sooner than a
        // far one.
        let seen = glide_to(&mut vcx, v3 + 1);
        landed(&mut vcx, v3 + 1, "entry 11 from v3");
        let near = frames_to(&seen);
        assert!(near <= 12 && near * 2 < far, "{near} vs {far} frames: {seen:?}");

        // Under Reduce Motion: at once, and exactly.
        reduce.set(true);
        reset(&mut vcx);
        let slot = vcx.debug_bounds("changelog-slot-47").expect("v2's slot");
        vcx.simulate_click(slot.center(), gpui::Modifiers::none());
        redraw(&mut vcx);
        landed(&mut vcx, v2, "v2 under Reduce Motion");

        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn adjacent_releases_name_every_other_tick() {
        // A release, an entry, then three releases in a row.
        let slots = [true, false, true, true, true];
        let named: Vec<bool> = [0, 2, 3, 4].iter().map(|&k| release_named(k, |j| slots[j])).collect();
        assert_eq!(named, [true, true, false, true]);
    }

    #[gpui::test]
    fn an_empty_changelog_says_so(cx: &mut TestAppContext) {
        let _env = crate::test_env::lock();
        let home = std::env::temp_dir().join(format!("shbcl-{}-{}", std::process::id(), line!()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        cx.update(|cx| {
            cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Light, gpui::WindowAppearance::Light));
            gpui_kit::init(cx);
        });
        let handle = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&shelbi_orchestrator::source::local_handle("cl-empty"), cx)))
                .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        let view = handle.root(&mut vcx).unwrap();
        settle(&view, &mut vcx);
        assert!(!model(&view, &vcx, |m| m.is_loading()), "the read lands");
        // No `changelog:` block and no entries: the set-up screen, on the
        // orphan branch by default.
        assert!(vcx.debug_bounds("changelog-setup").is_some());
        assert!(vcx.debug_bounds("changelog-empty").is_none());
        for selector in ["changelog-setup-title", "changelog-storage-branch", "changelog-storage-branch-field", "changelog-setup-button"] {
            assert!(vcx.debug_bounds(selector).is_some(), "{selector}");
        }
        let setup = view.read_with(&vcx, |v, _| v.setup()).expect("the set-up screen");
        // Set up: the hub (a fake here) writes the block; the page reads
        // the changelog again at once and shows it, empty.
        let config = home.join("projects").join("cl-empty.yaml");
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        let ask: shelbi_app::changelog_storage::Ask = std::sync::Arc::new(move |req| {
            use shelbi_app::changelog_storage::{StorageReply, StorageRequest, StorageStatus};
            log.lock().unwrap().push(req.clone());
            let mut status = StorageStatus::default();
            if let StorageRequest::Configure { config: block, .. } = req {
                std::fs::write(
                    &config,
                    "repo: /tmp/cl-empty-repo\nmachines: []\norchestrator: { runner: claude }\nagent_runners:\n  claude: { command: claude, flags: [] }\nchangelog:\n  source: state\n",
                )
                .unwrap();
                status.config = Some(block);
            }
            StorageReply::Status(status)
        });
        setup.update_in(&mut vcx, |v, window, cx| v.set_ask_for_test(ask, window, cx));
        settle(&view, &mut vcx);
        assert_eq!(setup.read_with(&vcx, |v, _| v.form().source()), shelbi_core::ChangelogSource::Branch);
        setup.update_in(&mut vcx, |v, window, cx| v.apply(false, window, cx));
        for _ in 0..3 {
            settle(&view, &mut vcx);
        }
        let configured = asked
            .lock()
            .unwrap()
            .iter()
            .find_map(|r| match r {
                shelbi_app::changelog_storage::StorageRequest::Configure { config, .. } => Some(config.clone()),
                _ => None,
            });
        assert_eq!(configured.map(|c| c.branch_name().to_string()), Some("docs/changelog".into()));
        assert!(vcx.debug_bounds("changelog-setup").is_none(), "set up");
        assert!(vcx.debug_bounds("changelog-empty").is_some());
        assert_eq!(view.read_with(&vcx, |v, _| v.subtitle()), None);
        view.update(&mut vcx, |v, _| v.stop_workers());
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&home);
    }
}
