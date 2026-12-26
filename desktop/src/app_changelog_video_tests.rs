//! A video playing on the Changelog in the real window: it's clipped by a
//! split's pane, and stops when the page, the tab or the window goes away.
//! What a video does on the page is `views::changelog_video`'s to test.

use shelbi_state::changelog::{add_entry, attach_files, now, prepare_attachments, AttachAs, NewAttachment, NewEntry};

use super::*;
use crate::views::changelog_video::tests::Fake;

/// A home of its own for the entry: the other window tests share one.
struct Home(PathBuf, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Home {
    fn new() -> Self {
        let env = crate::test_env::lock();
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!("shelbi-app-video-{}-{n}", std::process::id()));
        std::fs::create_dir_all(home.join("projects")).unwrap();
        // SAFETY: the env lock is held.
        unsafe { std::env::set_var("SHELBI_HOME", &home) };
        Home(home, env)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // SAFETY: the env lock is held until the fields drop.
        unsafe { std::env::remove_var("SHELBI_HOME") };
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What the window under test lives on.
type Rig = (Fixture, Win, Arc<State>, Scratch, Home);

/// [`pages`] on alpha's Changelog, its one entry a video over a [`Fake`], and
/// the start of that video's selectors.
fn on_video(cx: &mut TestAppContext) -> (Rig, Fake, String) {
    let home = Home::new();
    let (f, h, state, scratch) = pages(cx);
    let entry = NewEntry {
        title: "It slides".into(),
        date: now(),
        author: "user".into(),
        issues: vec![],
        prs: vec![],
        urls: vec![],
        description: "Look.".into(),
    };
    let file = home.0.join("demo.mp4");
    std::fs::write(&file, "video").unwrap();
    let video = NewAttachment { source: file, attach_as: AttachAs::Video, alt: None };
    let added = add_entry("alpha", entry).unwrap();
    let (entry, _) = attach_files(&added, &prepare_attachments(&[video]).unwrap()).unwrap();
    let video = format!("changelog-figure-{}-0", entry.body.find("![").unwrap());
    let fake = Fake::default();
    go(cx, h, &Page::Changelog);
    let page = read(cx, h, |w, _| w.changelog.clone().unwrap());
    page.update(cx, |p, cx| p.videos().update(cx, |v, _| v.set_reader(fake.reader(), true)));
    for _ in 0..4 {
        page.update(cx, |p, cx| p.poll(cx));
        draw(cx, h);
    }
    ((f, h, state, scratch, home), fake, video)
}

/// The one video's player.
fn tape(fake: &Fake) -> crate::views::changelog_video::tests::Tape {
    fake.tapes.lock().unwrap().values().next().cloned().unwrap_or_default()
}

fn bounds(cx: &mut TestAppContext, h: Win, selector: &str) -> gpui::Bounds<gpui::Pixels> {
    draw(cx, h);
    vcx(cx, h).debug_bounds(Box::leak(selector.to_string().into_boxed_str())).expect("drawn")
}

fn play(cx: &mut TestAppContext, h: Win, video: &str) {
    let at = bounds(cx, h, &format!("{video}-video")).center();
    vcx(cx, h).simulate_click(at, gpui::Modifiers::none());
    draw(cx, h);
}

#[gpui::test]
fn leaving_the_page_or_the_tab_stops_its_video(cx: &mut TestAppContext) {
    let ((_f, h, _state, _s, _home), fake, video) = on_video(cx);
    play(cx, h, &video);
    assert!(tape(&fake).running);
    go(cx, h, &Page::Issues);
    assert_eq!((tape(&fake).running, tape(&fake).open), (false, 0), "another page");
    go(cx, h, &Page::Changelog);
    assert!(drawn(cx, h, format!("{video}-rest")), "back at its start, and it doesn't go on by itself");

    // Paused partway counts as held too.
    play(cx, h, &video);
    play(cx, h, &video);
    assert_eq!((tape(&fake).running, tape(&fake).open), (false, 1));
    go(cx, h, &Page::Machines);
    assert_eq!(tape(&fake).open, 0);

    go(cx, h, &Page::Changelog);
    play(cx, h, &video);
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    draw(cx, h);
    assert_eq!((tape(&fake).running, tape(&fake).open), (false, 0), "another tab");
}

#[gpui::test]
fn closing_the_window_stops_its_video(cx: &mut TestAppContext) {
    let ((_f, h, _state, _s, _home), fake, video) = on_video(cx);
    play(cx, h, &video);
    assert!(tape(&fake).running);
    update(cx, h, |_, window, _| window.remove_window());
    cx.run_until_parked();
    assert_eq!((tape(&fake).running, tape(&fake).open), (false, 0));
}

#[gpui::test]
fn in_a_split_it_keeps_to_its_pane_and_space_reaches_it(cx: &mut TestAppContext) {
    let ((_f, h, _state, _s, _home), fake, video) = on_video(cx);
    split_with(cx, h, PaneCommand::SplitRight, LaunchKind::Shell);
    // The shell has the keys: a click on the video takes them.
    play(cx, h, &video);
    assert!(tape(&fake).running);
    vcx(cx, h).simulate_keystrokes("space");
    draw(cx, h);
    assert!(!tape(&fake).running);
    assert_eq!(read(cx, h, |w, _| w.client.focus()), Focus::Main);
    let (page, clip) = (bounds(cx, h, "changelog-entries"), bounds(cx, h, &format!("{video}-video")));
    assert!(clip.left() >= page.left() && clip.right() <= page.right(), "{clip:?} in {page:?}");
    // The other pane over the whole tab: the page isn't shown.
    play(cx, h, &video);
    chord(cx, h, PaneCommand::FocusNext);
    chord(cx, h, PaneCommand::Zoom);
    assert!(!drawn(cx, h, "changelog-entries".into()));
    assert_eq!((tape(&fake).running, tape(&fake).open), (false, 0));
}
