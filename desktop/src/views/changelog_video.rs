//! The Changelog page's videos: `![caption](assets/…/demo.mp4)`, what
//! `shelbi changelog add --video` writes, drawn where it sits by
//! `views::markdown`'s figures, which hand each one here ([`picture`]).
//!
//! On macOS ([`video::SUPPORTED`]) a video plays in its place. At rest it is
//! its first frame with a play button and its length; a click plays it, and
//! another click, or Space right after one, pauses it. While the pointer is
//! over it, or it's paused partway, a control row lies along its foot: play or
//! pause, a bar to seek with, and the time. At its end it goes back to rest.
//! Anywhere else, and for a video macOS can't play, it's a card with a play
//! button, the file's name and its size, and a click opens it in the system's
//! player. A remote project's video is that card too, until a click copies it
//! here (`crate::far_files`, as an attachment is); then it plays in place.
//!
//! **What it costs.** One [`Videos`] holds the page's. A first frame is read
//! off the UI thread, [`READS`] at a time, and only once its place is within
//! [`NEAR`] of the view; the page keeps up to [`KEPT`] of them, and every
//! size, so scrolling back moves nothing. A player exists from the first
//! click until its video ends or the page is left. Only the video that's
//! playing asks for frames ([`Videos::tick`]): the page is drawn again when
//! one is due, and not at all once nothing plays.
//!
//! **What stops it.** Each draw says which videos are in view
//! ([`Videos::drew`]), so one that the last draw didn't show is paused.
//! Leaving the page (another view, another tab) lets go of every player
//! ([`Videos::leave`], which the window calls when a frame doesn't draw the
//! page), as dropping the page does. Starting a video pauses the one playing,
//! in any window ([`Playing`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, prelude::*, px, relative, AnyElement, App, Bounds, Context, DispatchPhase, Entity, EntityId,
    FocusHandle, FontFeatures, Global, HitboxBehavior, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, SharedString, WeakEntity, Window,
};
use shelbi_app::changelog::ImageSource;
use shelbi_app::changelog_files::short_name;
use shelbi_app::far_files::FarFile;
use shelbi_state::changelog::format_size;

use super::changelog::FILE_NAME_MAX;
use super::markdown::{fit, placeholder};
use crate::assets::{glyph, glyphs, Glyph};
use crate::platform::video::{self, Clip, Frame, Player, Problem};
use crate::theme::style::{Type, Typography};
use crate::theme::Theme;

/// How far out of view a video's first frame is read.
const NEAR: f32 = 200.0;
/// The first frames read at once.
const READS: usize = 2;
/// The first frames kept, at up to 1.6 MB each, and how long past its last
/// draw one is safe from being let go.
const KEPT: usize = 24;
const KEPT_FOR: Duration = Duration::from_secs(2);
/// The videos kept paused partway; past it the one played longest ago goes
/// back to its start.
const PLAYERS: usize = 4;
/// How long a seek's frame is waited for.
const SEEK_WAIT: Duration = Duration::from_secs(1);
/// The page is drawn this often while a video plays, new frame or not: how
/// soon one scrolled out of view is noticed.
const PULSE: Duration = Duration::from_millis(200);
/// How long after its copy arrives, or its first frame, a clicked video
/// still starts.
const START_WITHIN: Duration = Duration::from_secs(1);
/// How near its length, in seconds, a video counts as ended.
const END: f64 = 0.02;

/// The corner radius of the figures (`rounded_md`), and the picture's within
/// their 1px border: half a pixel under the border's inner edge.
const RADIUS: f32 = 6.0;
const PICTURE_RADIUS: f32 = RADIUS - 1.5;
const PLAY_BUTTON: f32 = 48.0;
const ROW_H: f32 = 32.0;
const ROW_INSET: f32 = 8.0;
const BAR_H: f32 = 16.0;
const KNOB: f32 = 10.0;
/// Narrower than this, the control row leaves out the time.
const TIME_ROOM: f32 = 240.0;

/// Reads a file ([`video::read`]; tests' fakes).
pub type Read = Arc<dyn Fn(&Path) -> Result<Clip, Problem> + Send + Sync>;

/// A video of a figure, as parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFile {
    pub name: String,
    pub size: Option<u64>,
}

/// The page whose video plays now, in the whole app.
struct Playing(WeakEntity<Videos>);
impl Global for Playing {}

/// One video file on the page.
#[derive(Default)]
struct Item {
    /// Its size in pixels and its length, once read: kept while its first
    /// frame isn't, so its place never changes.
    known: Option<(f32, f32, f64)>,
    clip: Option<Clip>,
    problem: Option<Problem>,
    reading: bool,
    player: Option<Box<dyn Player>>,
    /// The frame it's on, when it isn't the first.
    frame: Option<Frame>,
    position: f64,
    running: bool,
    /// It was sought, and its frame hasn't come: when to stop waiting.
    seeking: Option<Instant>,
    /// In view in the draws since the last tick.
    seen: bool,
    /// When it was last near the view.
    near_at: Option<Instant>,
    /// When it last started.
    started_at: Option<Instant>,
    /// The view that draws it.
    view: Option<EntityId>,
    /// Where it was last drawn (the offscreen checks).
    #[cfg(feature = "visual-check")]
    at: Bounds<Pixels>,
}

impl Item {
    fn duration(&self) -> f64 {
        self.known.map_or(0.0, |(_, _, duration)| duration)
    }

    /// Back to its first frame, its player let go.
    fn rest(&mut self) {
        self.player = None;
        self.frame = None;
        self.position = 0.0;
        self.running = false;
        self.seeking = None;
    }
}

/// The bar being dragged.
struct Drag {
    path: PathBuf,
    /// It was playing: it goes on when the bar is let go.
    resume: bool,
}

/// A click whose video isn't here yet, or isn't read.
struct Waiting {
    path: PathBuf,
    until: Option<Instant>,
}

/// A video as the offscreen checks find it.
#[cfg(feature = "visual-check")]
pub struct Found {
    pub at: Bounds<Pixels>,
    /// Its first frame is read.
    pub ready: bool,
    /// It has a player: it's playing, or paused partway.
    pub open: bool,
    pub running: bool,
    pub position: f64,
}

/// The videos of one Changelog page.
pub struct Videos {
    read: Read,
    supported: bool,
    /// The page's keys: a click on a video takes them.
    focus: FocusHandle,
    items: HashMap<PathBuf, Item>,
    reading: usize,
    /// The views that drew a video whose first frame has to wait its turn.
    queued: HashSet<EntityId>,
    /// The video that's playing, or was sought and waits for its frame.
    active: Option<PathBuf>,
    /// Space's: the last one clicked, until something else is.
    armed: Option<PathBuf>,
    hovered: Option<PathBuf>,
    drag: Option<Drag>,
    waiting: Option<Waiting>,
    /// Counts what the user asked for, so a copy that arrives after they
    /// moved on starts nothing.
    asked: u64,
    ticking: bool,
    /// When the last tick asked for a draw, and what time it showed.
    pulsed: Option<(Instant, u64)>,
}

impl Videos {
    pub fn new(focus: FocusHandle) -> Self {
        Videos {
            read: Arc::new(video::read),
            supported: video::SUPPORTED,
            focus,
            items: HashMap::new(),
            reading: 0,
            queued: HashSet::new(),
            active: None,
            armed: None,
            hovered: None,
            drag: None,
            waiting: None,
            asked: 0,
            ticking: false,
            pulsed: None,
        }
    }

    /// Over a fake reader and its players, on a system that plays videos or
    /// one that doesn't.
    #[cfg(test)]
    pub fn set_reader(&mut self, read: Read, supported: bool) {
        self.read = read;
        self.supported = supported;
        self.items.clear();
    }

    /// The page's videos, down the page.
    #[cfg(feature = "visual-check")]
    pub fn offscreen(&self) -> Vec<Found> {
        let mut found: Vec<Found> = self
            .items
            .values()
            .map(|i| Found {
                at: i.at,
                ready: i.clip.is_some(),
                open: i.player.is_some(),
                running: i.running,
                position: i.position,
            })
            .collect();
        found.sort_by(|a, b| a.at.top().as_f32().total_cmp(&b.at.top().as_f32()));
        found
    }

    /// Whether anything is held that leaving the page lets go of.
    pub fn is_held(&self) -> bool {
        self.waiting.is_some() || self.items.values().any(|i| i.player.is_some())
    }

    /// The page isn't shown any more: stop, and let go of every player.
    pub fn leave(&mut self) {
        self.asked += 1;
        self.active = None;
        self.armed = None;
        self.hovered = None;
        self.drag = None;
        self.waiting = None;
        for item in self.items.values_mut() {
            item.rest();
            // Tried again when the page is: the file may be back.
            item.problem = None;
        }
    }

    /// A press somewhere, or another key: Space is the page's again.
    pub fn disarm(&mut self) {
        self.armed = None;
    }

    /// Whether Space is a video's now.
    pub fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    /// Space: play or pause the video clicked last, if that was the last
    /// thing done. Whether it was.
    pub fn space(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(path) = self.armed.clone() else {
            return false;
        };
        self.toggle(&path, window, cx);
        true
    }

    fn notify(&self, path: &Path, cx: &mut Context<Self>) {
        if let Some(view) = self.items.get(path).and_then(|i| i.view) {
            App::notify(cx, view);
        }
    }

    fn click(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.toggle(path, window, cx);
        self.armed = Some(path.to_path_buf());
    }

    fn toggle(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.asked += 1;
        if self.items.get(path).is_some_and(|i| i.running) {
            self.pause(cx);
        } else {
            self.start(path, window, cx);
        }
    }

    /// Pause the video that's playing.
    fn pause(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        let Some(path) = self.active.take() else {
            return;
        };
        if let Some(item) = self.items.get_mut(&path) {
            if let Some(player) = &mut item.player {
                player.pause();
                if item.running && item.seeking.is_none() {
                    item.position = player.time();
                }
            }
            item.running = false;
            item.seeking = None;
        }
        self.notify(&path, cx);
    }

    fn start(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.waiting = None;
        // One at a time: here, and in every window.
        self.pause(cx);
        let this = cx.weak_entity();
        if let Some(other) = cx.try_global::<Playing>().map(|p| p.0.clone()).filter(|other| *other != this) {
            let _ = other.update(cx, |other, cx| other.pause(cx));
        }
        cx.set_global(Playing(this));
        let now = cx.background_executor().now();
        let Some(item) = self.items.get_mut(path) else {
            return;
        };
        let Some(clip) = &item.clip else {
            // Its first frame is being read (again).
            self.waiting = Some(Waiting { path: path.to_path_buf(), until: None });
            return;
        };
        let player = item.player.get_or_insert_with(|| (clip.open)());
        player.play();
        item.running = true;
        item.started_at = Some(now);
        self.watch(path, window, cx);
        self.drop_oldest_players();
        self.notify(path, cx);
    }

    fn drop_oldest_players(&mut self) {
        let mut held: Vec<_> = self.items.values_mut().filter(|i| i.player.is_some()).collect();
        if held.len() > PLAYERS {
            held.sort_by_key(|i| std::cmp::Reverse(i.started_at));
            held.into_iter().skip(PLAYERS).for_each(Item::rest);
        }
    }

    /// Go to `seconds` of `path`, playing or not.
    fn seek(&mut self, path: &Path, seconds: f64, window: &mut Window, cx: &mut Context<Self>) {
        let until = cx.background_executor().now() + SEEK_WAIT;
        let Some(item) = self.items.get_mut(path) else {
            return;
        };
        let to = seconds.clamp(0.0, (item.duration() - END * 2.0).max(0.0));
        let Some(player) = &mut item.player else {
            return;
        };
        player.seek(to);
        item.position = to;
        item.seeking = Some(until);
        self.watch(path, window, cx);
        self.notify(path, cx);
    }

    fn grab(&mut self, path: &Path, at: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.asked += 1;
        window.focus(&self.focus, cx);
        self.armed = Some(path.to_path_buf());
        let resume = self.items.get(path).is_some_and(|i| i.running);
        if resume {
            // Silent while it's dragged.
            self.pause(cx);
        }
        self.drag = Some(Drag { path: path.to_path_buf(), resume });
        self.drag_to(at, window, cx);
    }

    /// The bar being dragged is at `at`, 0 to 1 along it.
    fn drag_to(&mut self, at: f64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.drag.as_ref().map(|d| d.path.clone()) {
            let duration = self.items.get(&path).map_or(0.0, Item::duration);
            self.seek(&path, at.clamp(0.0, 1.0) * duration, window, cx);
        }
    }

    fn let_go(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if drag.resume {
            let seeking = self.items.get(&drag.path).and_then(|i| i.seeking);
            self.start(&drag.path, window, cx);
            // Still on its way there: the player's time is the old one.
            if let Some(item) = self.items.get_mut(&drag.path) {
                item.seeking = seeking;
            }
        }
        self.notify(&drag.path, cx);
    }

    /// `path` was drawn: `near` the view, or `seen` in it.
    fn drew(&mut self, path: &Path, near: bool, seen: bool, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let view = window.current_view();
        let item = self.items.entry(path.to_path_buf()).or_default();
        item.view = Some(view);
        item.seen |= seen;
        let ready = item.clip.is_some();
        if near {
            item.near_at = Some(now);
            if !ready && item.problem.is_none() && !item.reading {
                if self.reading < READS {
                    item.reading = true;
                    self.reading += 1;
                    self.read_clip(path.to_path_buf(), cx);
                } else {
                    self.queued.insert(view);
                }
            }
        }
        // It was clicked before it could play: now, if it's still in view.
        if ready && self.waiting.as_ref().is_some_and(|w| w.path == path) {
            let waiting = self.waiting.take().expect("just seen");
            if seen && waiting.until.is_none_or(|until| now <= until) {
                let (this, path) = (cx.weak_entity(), path.to_path_buf());
                window.defer(cx, move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.start(&path, window, cx));
                });
            }
        }
    }

    fn read_clip(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let read = self.read.clone();
        cx.spawn(async move |this, cx| {
            let file = path.clone();
            let clip = cx.background_executor().spawn(async move { read(&file) }).await;
            let _ = this.update(cx, |this, cx| this.landed(path, clip, cx));
        })
        .detach();
    }

    fn landed(&mut self, path: PathBuf, clip: Result<Clip, Problem>, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        self.reading = self.reading.saturating_sub(1);
        if let Some(waiting) = self.waiting.as_mut().filter(|w| w.path == path) {
            waiting.until = Some(now + START_WITHIN);
        }
        let item = self.items.entry(path.clone()).or_default();
        item.reading = false;
        match clip {
            Ok(clip) => {
                item.known = Some((clip.width, clip.height, clip.duration));
                item.clip = Some(clip);
            }
            Err(problem) => item.problem = Some(problem),
        }
        self.drop_old_frames(now);
        self.notify(&path, cx);
        for view in std::mem::take(&mut self.queued) {
            App::notify(cx, view);
        }
    }

    fn drop_old_frames(&mut self, now: Instant) {
        let held = self.items.values().filter(|i| i.clip.is_some()).count();
        let mut old: Vec<_> = self
            .items
            .values_mut()
            .filter(|i| i.clip.is_some() && i.player.is_none())
            .filter(|i| i.near_at.is_none_or(|at| now.duration_since(at) > KEPT_FOR))
            .collect();
        old.sort_by_key(|i| i.near_at);
        for item in old.into_iter().take(held.saturating_sub(KEPT)) {
            item.clip = None;
        }
    }

    // ---- frames ---------------------------------------------------------------

    /// Follow `path`'s player from the next frame on.
    fn watch(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.active = Some(path.to_path_buf());
        self.pulsed = None;
        self.next_tick(window, cx);
    }

    fn next_tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ticking {
            self.ticking = true;
            // Weak: a window's callbacks don't keep its videos playing.
            let this = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.ticking = false;
                    this.tick(window, cx);
                });
            });
        }
    }

    /// Once a frame while a video plays or a seek's frame is on its way: take
    /// the frame that's due and have the page drawn, and stop when it ended or
    /// the page's last draw didn't show it.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let Some(path) = self.active.clone() else {
            return;
        };
        let Some(item) = self.items.get_mut(&path).filter(|i| i.player.is_some()) else {
            self.active = None;
            return;
        };
        if self.pulsed.is_some() && !item.seen {
            // Scrolled out of view.
            self.pause(cx);
            self.armed = None;
            return;
        }
        let player = item.player.as_mut().expect("filtered");
        if player.failed() {
            item.rest();
            item.problem = Some(Problem::Unplayable);
            self.active = None;
            return self.notify(&path, cx);
        }
        let frame = player.frame();
        let new = frame.is_some();
        if new {
            item.frame = frame;
            item.seeking = None;
        } else if item.seeking.is_some_and(|until| now >= until) {
            item.seeking = None;
        }
        if item.running && item.seeking.is_none() {
            let (time, duration) = (player.time(), item.known.map_or(0.0, |(_, _, d)| d));
            let stopped = !player.running();
            if time >= duration - END || (stopped && time >= duration - 0.5) {
                item.rest();
                self.active = None;
                return self.notify(&path, cx);
            }
            item.position = time;
            if stopped {
                // The system stopped it (its sound went elsewhere).
                return self.pause(cx);
            }
        }
        let second = item.position as u64;
        let due = self.pulsed.is_none_or(|(at, shown)| shown != second || now.duration_since(at) >= PULSE);
        let going = item.running || item.seeking.is_some();
        if new || due {
            // The draw this asks for says whether it's still in view.
            item.seen = false;
            self.pulsed = Some((now, second));
            self.notify(&path, cx);
        }
        if going {
            self.next_tick(window, cx);
        } else {
            self.active = None;
        }
    }

    // ---- a remote project's ---------------------------------------------------

    /// A click on a remote project's video that isn't here: copy it, then
    /// play it (or open it, where videos don't play in the page).
    fn fetch(&mut self, file: &FarFile, view: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        self.asked += 1;
        window.focus(&self.focus, cx);
        let (this, asked, supported) = (cx.weak_entity(), self.asked, self.supported);
        crate::far_files::open(
            file,
            view,
            move |path, cx| {
                if !supported {
                    return super::changelog::open_file(&path, cx);
                }
                let _ = this.update(cx, |this, _| {
                    if this.asked == asked {
                        this.armed = Some(path.clone());
                        this.waiting = Some(Waiting { path, until: None });
                    }
                });
            },
            cx,
        );
    }
}

/// A video in its place: what to draw, and the widest it goes (a figure's
/// caption in a gallery is as wide).
pub struct Picture {
    pub element: AnyElement,
    pub widest: Option<f32>,
}

/// The video `file`, from `source`, within `bound`; `id` is its figure's.
/// `videos` is the page's (`None` where there's no page to play it in).
#[allow(clippy::too_many_arguments)]
pub fn picture(
    videos: Option<&Entity<Videos>>,
    id: &str,
    alt: &str,
    file: &VideoFile,
    source: &ImageSource,
    bound: (f32, f32),
    theme: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> Picture {
    let says = |why: &'static str| Picture {
        element: placeholder(if alt.trim().is_empty() { "Video" } else { alt }, why, bound.1, theme).into_any_element(),
        widest: None,
    };
    let size = file.size.map(format_size);
    let card = |note: Option<String>, act: Act| Picture {
        element: card(id, &file.name, note, act, theme).into_any_element(),
        widest: None,
    };
    let (path, copied) = match crate::far_files::as_copied(source.clone(), cx) {
        ImageSource::Missing(_) => return says("Video missing"),
        ImageSource::Outside => return says("Video is outside the changelog\u{2019}s folder"),
        ImageSource::Unavailable => return says("Video not available here"),
        ImageSource::Web(url) => return card(Some("Opens in your browser".into()), Rc::new(move |_, cx| cx.open_url(&url))),
        ImageSource::Far(far) => {
            let note = crate::far_files::note(&far, cx).or(size);
            let (videos, view) = (videos.cloned(), window.current_view());
            return card(
                note,
                Rc::new(move |window, cx| {
                    if let Some(videos) = &videos {
                        videos.update(cx, |v, cx| v.fetch(&far, view, window, cx));
                    }
                }),
            );
        }
        ImageSource::File(path) => (path, matches!(source, ImageSource::Far(_))),
    };
    let open = {
        let path = path.clone();
        Rc::new(move |_: &mut Window, cx: &mut App| super::changelog::open_file(&path, cx))
    };
    let Some(videos) = videos.filter(|v| v.read(cx).supported) else {
        return card(size, open);
    };
    let page = videos.read(cx);
    let blank = Item::default();
    let item = page.items.get(&path).unwrap_or(&blank);
    match item.problem {
        Some(Problem::Unplayable) => return card(size, open),
        Some(Problem::Damaged) => return says("Video couldn\u{2019}t be read"),
        Some(Problem::Missing) => return says("Video missing"),
        None => {}
    }
    let watched = watch_bounds(videos.downgrade(), path.clone());
    let Some((width, height, duration)) = item.known else {
        // Not read yet: nothing in its place, as an image's. A copy that just
        // arrived was a card, and stays one until its frame is there.
        let element = if copied {
            div().relative().child(self::card(id, &file.name, Some("Loading\u{2026}".into()), Rc::new(|_, _| {}), theme)).child(watched)
        } else {
            div().relative().w_full().h(px(1.0)).child(watched)
        };
        return Picture { element: element.into_any_element(), widest: None };
    };
    let widest = fit((width, height), bound).0;
    let shown = Shown {
        frame: item.frame.clone().or_else(|| item.clip.as_ref().map(|c| c.first.clone())),
        rest: item.player.is_none(),
        running: item.running || page.drag.as_ref().is_some_and(|d| d.resume && d.path == path),
        controls: item.player.is_some()
            && (!item.running || page.hovered.as_ref() == Some(&path) || page.drag.as_ref().is_some_and(|d| d.path == path)),
        position: item.position,
        duration,
    };
    let element = player(id, videos.downgrade(), &path, (width, height), widest, shown, watched, theme);
    Picture { element: element.into_any_element(), widest: Some(widest) }
}

/// A canvas over a video's place that says where each draw put it.
fn watch_bounds(videos: WeakEntity<Videos>, path: PathBuf) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let view = window.content_mask().bounds;
            let near = bounds.intersects(&view.dilate(px(NEAR)));
            let seen = bounds.intersects(&view);
            let _ = videos.update(cx, |v, cx| {
                v.drew(&path, near, seen, window, cx);
                #[cfg(feature = "visual-check")]
                if let Some(item) = v.items.get_mut(&path) {
                    item.at = bounds;
                }
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// What a video shows now.
struct Shown {
    frame: Option<Frame>,
    /// At its start, never played or played through.
    rest: bool,
    running: bool,
    controls: bool,
    position: f64,
    duration: f64,
}

/// Over a picture that can be any color: the same dark and light in both
/// themes, as the lightbox's.
fn shade() -> Hsla {
    gpui::black().opacity(0.6)
}

fn mark() -> Hsla {
    gpui::white().opacity(0.95)
}

/// A mark at `size`: the sidebar's 12pt drawings, larger.
fn icon(which: Glyph, size: f32) -> impl IntoElement {
    glyph(which).size(px(size)).text_color(mark())
}

/// Seconds as a clock: `0:05`, `12:30`, `1:02:03`.
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A length as a clock: to the nearest second, and never `0:00`.
fn length(seconds: f64) -> String {
    clock(seconds.round().max(1.0))
}

/// Digits of one width, so the time doesn't jitter as it runs.
fn digits(text: String) -> gpui::Div {
    div()
        .type_style(Type::Small)
        .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
        .text_color(mark())
        .child(text)
}

/// The video, at the column's width and at most `widest`, its height from its
/// aspect ratio (the two boxes `views::markdown`'s images use, for the same
/// reason), and what lies over it.
#[allow(clippy::too_many_arguments)]
fn player(
    id: &str,
    videos: WeakEntity<Videos>,
    path: &Path,
    (width, height): (f32, f32),
    widest: f32,
    shown: Shown,
    watched: impl IntoElement,
    theme: &Theme,
) -> impl IntoElement {
    let selector = format!("{id}-video");
    let state = if shown.rest {
        "rest"
    } else if shown.running {
        "playing"
    } else {
        "paused"
    };
    let state = format!("{id}-{state}");
    let (clicked, hovered) = (videos.clone(), videos.clone());
    let (on_click, on_hover) = (path.to_path_buf(), path.to_path_buf());
    let frame = shown.frame.clone();
    let over = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(PLAY_BUTTON))
                .rounded_full()
                .bg(shade())
                .child(icon(glyphs::PLAY, 20.0)),
        )
        .child(
            div()
                .absolute()
                .right(px(ROW_INSET))
                .bottom(px(ROW_INSET))
                .px(px(6.0))
                .rounded(px(4.0))
                .bg(shade())
                .debug_selector({
                    let says = format!("{id}-length: {}", length(shown.duration));
                    move || says.clone()
                })
                .child(digits(length(shown.duration))),
        );
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .relative()
        .w_full()
        .max_w(px(widest))
        .cursor_pointer()
        .role(gpui::Role::Button)
        .aria_label(if shown.running { "Pause video" } else { "Play video" })
        .on_click(move |_, window, cx| {
            let _ = clicked.update(cx, |v, cx| v.click(&on_click, window, cx));
        })
        .on_hover(move |&over, _, cx| {
            let _ = hovered.update(cx, |v, cx| {
                if over {
                    v.hovered = Some(on_hover.clone());
                } else if v.hovered.as_ref() == Some(&on_hover) {
                    v.hovered = None;
                }
                v.notify(&on_hover, cx);
            });
        })
        .child(
            div()
                .debug_selector(move || state.clone())
                .relative()
                .w_full()
                .aspect_ratio(width / height)
                .rounded(px(RADIUS))
                .overflow_hidden()
                .border_1()
                .border_color(theme.divider)
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            if let Some(frame) = &frame {
                                frame.paint(bounds, px(PICTURE_RADIUS), window);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(watched)
                .when(shown.rest, |d| d.child(over))
                .when(shown.controls, |d| d.child(controls(id, videos, path, widest, &shown))),
        )
}

/// The row along a video's foot: play or pause, the bar, the time.
fn controls(id: &str, videos: WeakEntity<Videos>, path: &Path, widest: f32, shown: &Shown) -> impl IntoElement {
    let (selector, button) = (format!("{id}-controls"), format!("{id}-toggle"));
    let button_selector = button.clone();
    let (toggled, on_click) = (videos.clone(), path.to_path_buf());
    let time = format!("{} / {}", clock(shown.position), length(shown.duration));
    let says = format!("{id}-time: {time}");
    let which = if shown.running { glyphs::PAUSE } else { glyphs::PLAY };
    div()
        .debug_selector(move || selector.clone())
        .absolute()
        .left(px(ROW_INSET))
        .right(px(ROW_INSET))
        .bottom(px(ROW_INSET))
        .h(px(ROW_H))
        .flex()
        .items_center()
        .gap(px(8.0))
        .pl(px(4.0))
        .pr(px(12.0))
        .rounded(px(6.0))
        .bg(shade())
        // The row isn't the picture: a press on it doesn't play or pause.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id(SharedString::from(button))
                .debug_selector(move || button_selector.clone())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.0))
                .on_click(move |_, window, cx| {
                    let _ = toggled.update(cx, |v, cx| v.click(&on_click, window, cx));
                })
                .child(icon(which, 12.0)),
        )
        .child(bar(id, videos, path, shown.position / shown.duration.max(END)))
        .when(widest >= TIME_ROOM, |d| {
            d.child(digits(time).flex_none().debug_selector(move || says.clone()))
        })
}

/// The bar, `at` 0 to 1 along it. A press on it goes there, and it follows
/// the pointer until that's let go, wherever it is by then.
fn bar(id: &str, videos: WeakEntity<Videos>, path: &Path, at: f64) -> impl IntoElement {
    let at = at.clamp(0.0, 1.0) as f32;
    let selector = format!("{id}-bar");
    let path = path.to_path_buf();
    let line = |to: f32, color: Hsla| {
        div().absolute().left_0().top(px((BAR_H - 3.0) / 2.0)).h(px(3.0)).w(relative(to)).rounded_full().bg(color)
    };
    div()
        .debug_selector(move || selector.clone())
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(BAR_H))
        .child(line(1.0, gpui::white().opacity(0.35)))
        .child(line(at, mark()))
        .child(
            div()
                .absolute()
                .left(relative(at))
                .ml(px(-KNOB / 2.0))
                .top(px((BAR_H - KNOB) / 2.0))
                .size(px(KNOB))
                .rounded_full()
                .bg(gpui::white()),
        )
        .child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |bounds, hitbox, window, _| {
                    let along = move |x: Pixels, bounds: Bounds<Pixels>| {
                        f64::from((x - bounds.left()).as_f32() / bounds.size.width.as_f32().max(1.0))
                    };
                    let (pressed, on_press) = (videos.clone(), path.clone());
                    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left && hitbox.is_hovered(window) {
                            cx.stop_propagation();
                            let _ = pressed
                                .update(cx, |v, cx| v.grab(&on_press, along(ev.position.x, bounds), window, cx));
                        }
                    });
                    let dragging = {
                        let path = path.clone();
                        move |v: &Videos| v.drag.as_ref().is_some_and(|d| d.path == path)
                    };
                    let (moved, held) = (videos.clone(), dragging.clone());
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture {
                            let _ = moved.update(cx, |v, cx| {
                                if !held(v) {
                                } else if ev.pressed_button == Some(MouseButton::Left) {
                                    v.drag_to(along(ev.position.x, bounds), window, cx);
                                } else {
                                    v.let_go(window, cx);
                                }
                            });
                        }
                    });
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                            let _ = videos.update(cx, |v, cx| {
                                if dragging(v) {
                                    v.let_go(window, cx);
                                }
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
}

/// What a click on a card does.
type Act = Rc<dyn Fn(&mut Window, &mut App)>;

/// A video that doesn't play in the page: a play button, the file's name, and
/// under it its size, or what became of its copy.
fn card(id: &str, name: &str, note: Option<String>, act: Act, theme: &Theme) -> impl IntoElement {
    let selector = format!("{id}-card");
    let hover = theme.background_hover;
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .flex()
        .items_center()
        .gap_3()
        .w_full()
        .px_3()
        .py(px(10.0))
        .rounded_md()
        .border_1()
        .border_color(theme.divider)
        .cursor_pointer()
        .role(gpui::Role::Button)
        .aria_label(SharedString::from(format!("Open {name}")))
        .hover(move |d| d.bg(hover))
        .on_click(move |_, window, cx| act(window, cx))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(32.0))
                .rounded_full()
                .bg(theme.background_active)
                .child(glyph(glyphs::PLAY).text_color(theme.icon)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(div().type_style(Type::Base).text_color(theme.foreground).truncate().child(short_name(name, FILE_NAME_MAX, |_| 1)))
                .children(note.map(|note| {
                    let says = format!("video-note: {note}");
                    div()
                        .debug_selector(move || says.clone())
                        .type_style(Type::Small)
                        .text_color(theme.muted)
                        .child(note)
                })),
        )
}

#[cfg(test)]
#[path = "changelog_video_tests.rs"]
pub(crate) mod tests;
