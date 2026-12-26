//! The Changelog's videos over a fake reader and its players ([`Fake`]), so
//! they run on every system: what a video shows, what a click, a drag and a
//! key do, what stops one, and what is read when. The real reader and player
//! are tested in `platform::video`.

use std::sync::Mutex;

use gpui::{point, size, Modifiers, TestAppContext, VisualTestContext, WindowHandle};
use shelbi_state::changelog::{add_entry, attach_files, now, prepare_attachments, AttachAs, NewAttachment, NewEntry};

use super::*;
use crate::views::changelog::tests::OPENED_FILES;
use crate::views::changelog::ChangelogView;

/// A fake player's file: where it is and what was asked of it.
#[derive(Default, Debug, Clone)]
pub(crate) struct Tape {
    pub time: f64,
    pub running: bool,
    /// A frame is due.
    pub due: bool,
    pub failed: bool,
    /// Players that exist for it.
    pub open: usize,
    pub seeks: Vec<f64>,
}

/// The reader and players of a page's videos, by file name.
#[derive(Clone, Default)]
pub(crate) struct Fake {
    pub tapes: Arc<Mutex<HashMap<String, Tape>>>,
    pub reads: Arc<Mutex<Vec<String>>>,
}

struct FakePlayer {
    name: String,
    tapes: Arc<Mutex<HashMap<String, Tape>>>,
}

impl FakePlayer {
    fn tape<R>(&self, f: impl FnOnce(&mut Tape) -> R) -> R {
        f(self.tapes.lock().unwrap().entry(self.name.clone()).or_default())
    }
}

impl Player for FakePlayer {
    fn play(&mut self) {
        self.tape(|t| (t.running, t.due) = (true, true));
    }
    fn pause(&mut self) {
        self.tape(|t| t.running = false);
    }
    fn seek(&mut self, seconds: f64) {
        self.tape(|t| {
            t.time = seconds;
            t.due = true;
            t.seeks.push(seconds);
        });
    }
    fn time(&self) -> f64 {
        self.tape(|t| t.time)
    }
    fn running(&self) -> bool {
        self.tape(|t| t.running)
    }
    fn failed(&self) -> bool {
        self.tape(|t| t.failed)
    }
    fn frame(&mut self) -> Option<Frame> {
        self.tape(|t| std::mem::take(&mut t.due)).then(Frame::default)
    }
}

impl Drop for FakePlayer {
    fn drop(&mut self) {
        self.tape(|t| {
            t.running = false;
            t.open -= 1;
        });
    }
}

impl Fake {
    /// Reads a file by its first word: `damaged`, `codec`, or a 400 by 200
    /// video 12 seconds long.
    pub fn reader(&self) -> Read {
        let fake = self.clone();
        Arc::new(move |path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            fake.reads.lock().unwrap().push(name.clone());
            match std::fs::read(path).as_deref() {
                Err(_) => return Err(Problem::Missing),
                Ok(b"damaged") => return Err(Problem::Damaged),
                Ok(b"codec") => return Err(Problem::Unplayable),
                Ok(_) => {}
            }
            let tapes = fake.tapes.clone();
            Ok(Clip {
                first: Frame::default(),
                width: 400.0,
                height: 200.0,
                duration: 12.0,
                open: Arc::new(move || {
                    let player = FakePlayer { name: name.clone(), tapes: tapes.clone() };
                    player.tape(|t| *t = Tape { open: t.open + 1, ..Tape::default() });
                    Box::new(player)
                }),
            })
        })
    }

    pub fn tape(&self, name: &str) -> Tape {
        self.tapes.lock().unwrap().get(name).cloned().unwrap_or_default()
    }

    pub fn set(&self, name: &str, f: impl FnOnce(&mut Tape)) {
        f(self.tapes.lock().unwrap().get_mut(name).expect("it has a player"));
    }

    fn reads(&self) -> usize {
        self.reads.lock().unwrap().len()
    }
}

/// A project with `entries`, each a list of `(file, its bytes)` videos after
/// its text, and a window on its page over a [`Fake`].
struct Page<'a> {
    home: PathBuf,
    fake: Fake,
    handle: WindowHandle<ChangelogView>,
    view: Entity<ChangelogView>,
    cx: &'a mut TestAppContext,
    /// Each entry's description, newest first (as the page lists them).
    bodies: Vec<String>,
    _env: std::sync::MutexGuard<'static, ()>,
}

const PROJECT: &str = "clv";

fn page<'a>(cx: &'a mut TestAppContext, tag: &str, entries: &[&[(&str, &str)]], supported: bool) -> Page<'a> {
    let env = crate::test_env::lock();
    let home = std::env::temp_dir().join(format!("shbclv-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("projects")).unwrap();
    let src = home.join("src");
    std::fs::create_dir_all(&src).unwrap();
    // SAFETY: the env lock is held.
    unsafe { std::env::set_var("SHELBI_HOME", &home) };
    let mut bodies = Vec::new();
    for (i, videos) in entries.iter().enumerate() {
        let mut new = NewEntry {
            title: format!("Entry {i}"),
            date: now(),
            author: "user".into(),
            issues: vec![],
            prs: vec![],
            urls: vec![],
            // Each of its own length: a figure is named by where it starts.
            description: format!("It moves{}", ".".repeat(i + 1)),
        };
        new.date -= chrono::Duration::minutes(i as i64);
        let added = add_entry(PROJECT, new).unwrap();
        let files: Vec<_> = videos
            .iter()
            .map(|(name, bytes)| {
                std::fs::write(src.join(name), bytes).unwrap();
                NewAttachment { source: src.join(name), attach_as: AttachAs::Video, alt: Some(format!("The {name}")) }
            })
            .collect();
        bodies.push(attach_files(&added, &prepare_attachments(&files).unwrap()).unwrap().0.body);
    }
    cx.update(|cx| {
        cx.set_global(Theme::resolve(shelbi_state::ThemePreference::Dark, gpui::WindowAppearance::Dark));
        gpui_kit::init(cx);
    });
    let fake = Fake::default();
    let handle = open(cx, &fake, supported);
    let view = handle.root(cx).unwrap();
    let mut page = Page { home, fake, handle, view, cx, bodies, _env: env };
    page.settle();
    page
}

fn open(cx: &mut TestAppContext, fake: &Fake, supported: bool) -> WindowHandle<ChangelogView> {
    cx.update(|cx| {
        let options = gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::new(
                point(px(0.0), px(0.0)),
                size(px(900.0), px(1000.0)),
            ))),
            ..Default::default()
        };
        cx.open_window(options, |_, cx| {
            cx.new(|cx| {
                let view = ChangelogView::new(&shelbi_orchestrator::source::local_handle(PROJECT), cx);
                view.videos().update(cx, |v, _| v.set_reader(fake.reader(), supported));
                view
            })
        })
        .unwrap()
    })
}

impl Drop for Page<'_> {
    fn drop(&mut self) {
        // SAFETY: the env lock is held until the fields drop.
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

impl Page<'_> {
    fn window(&mut self) -> VisualTestContext {
        VisualTestContext::from_window(self.handle.into(), self.cx)
    }

    fn draw(&mut self) {
        let mut cx = self.window();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }

    /// Read the entries, then every first frame in view.
    fn settle(&mut self) {
        for _ in 0..4 {
            self.view.update(self.cx, |v, cx| v.poll(cx));
            self.draw();
        }
    }

    /// `frames` of the display: the callbacks waiting for each, then its draw.
    /// How many callbacks the last one ran.
    fn frames(&mut self, frames: usize) -> usize {
        let mut ran = 0;
        for _ in 0..frames {
            self.cx.executor().advance_clock(Duration::from_millis(16));
            ran = self.window().update(|window, cx| window.simulate_next_frame(cx));
            self.draw();
        }
        ran
    }

    fn at(&mut self, selector: &str) -> Option<Bounds<Pixels>> {
        self.window().debug_bounds(Box::leak(selector.to_string().into_boxed_str()))
    }

    /// Video `ix` of entry `entry`'s part `part`.
    fn video(&self, entry: usize, ix: usize, part: &str) -> String {
        let (start, _) = self.bodies[entry].match_indices("![").nth(ix).unwrap();
        format!("changelog-figure-{start}-0{part}")
    }

    fn click(&mut self, at: Bounds<Pixels>) {
        self.window().simulate_click(at.center(), Modifiers::none());
        self.draw();
    }

    fn click_video(&mut self, ix: usize) {
        let at = self.at(&self.video(0, ix, "-video")).expect("the video is drawn");
        self.click(at);
    }

    fn point_at(&mut self, at: gpui::Point<Pixels>) {
        self.window().simulate_mouse_move(at, None, Modifiers::none());
        self.draw();
    }

    fn keys(&mut self, keys: &str) {
        self.window().simulate_keystrokes(keys);
        self.draw();
    }

    fn scrolled(&mut self) -> (usize, Pixels) {
        let top = self.view.read_with(self.cx, |v, _| v.scroll_top());
        (top.item_ix, top.offset_in_item)
    }

    fn state(&mut self, ix: usize) -> &'static str {
        ["rest", "playing", "paused"]
            .into_iter()
            .find(|state| self.at(&self.video(0, ix, &format!("-{state}"))).is_some())
            .expect("drawn")
    }
}

#[gpui::test]
fn at_rest_it_is_its_first_frame_with_its_length(cx: &mut TestAppContext) {
    let mut p = page(cx, "rest", &[&[("a.mp4", "video")]], true);
    let video = p.at(&p.video(0, 0, "-video")).expect("in its place");
    assert_eq!((video.size.width, video.size.height), (px(400.0), px(200.0)), "at its own size, narrower than the column");
    assert_eq!(p.state(0), "rest");
    assert!(p.at(&p.video(0, 0, "-length: 0:12")).is_some());
    assert!(p.at(&p.video(0, 0, "-controls")).is_none());
    assert!(p.at("changelog-file-0-0").is_none(), "shown, so not listed");
    // Nothing starts by itself, the pointer over it or not, and nothing asks
    // for frames.
    p.point_at(video.center());
    assert_eq!(p.frames(3), 0);
    assert_eq!((p.state(0), p.fake.tape("a.mp4").open), ("rest", 0));
}

#[gpui::test]
fn a_click_plays_and_pauses_and_the_controls_follow_the_pointer(cx: &mut TestAppContext) {
    let mut p = page(cx, "play", &[&[("a.mp4", "video")]], true);
    let controls = p.video(0, 0, "-controls");
    p.click_video(0);
    assert_eq!(p.state(0), "playing");
    assert!(p.fake.tape("a.mp4").running);
    assert!(p.at(&controls).is_some(), "the pointer is over it");
    p.fake.set("a.mp4", |t| t.time = 5.2);
    assert_eq!(p.frames(1), 1, "it asks for the next frame");
    assert!(p.at(&p.video(0, 0, "-time: 0:05 / 0:12")).is_some());
    p.point_at(point(px(5.0), px(5.0)));
    assert!(p.at(&controls).is_none(), "the pointer left");
    assert_eq!(p.state(0), "playing");

    p.click_video(0);
    assert_eq!(p.state(0), "paused");
    assert!(!p.fake.tape("a.mp4").running);
    p.point_at(point(px(5.0), px(5.0)));
    assert!(p.at(&controls).is_some(), "paused partway, they stay");
    assert!(p.at(&p.video(0, 0, "-time: 0:05 / 0:12")).is_some());
    p.frames(1);
    assert_eq!(p.frames(2), 0, "paused, it asks for no frames");

    // The row's button does the same, and a press on the row does nothing.
    let row = p.at(&controls).unwrap();
    let toggle = p.at(&p.video(0, 0, "-toggle")).unwrap();
    p.window().simulate_click(point(row.right() - px(3.0), row.top() + px(3.0)), Modifiers::none());
    p.draw();
    assert_eq!(p.state(0), "paused");
    p.click(toggle);
    assert_eq!((p.state(0), p.fake.tape("a.mp4").time), ("playing", 5.2));
}

#[gpui::test]
fn space_is_the_videos_right_after_a_click_and_the_pages_otherwise(cx: &mut TestAppContext) {
    let many: Vec<&[(&str, &str)]> = vec![&[("a.mp4", "video")]; 8];
    let mut p = page(cx, "space", &many, true);
    let top = p.scrolled();
    p.click_video(0);
    p.keys("space");
    assert_eq!((p.state(0), p.scrolled()), ("paused", top));
    p.keys("space");
    assert_eq!((p.state(0), p.scrolled()), ("playing", top));
    // Another key, and Space is a page down again.
    p.keys("down up space");
    assert!(p.scrolled() > top);
    p.keys("home");
    // So it is after a press somewhere else.
    p.click_video(0);
    p.window().simulate_click(point(px(850.0), px(900.0)), Modifiers::none());
    p.keys("space");
    assert!(p.scrolled() > top);
}

#[gpui::test]
fn the_end_goes_back_to_the_first_frame(cx: &mut TestAppContext) {
    let mut p = page(cx, "end", &[&[("a.mp4", "video")]], true);
    p.click_video(0);
    p.frames(2);
    p.fake.set("a.mp4", |t| (t.time, t.running) = (12.0, false));
    p.frames(1);
    assert_eq!((p.state(0), p.fake.tape("a.mp4").open), ("rest", 0));
    assert_eq!(p.frames(2), 0);
    // And plays again from the start.
    p.click_video(0);
    assert_eq!((p.state(0), p.fake.tape("a.mp4").time), ("playing", 0.0));
    // Stopped by the system partway, it's paused there.
    p.fake.set("a.mp4", |t| (t.time, t.running) = (4.0, false));
    p.frames(1);
    assert_eq!(p.state(0), "paused");
    assert!(p.at(&p.video(0, 0, "-time: 0:04 / 0:12")).is_some());
}

#[gpui::test]
fn dragging_the_bar_seeks(cx: &mut TestAppContext) {
    let mut p = page(cx, "seek", &[&[("a.mp4", "video")]], true);
    p.click_video(0);
    p.frames(1);
    let bar = p.at(&p.video(0, 0, "-bar")).unwrap();
    let along = |to: f32| point(bar.left() + bar.size.width * to, bar.center().y);
    p.window().simulate_mouse_down(along(0.25), MouseButton::Left, Modifiers::none());
    p.draw();
    assert_eq!(p.fake.tape("a.mp4").seeks, [3.0]);
    assert!(!p.fake.tape("a.mp4").running, "silent while it's dragged");
    assert!(p.at(&p.video(0, 0, "-time: 0:03 / 0:12")).is_some());
    // Off the row, above the video: it still follows, and the controls stay.
    let off = point(along(0.75).x, bar.top() - px(400.0));
    p.window().simulate_mouse_move(off, MouseButton::Left, Modifiers::none());
    p.frames(1);
    assert!((p.fake.tape("a.mp4").seeks[1] - 9.0).abs() < 0.01);
    assert!(p.at(&p.video(0, 0, "-time: 0:09 / 0:12")).is_some());
    p.window().simulate_mouse_up(off, MouseButton::Left, Modifiers::none());
    p.frames(1);
    assert!(p.fake.tape("a.mp4").running, "it was playing, so it goes on");
    assert_eq!(p.state(0), "playing");

    // Paused, a seek shows its frame and stays paused; past the end is the
    // last frame, not the end.
    p.click_video(0);
    p.window().simulate_mouse_down(along(0.5), MouseButton::Left, Modifiers::none());
    p.draw();
    p.window().simulate_mouse_move(along(2.0), MouseButton::Left, Modifiers::none());
    p.draw();
    p.window().simulate_mouse_up(along(2.0), MouseButton::Left, Modifiers::none());
    p.frames(2);
    assert_eq!(p.state(0), "paused");
    let last = *p.fake.tape("a.mp4").seeks.last().unwrap();
    assert!(last > 11.9 && last < 12.0, "{last}");
    assert_eq!(p.frames(2), 0);
}

#[gpui::test]
fn one_plays_at_a_time(cx: &mut TestAppContext) {
    let mut p = page(cx, "one", &[&[("a.mp4", "video"), ("b.mp4", "video")]], true);
    p.click_video(0);
    p.fake.set("a.mp4", |t| t.time = 3.0);
    p.frames(1);
    p.click_video(1);
    assert_eq!((p.state(0), p.state(1)), ("paused", "playing"));
    assert!(!p.fake.tape("a.mp4").running && p.fake.tape("b.mp4").running);
    // In another window too.
    let other = Fake::default();
    let second = open(p.cx, &other, true);
    let first = std::mem::replace(&mut p.handle, second);
    let view = std::mem::replace(&mut p.view, second.root(p.cx).unwrap());
    p.settle();
    p.click_video(0);
    assert!(other.tape("a.mp4").running && !p.fake.tape("b.mp4").running);
    // Closing its window stops it.
    let videos = p.view.read_with(p.cx, |v, _| v.videos().downgrade());
    p.view = view;
    p.handle = first;
    p.cx.update(|cx| second.update(cx, |_, window, _| window.remove_window()).unwrap());
    p.cx.run_until_parked();
    assert!(videos.upgrade().is_none());
    assert_eq!((other.tape("a.mp4").running, other.tape("a.mp4").open), (false, 0));
}

#[gpui::test]
fn scrolled_out_of_view_it_pauses_and_a_page_not_drawn_lets_go(cx: &mut TestAppContext) {
    let many: Vec<&[(&str, &str)]> = vec![&[("a.mp4", "video")]; 12];
    let mut p = page(cx, "away", &many, true);
    p.click_video(0);
    p.fake.set("a.mp4", |t| t.time = 3.0);
    p.frames(3);
    assert_eq!(p.state(0), "playing");
    p.keys("pagedown");
    p.frames(20);
    assert!(!p.fake.tape("a.mp4").running);
    assert_eq!(p.frames(2), 0);
    // Back in view it's where it was, and Space isn't its any more.
    p.keys("home");
    assert_eq!((p.state(0), p.fake.tape("a.mp4").time), ("paused", 3.0));
    // The window's frame that doesn't render the page lets go of it.
    p.view.update(p.cx, |v, cx| v.after_draw(cx));
    assert_eq!(p.fake.tape("a.mp4").open, 1, "this one did");
    p.view.update(p.cx, |v, cx| {
        v.before_draw();
        v.after_draw(cx);
    });
    assert_eq!(p.fake.tape("a.mp4").open, 0);
    p.draw();
    assert_eq!(p.state(0), "rest");
}

#[gpui::test]
fn a_file_that_cant_play_says_so_or_opens_elsewhere(cx: &mut TestAppContext) {
    let videos: &[(&str, &str)] = &[("cut.mp4", "damaged"), ("odd.mov", "codec"), ("gone.mp4", "video"), ("bad.mp4", "video")];
    let mut p = page(cx, "bad", &[videos], true);
    assert!(p.at("figure-says: Video couldn\u{2019}t be read").is_some());
    let card = p.at(&p.video(0, 1, "-card")).expect("another player may know its codec");
    assert!(p.at("video-note: 5 B").is_some());
    OPENED_FILES.with(|o| o.borrow_mut().clear());
    p.click(card);
    assert!(OPENED_FILES.with(|o| o.borrow()[0].ends_with("odd.mov")));
    // One that gives up as it plays.
    p.click_video(3);
    p.fake.set("bad.mp4", |t| t.failed = true);
    p.frames(1);
    assert!(p.at(&p.video(0, 3, "-card")).is_some());
    assert_eq!(p.fake.tape("bad.mp4").open, 0);
    // One deleted since, seen when the page is shown again.
    let gone = p.view.read_with(p.cx, |v, _| v.entries().unwrap()[0].attachments[2].path.clone());
    std::fs::remove_file(shelbi_state::changelog::changelog_dir(PROJECT).unwrap().join(gone)).unwrap();
    let fake = p.fake.clone();
    p.view.update(p.cx, |v, cx| v.videos().update(cx, |v, _| v.set_reader(fake.reader(), true)));
    p.settle();
    assert!(p.at("figure-says: Video missing").is_some());
}

#[gpui::test]
fn where_videos_dont_play_in_the_page_its_a_card(cx: &mut TestAppContext) {
    let mut p = page(cx, "card", &[&[("a.mp4", "video")]], false);
    assert!(p.at("video-note: 5 B").is_some());
    assert!(p.at(&p.video(0, 0, "-video")).is_none());
    OPENED_FILES.with(|o| o.borrow_mut().clear());
    let card = p.at(&p.video(0, 0, "-card")).unwrap();
    p.click(card);
    assert!(OPENED_FILES.with(|o| o.borrow()[0].ends_with("a.mp4")));
    assert_eq!(p.fake.reads(), 0, "it isn't read");
}

#[gpui::test]
fn only_the_videos_in_view_are_read(cx: &mut TestAppContext) {
    let names: Vec<String> = (0..50).map(|i| format!("v{i:02}.mp4")).collect();
    let entries: Vec<Vec<(&str, &str)>> = names.iter().map(|n| vec![(n.as_str(), "video")]).collect();
    let entries: Vec<&[(&str, &str)]> = entries.iter().map(Vec::as_slice).collect();
    let mut p = page(cx, "many", &entries, true);
    p.settle();
    let first = p.fake.reads();
    assert!((1..=5).contains(&first), "{first} of 50");
    p.settle();
    assert_eq!(p.fake.reads(), first, "each once");
    // Down through all of them: each read, and no more kept than the cap.
    for _ in 0..80 {
        p.keys("pagedown");
        p.cx.executor().advance_clock(Duration::from_secs(1));
        p.settle();
    }
    assert_eq!(p.fake.reads(), 50);
    let kept = p.view.read_with(p.cx, |v, cx| v.videos().read(cx).items.values().filter(|i| i.clip.is_some()).count());
    assert!(kept <= KEPT, "{kept}");
    // Back up, one let go of keeps its place while it's read again.
    p.keys("home");
    assert_eq!(p.state(0), "rest");
}

#[test]
fn times_read_as_a_clock() {
    assert_eq!([0.0, 5.9, 65.0, 3723.0].map(clock), ["0:00", "0:05", "1:05", "1:02:03"]);
    assert_eq!([0.2, 11.6].map(length), ["0:01", "0:12"]);
}
