//! Images and attachments in a remote window, over the in-process far host
//! ([`FarHost`]): the Changelog page's, and the Documentation's. The far side
//! reads them with the real `far_files::answer`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::TestAppContext;
use shelbi_app::changelog::ImageSource;
use shelbi_app::far_files::{FarFile, FileRef};
use shelbi_app::source::ProjectKey;

use super::remote_tests::{draw, linger, open, read, run, settle, setup};
use super::*;
use crate::remote_fixture::{FarHost, HOST, PROJECT};
use crate::views::changelog::tests::OPENED_FILES;

type W = WindowHandle<ShelbiWindow>;

/// A `width` by `height` PNG at `path`.
fn png(path: &Path, width: u32, height: u32, shade: u8) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbaImage::from_pixel(width, height, image::Rgba([shade, 90, 160, 255])).save(path).unwrap();
}

/// Far changelog entry `id` with `body`, and a file `notes.txt` attached.
/// Its changelog's folder.
fn entry(id: &str, body: &str) -> PathBuf {
    let dir = shelbi_state::changelog::changelog_dir(PROJECT).unwrap();
    std::fs::create_dir_all(dir.join("assets").join(id)).unwrap();
    std::fs::write(dir.join("assets").join(id).join("notes.txt"), "notes\n").unwrap();
    let text = format!(
        "---\ntitle: Entry {id}\ndate: 2026-12-01T10:00:00Z\nauthor: a\nattachments:\n  - path: assets/{id}/notes.txt\n    name: notes.txt\n    size: 6\n---\n{body}\n"
    );
    std::fs::write(dir.join(format!("{id}.md")), text).unwrap();
    dir
}

/// The remote window with the Changelog page shown and read.
fn changelog(cx: &mut TestAppContext, far: &FarHost) -> W {
    let handle = open(cx, far);
    run(cx, handle, CommandKind::ShowView(View::Changelog));
    settle(cx, "the far changelog", |cx| {
        draw(cx, handle);
        read(cx, handle, |w, cx| w.changelog.as_ref().is_some_and(|c| c.read(cx).entries().is_some_and(|e| !e.is_empty())))
    });
    handle
}

fn bounds(cx: &mut TestAppContext, handle: W, selector: &str) -> Option<gpui::Bounds<gpui::Pixels>> {
    let selector: &'static str = Box::leak(selector.to_string().into_boxed_str());
    draw(cx, handle);
    gpui::VisualTestContext::from_window(handle.into(), cx).debug_bounds(selector)
}

fn says(cx: &mut TestAppContext, handle: W, why: &str) {
    settle(cx, why, |cx| bounds(cx, handle, &format!("figure-says: {why}")).is_some());
}

/// The figure for the image at `mark` in `body`.
fn figure(body: &str, mark: &str) -> String {
    format!("changelog-figure-{}-0", body.find(mark).unwrap())
}

fn asked(far: &FarHost) -> usize {
    far.asked.lock().unwrap().files().len()
}

#[gpui::test]
fn a_remote_changelogs_images_draw_as_a_local_ones_do(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffimg");
    // One at its own size, and one past the tallest a figure is drawn.
    let body = "Before.\n\n![Small](assets/e/small.png)\n\nBetween.\n\n![Tall one](assets/e/tall.png)";
    let dir = entry("e", body);
    png(&dir.join("assets/e/small.png"), 200, 120, 1);
    png(&dir.join("assets/e/tall.png"), 300, 1600, 2);
    let (small, tall) = (figure(body, "![Small]"), figure(body, "![Tall one]"));

    let handle = open(cx, &far);
    run(cx, handle, CommandKind::ShowView(View::Changelog));
    // The text is drawn while the images are on their way, and their places
    // say so: seen by running one task at a time.
    let page = read(cx, handle, |w, _| w.changelog.clone().unwrap());
    cx.update(|cx| page.update(cx, |page, cx| page.poll(cx)));
    let mut loading = false;
    while !loading && cx.executor().tick() {
        let mut vcx = gpui::VisualTestContext::from_window(handle.into(), cx);
        loading = vcx.debug_bounds("figure-says: Loading\u{2026}").is_some()
            && vcx.debug_bounds("changelog-entry-e").is_some();
    }
    assert!(loading, "an image's place says it's loading, under the entry's text");
    settle(cx, "both images", |cx| {
        [&small, &tall].iter().all(|f| bounds(cx, handle, &format!("{f}-image")).is_some())
    });
    let sizes = |cx: &mut TestAppContext, handle: gpui::AnyWindowHandle| {
        let mut vcx = gpui::VisualTestContext::from_window(handle, cx);
        [format!("{small}-image"), format!("{tall}-image"), small.clone(), tall.clone()].map(|s| {
            let size = vcx.debug_bounds(Box::leak(s.into_boxed_str())).expect("drawn").size;
            (f32::from(size.width), f32::from(size.height))
        })
    };
    draw(cx, handle);
    let there = sizes(cx, handle.into());

    // The same page on the same files, as a window on that machine has it.
    let local = cx.update(|cx| {
        let project = shelbi_orchestrator::source::local_handle(PROJECT);
        cx.open_window(Default::default(), |_, cx| cx.new(|cx| ChangelogView::new(&project, cx))).unwrap()
    });
    let mut here = None;
    settle(cx, "the local page", |cx| {
        cx.update(|cx| cx.update_window(*local, |_, window, cx| window.draw(cx).clear(cx)).unwrap());
        cx.run_until_parked();
        let image: &'static str = Box::leak(format!("{tall}-image").into_boxed_str());
        if gpui::VisualTestContext::from_window(local.into(), cx).debug_bounds(image).is_some() {
            here = Some(sizes(cx, local.into()));
        }
        here.is_some()
    });
    assert_eq!(there, here.unwrap(), "each image, and each figure with its caption");
    assert_eq!(there[0], (200.0, 120.0));
    assert_eq!(there[1].1, 400.0);
}

#[gpui::test]
fn a_far_image_is_kept_and_copied_again_only_when_it_changed(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffkeep");
    let body = "![Shot](assets/e/a.png)";
    let dir = entry("e", body);
    png(&dir.join("assets/e/a.png"), 200, 120, 1);
    let handle = changelog(cx, &far);
    let image = format!("{}-image", figure(body, "!["));
    settle(cx, "the image", |cx| bounds(cx, handle, &image).is_some());
    let first = far.asked.lock().unwrap().files();
    assert_eq!(first.len(), 1, "{first:?}");
    // Drawn on, it isn't asked about.
    linger(cx);
    draw(cx, handle);
    assert_eq!(asked(&far), 1);

    // The page opened again: it's there at once, and only asked about.
    run(cx, handle, CommandKind::ShowView(View::Issues));
    draw(cx, handle);
    run(cx, handle, CommandKind::ShowView(View::Changelog));
    assert!(bounds(cx, handle, &image).is_some(), "still here");
    settle(cx, "the check", |cx| {
        draw(cx, handle);
        asked(&far) == 2
    });
    linger(cx);
    assert!(far.asked.lock().unwrap().files()[1].have.is_some());

    // Another picture under the same name shows once the entry changes.
    png(&dir.join("assets/e/a.png"), 160, 90, 2);
    entry("e", &format!("{body}\n\nEdited."));
    settle(cx, "the new image", |cx| {
        bounds(cx, handle, &image).is_some_and(|b| f32::from(b.size.width) == 160.0)
    });

    // Quitting deletes the copies.
    let file = FarFile {
        project: ProjectKey::remote(HOST, PROJECT),
        file: FileRef::ChangelogImage { entry: "e".into(), url: "assets/e/a.png".into() },
    };
    let ImageSource::File(copy) = cx.update(|cx| crate::far_files::as_copied(ImageSource::Far(file), cx)) else {
        panic!("it was copied");
    };
    assert!(copy.is_file());
    cx.update(|cx| cx.shutdown());
    assert!(!copy.exists());
}

#[gpui::test]
fn only_the_images_in_view_are_copied(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffview");
    for n in 0..30 {
        let dir = entry(&format!("e{n:02}"), &format!("![Shot](assets/e{n:02}/a.png)"));
        png(&dir.join(format!("assets/e{n:02}/a.png")), 300, 380, n);
    }
    let handle = changelog(cx, &far);
    settle(cx, "an image", |cx| {
        draw(cx, handle);
        asked(&far) > 0
    });
    linger(cx);
    draw(cx, handle);
    linger(cx);
    let copied = asked(&far);
    assert!((1..15).contains(&copied), "{copied} of 30");
}

#[gpui::test]
fn an_image_that_cant_be_shown_says_why(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffwhy");
    let up = "../".repeat(8);
    let dir = entry("e", &format!("![A](assets/e/gone.png)\n\nx\n\n![B](assets/e/big.png)\n\nx\n\n![C]({up}etc/hosts)"));
    std::fs::File::create(dir.join("assets/e/big.png")).unwrap().set_len(12 * 1024 * 1024).unwrap();
    let handle = changelog(cx, &far);
    says(cx, handle, "The file is missing on devbox");
    says(cx, handle, "Too large to show here (12.0 MB, over 10 MB)");
    says(cx, handle, "The file is outside the project\u{2019}s own folder on devbox");
}

#[gpui::test]
fn a_dropped_connection_says_so_and_the_images_come_once_its_back(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffdrop");
    // The connection goes partway through each file.
    far.asked.lock().unwrap().cut_files = true;
    let body = "![Shot](assets/e/a.png)";
    let dir = entry("e", body);
    png(&dir.join("assets/e/a.png"), 200, 120, 1);
    let image = format!("{}-image", figure(body, "!["));
    let handle = changelog(cx, &far);
    says(cx, handle, "The connection to devbox dropped");
    // The host is away: nothing is asked of it, and the page still says so.
    far.cut_link();
    linger(cx);
    let before = asked(&far);
    linger(cx);
    says(cx, handle, "The connection to devbox dropped");
    assert_eq!(asked(&far), before);
    // Back: the image comes with nothing pressed.
    far.asked.lock().unwrap().cut_files = false;
    far.restore_link();
    far.link.connect(&|| Ok(())).expect("the link is back");
    settle(cx, "the image after the reconnect", |cx| bounds(cx, handle, &image).is_some());
    // Away again, what arrived still shows.
    far.cut_link();
    run(cx, handle, CommandKind::ShowView(View::Issues));
    run(cx, handle, CommandKind::ShowView(View::Changelog));
    linger(cx);
    assert!(bounds(cx, handle, &image).is_some());
}

#[gpui::test]
fn an_older_far_shelbi_says_to_update_it(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffold");
    far.asked.lock().unwrap().no_files = true;
    let dir = entry("e", "![Shot](assets/e/a.png)");
    png(&dir.join("assets/e/a.png"), 200, 120, 1);
    let handle = changelog(cx, &far);
    says(cx, handle, "Update Shelbi on devbox to see this here");
}

#[gpui::test]
fn a_far_attachment_is_copied_here_and_opened(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffatt");
    let dir = entry("e", "Text.");
    let handle = changelog(cx, &far);
    let click = |cx: &mut TestAppContext| {
        let at = bounds(cx, handle, "changelog-file-0-0").expect("the file's button").center();
        let mut vcx = gpui::VisualTestContext::from_window(handle.into(), cx);
        vcx.simulate_click(at, gpui::Modifiers::none());
        vcx.run_until_parked();
    };
    let opened = || OPENED_FILES.with(|o| o.borrow().clone());
    OPENED_FILES.with(|o| o.borrow_mut().clear());
    click(cx);
    settle(cx, "the file to open", |_| opened().len() == 1);
    let path = opened()[0].clone();
    assert!(!path.starts_with(&dir), "a copy: {}", path.display());
    assert_eq!(path.file_name().unwrap(), "notes.txt");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "notes\n");

    // Again: the copy here opens. The connection gone: it still does.
    click(cx);
    settle(cx, "it to open again", |_| opened().len() == 2);
    far.cut_link();
    click(cx);
    settle(cx, "it to open away from its machine", |_| opened().len() == 3);
    assert!(opened().iter().all(|p| *p == path));
    let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
}

#[gpui::test]
fn a_far_attachment_that_cant_be_copied_says_why(cx: &mut TestAppContext) {
    setup(cx);
    let far = FarHost::new("ffgone");
    let dir = entry("e", "Text.");
    let handle = changelog(cx, &far);
    assert!(bounds(cx, handle, "changelog-file-note: 6 B").is_some());
    std::fs::remove_file(dir.join("assets/e/notes.txt")).unwrap();
    OPENED_FILES.with(|o| o.borrow_mut().clear());
    let at = bounds(cx, handle, "changelog-file-0-0").unwrap().center();
    gpui::VisualTestContext::from_window(handle.into(), cx).simulate_click(at, gpui::Modifiers::none());
    settle(cx, "why it didn't open", |cx| {
        bounds(cx, handle, "changelog-file-note: The file is missing on devbox").is_some()
    });
    assert!(OPENED_FILES.with(|o| o.borrow().is_empty()));
}

#[gpui::test]
fn a_far_video_is_copied_when_its_clicked_then_plays(cx: &mut TestAppContext) {
    use crate::views::changelog_video::tests::Fake;
    setup(cx);
    let far = FarHost::new("ffvid");
    let body = "![Demo](assets/e/demo.mp4)";
    let dir = entry("e", body);
    let there = dir.join("assets/e/demo.mp4");
    let file = dir.join("e.md");
    let text = std::fs::read_to_string(&file).unwrap();
    let recorded = "attachments:\n  - path: assets/e/demo.mp4\n    name: demo.mp4\n    size: 2048\n";
    std::fs::write(&file, text.replacen("attachments:\n", recorded, 1)).unwrap();
    let handle = changelog(cx, &far);
    let fake = Fake::default();
    let page = read(cx, handle, |w, _| w.changelog.clone().unwrap());
    page.update(cx, |p, cx| p.videos().update(cx, |v, _| v.set_reader(fake.reader(), true)));
    let video = figure(body, "![");
    let click = |cx: &mut TestAppContext, part: &str| {
        let at = bounds(cx, handle, &format!("{video}{part}")).expect("drawn").center();
        gpui::VisualTestContext::from_window(handle.into(), cx).simulate_click(at, gpui::Modifiers::none());
    };

    // Drawn, it's a card: nothing is copied.
    assert!(bounds(cx, handle, "video-note: 2 KB").is_some());
    linger(cx);
    draw(cx, handle);
    assert_eq!(asked(&far), 0);

    // Its file is gone there: the card says so, and a click tries again.
    click(cx, "-card");
    settle(cx, "why it didn't come", |cx| {
        bounds(cx, handle, "video-note: The file is missing on devbox").is_some()
    });
    std::fs::write(&there, "video").unwrap();
    click(cx, "-card");
    settle(cx, "it to play", |cx| bounds(cx, handle, &format!("{video}-playing")).is_some());
    assert!(fake.tape("demo.mp4").running);

    // It's here now: left and come back to, it's at rest in its place, and
    // plays with nothing asked of its machine.
    run(cx, handle, CommandKind::ShowView(View::Issues));
    draw(cx, handle);
    assert_eq!(fake.tape("demo.mp4").open, 0);
    let before = asked(&far);
    run(cx, handle, CommandKind::ShowView(View::Changelog));
    settle(cx, "it at rest", |cx| bounds(cx, handle, &format!("{video}-rest")).is_some());
    click(cx, "-video");
    settle(cx, "it to play again", |cx| bounds(cx, handle, &format!("{video}-playing")).is_some());
    assert_eq!(asked(&far), before);
}

#[gpui::test]
fn a_far_video_that_arrives_after_the_page_was_left_doesnt_play(cx: &mut TestAppContext) {
    use crate::views::changelog_video::tests::Fake;
    setup(cx);
    let far = FarHost::new("ffvidleft");
    let body = "![Demo](assets/e/demo.mp4)";
    let dir = entry("e", body);
    std::fs::write(dir.join("assets/e/demo.mp4"), "video").unwrap();
    let handle = changelog(cx, &far);
    let fake = Fake::default();
    let page = read(cx, handle, |w, _| w.changelog.clone().unwrap());
    page.update(cx, |p, cx| p.videos().update(cx, |v, _| v.set_reader(fake.reader(), true)));
    let video = figure(body, "![");
    let at = bounds(cx, handle, &format!("{video}-card")).unwrap().center();
    gpui::VisualTestContext::from_window(handle.into(), cx).simulate_event(gpui::MouseDownEvent {
        position: at,
        button: gpui::MouseButton::Left,
        click_count: 1,
        ..Default::default()
    });
    // The click, then the page left, before the copy's task has run.
    let window = gpui::AnyWindowHandle::from(handle);
    cx.update_window(window, |_, window, cx| {
        let up = gpui::MouseUpEvent { position: at, button: gpui::MouseButton::Left, click_count: 1, ..Default::default() };
        window.dispatch_event(gpui::PlatformInput::MouseUp(up), cx);
    })
    .unwrap();
    super::remote_tests::update(cx, handle, |w, window, cx| {
        w.perform(HostCall::ShowView(View::Issues), window, cx);
    });
    draw(cx, handle);
    settle(cx, "the copy", |_| asked(&far) > 0);
    linger(cx);
    draw(cx, handle);
    run(cx, handle, CommandKind::ShowView(View::Changelog));
    settle(cx, "it at rest", |cx| bounds(cx, handle, &format!("{video}-rest")).is_some());
    linger(cx);
    assert_eq!(fake.tape("demo.mp4").open, 0);
}

#[gpui::test]
fn a_far_documents_images_are_copied_here(cx: &mut TestAppContext) {
    use crate::views::docs::tests::{ask_of, FakeHub};
    setup(cx);
    cx.update(|cx| cx.set_global(TerminalSettings::default()));
    let far = FarHost::new("ffdoc");
    let docs = far.home().join("far-docs");
    png(&docs.join("Plans/assets/a.png"), 200, 120, 1);
    let text = "# Foo\n\nText.\n\n![Shot](assets/a.png)\n";
    std::fs::write(docs.join("Plans/foo.md"), text).unwrap();
    far.asked.lock().unwrap().docs = Some(docs);
    let mut hub = FakeHub::sample();
    hub.entries.insert("Plans/foo.md".into(), (false, "Foo".into(), text.into()));
    let ports = crate::views::docs::DocsPorts {
        ask: ask_of(&Arc::new(Mutex::new(hub))),
        store: shelbi_app::settings::store::Disk::store(PROJECT),
    };
    cx.update(|cx| cx.set_global(ports));

    let handle = open(cx, &far);
    super::remote_tests::update(cx, handle, |w, window, cx| w.perform(HostCall::ShowView(View::Docs), window, cx));
    super::remote_tests::update(cx, handle, |w, window, cx| {
        w.docs.clone().unwrap().update(cx, |d, cx| d.open_doc("Plans/foo.md", window, cx))
    });
    let file = FarFile {
        project: ProjectKey::remote(HOST, PROJECT),
        file: FileRef::DocsImage { doc: "Plans/foo.md".into(), url: "assets/a.png".into() },
    };
    settle(cx, "the document's image", |cx| {
        draw(cx, handle);
        cx.update(|cx| matches!(crate::far_files::as_copied(ImageSource::Far(file.clone()), cx), ImageSource::File(_)))
    });
}

#[gpui::test]
fn a_relative_link_in_a_far_document_opens_its_target_from_there(cx: &mut TestAppContext) {
    use crate::views::docs::tests::{ask_of, FakeHub};
    setup(cx);
    cx.update(|cx| cx.set_global(TerminalSettings::default()));
    let far = FarHost::new("ffrel");
    let text = "# Auth\n\nSee [Setup](../Guides/setup.md) and [Gone](Gone%20doc.md).\n";
    let mut hub = FakeHub::sample();
    hub.entries.insert("Guides".into(), (true, "Guides".into(), String::new()));
    hub.entries.insert("Plans/auth.md".into(), (false, "Auth".into(), text.into()));
    hub.entries.insert("Guides/setup.md".into(), (false, "Setup".into(), "# Setup\n".into()));
    let ports = crate::views::docs::DocsPorts {
        ask: ask_of(&Arc::new(Mutex::new(hub))),
        store: shelbi_app::settings::store::Disk::store(PROJECT),
    };
    cx.update(|cx| cx.set_global(ports));

    let handle = open(cx, &far);
    super::remote_tests::update(cx, handle, |w, window, cx| w.perform(HostCall::ShowView(View::Docs), window, cx));
    super::remote_tests::update(cx, handle, |w, window, cx| {
        w.docs.clone().unwrap().update(cx, |d, cx| d.open_doc("Plans/auth.md", window, cx))
    });
    let docs = read(cx, handle, |w, _| w.docs.clone().unwrap());
    let open_path = |cx: &mut TestAppContext| docs.read_with(cx, |d, _| d.open_path().map(str::to_string));
    let mods = if crate::keys::MAC { gpui::Modifiers::command() } else { gpui::Modifiers::control() };
    let click = |cx: &mut TestAppContext, link: &str| {
        let editor = docs.read_with(cx, |d, _| d.doc_editor()).expect("the editor shows");
        let src = text.find(link).unwrap() + 2;
        settle(cx, "the document painted", |cx| {
            draw(cx, handle);
            editor.read_with(cx, |e, _| e.point_of(src)).is_some()
        });
        let at = editor.read_with(cx, |e, _| e.point_of(src)).unwrap();
        gpui::VisualTestContext::from_window(handle.into(), cx).simulate_click(at, mods);
    };

    // A missing one: the docs say so, and the document stays open.
    click(cx, "[Gone]");
    settle(cx, "the missing document's notice", |cx| {
        docs.read_with(cx, |d, _| d.notice() == Some("There's no Plans/Gone doc.md in these docs."))
    });
    assert_eq!(open_path(cx).as_deref(), Some("Plans/auth.md"));
    assert_eq!(cx.opened_url(), None);

    // Up a folder: that project's document opens in its Documentation.
    click(cx, "[Setup]");
    settle(cx, "the linked document", |cx| open_path(cx).as_deref() == Some("Guides/setup.md"));
    assert_eq!(read(cx, handle, |w, _| w.client.view().clone()), View::Docs);
}
