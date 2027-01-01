//! Project icons (`project-icons`) in the tabs: an icon takes the dot's place
//! and its tab grows by what it is wider, on the smoke test's headless window; the files
//! behind them, followed from a real project's settings; and a remote
//! project's, over the in-process far host ([`FarHost`]), whose side answers
//! with the real `far_files::answer`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{point, px, size, Modifiers, TestAppContext, WindowAppearance};
use shelbi_app::theme::ThemePreference;

use super::remote_tests::{draw, linger, open as open_remote, read, settle, setup, update};
use super::tabs_tests::{bounds, drag_tab, drawn, open, release};
use super::*;
use crate::project_icons::{self, TAB_SIDE};
use crate::remote_fixture::{FarHost, HOST, PROJECT};
use crate::views::workflows_state::tests::Home;

const RED: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><rect width='8' height='8' fill='red'/></svg>";
const BLUE: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><circle cx='4' cy='4' r='4' fill='blue'/></svg>";

/// The color in the middle of `project`'s icon, blue first as gpui has it.
fn middle(project: &ProjectKey, dark: bool, cx: &App) -> Option<[u8; 3]> {
    let icon = project_icons::icon(project, dark, TAB_SIDE, 1.0, cx)?;
    let bytes = icon.whole.as_bytes(0).unwrap();
    let side = TAB_SIDE as usize;
    let at = (side / 2 * side + side / 2) * 4;
    Some([bytes[at], bytes[at + 1], bytes[at + 2]])
}

const RED_BGR: Option<[u8; 3]> = Some([0, 0, 255]);
const BLUE_BGR: Option<[u8; 3]> = Some([255, 0, 0]);

/// Put `project`'s folder at `root` and its settings' `icon:` to `icon`.
fn place(project: &str, root: &Path, icon: &str) {
    let yaml = shelbi_state::projects_dir().unwrap().join(format!("{project}.yaml"));
    let text = std::fs::read_to_string(&yaml).unwrap();
    let mut out = String::new();
    for line in text.lines().take_while(|line| !line.starts_with("icon:")) {
        match line.split_once("work_dir:") {
            Some((before, _)) => out += &format!("{before}work_dir: '{}'\n", root.display()),
            None => out += &format!("{line}\n"),
        }
    }
    std::fs::write(yaml, out + icon).unwrap();
}

fn stage(h: &mut super::smoke::Harness, project: &str, light: Option<&str>, dark: Option<&str>) {
    let (light, dark) = (light.map(str::as_bytes), dark.map(str::as_bytes));
    h.cx.update(|_, cx| project_icons::stage(&ProjectKey::local(project), light, dark, 1.0, cx));
    h.window.update(&mut h.cx, |_, cx| cx.notify());
}

#[gpui::test]
fn an_icon_takes_the_dots_place_and_its_name_keeps_the_gap(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let parts = ["tab-alpha", "tab-dot-alpha", "tab-name-alpha", "tab-beta", "tab-plus"];
    let plain = parts.map(|part| bounds(&mut h, part));
    assert_eq!(plain[1].size, size(px(16.0), px(16.0)));
    assert!(!drawn(&mut h, "tab-dot-alpha-icon"), "no icon: the dot");
    stage(&mut h, "alpha", Some(RED), None);
    let before = parts.map(|part| bounds(&mut h, part));
    let icon = bounds(&mut h, "tab-dot-alpha-icon");
    assert_eq!((icon.size, icon.left()), (size(px(20.0), px(20.0)), plain[1].left()), "20pt, from where the dot was");
    assert_eq!(icon.center().y, plain[1].center().y, "in the middle of the pill");
    assert_eq!(before[2].left() - icon.right(), plain[2].left() - plain[1].right(), "the name's gap");
    assert_eq!(before[0].size, plain[0].size + size(px(4.0), px(0.0)), "the tab as tall, and as much wider");
    assert_eq!(before[3].size, plain[3].size, "a tab with a dot as it was");
    assert!(!drawn(&mut h, "tab-dot-beta-icon"), "beta has none");

    // Working: a dot on its corner, and the dot itself where there's no icon.
    assert!(!drawn(&mut h, "tab-dot-alpha-badge"));
    h.cx.update(|_, cx| cx.global::<Catalog>().set_working(&["alpha", "beta"]));
    h.window.update(&mut h.cx, |_, cx| cx.notify());
    let (icon, badge) = (bounds(&mut h, "tab-dot-alpha-icon"), bounds(&mut h, "tab-dot-alpha-badge"));
    // 2pt past the icon's corner, across and down, and clear of the name.
    let past = badge.bottom_right() - icon.bottom_right();
    assert!((past.x - px(2.0)).abs() < px(0.01) && (past.y - px(2.0)).abs() < px(0.01), "{past:?} past the corner");
    assert_eq!(badge.size, size(px(7.5), px(7.5)));
    assert!(badge.right() + px(4.0) < before[2].left(), "{badge:?} by the name at {:?}", before[2]);
    assert!(!drawn(&mut h, "tab-dot-beta-badge"));
    assert_eq!(parts.map(|part| bounds(&mut h, part)), before);

    // Hovered, the ×, which closes; closing, the spinner.
    h.cx.simulate_mouse_move(before[0].center(), None, Modifiers::none());
    h.cx.run_until_parked();
    let close = bounds(&mut h, "tab-close-alpha");
    assert_eq!((close.center(), close.size), (icon.center(), size(px(16.0), px(16.0))));
    assert_eq!(bounds(&mut h, "tab-name-alpha"), before[2], "the name stays put");
    assert!(!drawn(&mut h, "tab-dot-alpha-icon"));
    h.window.update(&mut h.cx, |w, cx| {
        w.closing_tabs.insert("alpha".into());
        cx.notify();
    });
    assert!(drawn(&mut h, "tab-closing-alpha") && !drawn(&mut h, "tab-dot-alpha-icon"));
    assert_eq!(bounds(&mut h, "tab-beta"), before[3]);
}

/// The system fades the piece of the icon with the dot, so the window draws
/// nothing for either.
#[gpui::test]
fn a_working_tab_with_an_icon_draws_nothing_between_changes(cx: &mut TestAppContext) {
    let layers = crate::elements::breathing::tests::Fakes::on();
    let mut h = open(cx, &["alpha", "beta"], &[]);
    stage(&mut h, "beta", Some(RED), None);
    h.cx.update(|_, cx| cx.global::<Catalog>().set_working(&["beta"]));
    h.window.update(&mut h.cx, |_, cx| cx.notify());
    let wait = |h: &mut super::smoke::Harness, ms: u64| {
        for _ in 0..ms / 20 {
            h.cx.executor().advance_clock(Duration::from_millis(20));
            h.cx.run_until_parked();
        }
    };
    wait(&mut h, 1200);
    assert_eq!(layers.count(), 1, "the system has beta's dot");
    let icon = bounds(&mut h, "tab-dot-beta-icon");
    let behind = layers.behind.borrow()[0].1.clone().expect("and the piece of its icon");
    assert_eq!(behind.bounds, icon);
    let held = h.cx.update(|_, cx| project_icons::icon(&ProjectKey::local("beta"), false, TAB_SIDE, 1.0, cx)).unwrap();
    assert_eq!(behind.image, held.piece);

    let draws = layers.frames.get();
    assert!(draws > 0);
    wait(&mut h, 5000);
    assert_eq!(layers.frames.get(), draws, "no draws in 5 s");
}

#[gpui::test]
fn a_dragged_and_a_renamed_tab_keep_their_icon(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    stage(&mut h, "alpha", Some(RED), None);
    let to = bounds(&mut h, "tab-beta").center();
    drag_tab(&mut h, "tab-alpha", to);
    let (icon, ghost) = (bounds(&mut h, "tab-drag-ghost-dot-icon"), bounds(&mut h, "tab-drag-ghost"));
    assert_eq!((icon.size, icon.center().y), (size(px(20.0), px(20.0)), ghost.center().y), "the ghost carries it");
    assert_eq!(icon.left() - ghost.left(), px(16.0), "as far in as in its tab");
    release(&mut h, to);
    // Off the tab, which shows its × under the pointer.
    h.cx.simulate_mouse_move(point(px(600.0), px(400.0)), None, Modifiers::none());
    h.cx.run_until_parked();
    assert!(drawn(&mut h, "tab-dot-alpha-icon"));

    let window = h.window.clone();
    h.cx.update(|win, cx| window.update(cx, |w, cx| w.begin_rename("beta", crate::views::name_field::NamePlace::Tab, win, cx)));
    stage(&mut h, "beta", Some(BLUE), None);
    assert!(drawn(&mut h, "tab-rename") && drawn(&mut h, "tab-dot-beta-icon"));
}

#[gpui::test]
fn a_dark_icon_shows_in_dark_mode_and_one_serves_both(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    stage(&mut h, "alpha", Some(RED), Some(BLUE));
    stage(&mut h, "beta", Some(RED), None);
    let shown = |h: &mut super::smoke::Harness, appearance, preference| {
        h.cx.update(|_, cx| cx.set_global(Theme::resolve(preference, appearance)));
        h.window.read_with(&h.cx, |w, cx| {
            let icon = |id: &str| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap().icon.unwrap();
            (icon("alpha"), icon("beta"))
        })
    };
    let dark = shown(&mut h, WindowAppearance::Dark, ThemePreference::Dark);
    let light = shown(&mut h, WindowAppearance::Light, ThemePreference::Light);
    assert_ne!(dark.0, light.0, "alpha has one for each");
    assert_eq!(dark.1, light.1, "beta's serves both");
    let alpha = ProjectKey::local("alpha");
    let colors = h.cx.update(|_, cx| (middle(&alpha, false, cx), middle(&alpha, true, cx)));
    assert_eq!(colors, (RED_BGR, BLUE_BGR));
    // On a Retina display each is drawn at twice the pixels.
    h.cx.update(|_, cx| {
        project_icons::stage(&alpha, Some(RED.as_bytes()), Some(BLUE.as_bytes()), 2.0, cx);
        let icon = project_icons::icon(&alpha, false, TAB_SIDE, 2.0, cx).unwrap();
        assert_eq!(icon.whole.size(0), size(gpui::DevicePixels(40), gpui::DevicePixels(40)));
        project_icons::stage(&alpha, Some(RED.as_bytes()), Some(BLUE.as_bytes()), 1.0, cx);
    });

    // One that can't be drawn is the dot, in its own mode alone.
    h.cx.update(|_, cx| project_icons::stage_problem(&alpha, true, "The file is missing.", cx));
    let colors = h.cx.update(|_, cx| (middle(&alpha, false, cx), middle(&alpha, true, cx)));
    assert_eq!(colors, (RED_BGR, None));
}

/// A window whose tabs show local project `alpha`, its folder a temp one.
struct Followed {
    _home: Home,
    root: PathBuf,
    h: super::smoke::Harness,
    alpha: ProjectKey,
}

impl Followed {
    fn new(cx: &mut TestAppContext, tag: &str) -> Followed {
        let home = Home::with_project(tag, "alpha");
        let root = home.root.join("checkout");
        std::fs::create_dir_all(&root).unwrap();
        let mut h = open(cx, &["alpha"], &[]);
        let alpha = ProjectKey::local("alpha");
        h.cx.update(|window, cx| {
            project_icons::enable(cx);
            project_icons::want(window.window_handle().window_id(), vec![alpha.clone()], 1.0, cx);
        });
        h.cx.run_until_parked();
        Followed { _home: home, root, h, alpha }
    }

    fn tick(&mut self) {
        self.h.cx.executor().advance_clock(Duration::from_millis(1100));
        self.h.cx.run_until_parked();
    }

    fn colors(&mut self) -> [Option<[u8; 3]>; 2] {
        let alpha = self.alpha.clone();
        self.h.cx.update(|_, cx| [false, true].map(|dark| middle(&alpha, dark, cx)))
    }

    fn problem(&mut self, dark: bool) -> Option<String> {
        let alpha = self.alpha.clone();
        self.h.cx.update(|_, cx| project_icons::problem(&alpha, dark, cx))
    }
}

#[gpui::test]
fn open_tabs_follow_the_setting_and_the_file(cx: &mut TestAppContext) {
    let mut f = Followed::new(cx, "icon-follow");
    assert_eq!(f.colors(), [None, None]);
    std::fs::write(f.root.join("a.svg"), RED).unwrap();
    place("alpha", &f.root, "icon: a.svg\n");
    f.tick();
    assert_eq!(f.colors(), [RED_BGR, RED_BGR], "one serves both modes");
    assert!(drawn(&mut f.h, "tab-dot-alpha-icon"));

    // Nothing changed: it isn't drawn again.
    let icon = |f: &mut Followed| {
        let alpha = f.alpha.clone();
        f.h.cx.update(|_, cx| project_icons::icon(&alpha, false, TAB_SIDE, 1.0, cx))
    };
    let was = icon(&mut f);
    f.tick();
    assert_eq!(icon(&mut f), was);

    // The file itself, then a dark one.
    std::fs::write(f.root.join("a.svg"), BLUE).unwrap();
    f.tick();
    assert_eq!(f.colors(), [BLUE_BGR, BLUE_BGR]);
    std::fs::write(f.root.join("b.svg"), RED).unwrap();
    place("alpha", &f.root, "icon:\n  light: a.svg\n  dark: b.svg\n");
    f.tick();
    assert_eq!(f.colors(), [BLUE_BGR, RED_BGR]);

    // Gone, and back as it was.
    std::fs::rename(f.root.join("a.svg"), f.root.join("c.svg")).unwrap();
    f.tick();
    assert_eq!(f.colors(), [None, RED_BGR]);
    assert_eq!(f.problem(false).as_deref(), Some("The file is missing."));
    std::fs::rename(f.root.join("c.svg"), f.root.join("a.svg")).unwrap();
    f.tick();
    assert_eq!((f.colors(), f.problem(false)), ([BLUE_BGR, RED_BGR], None));

    place("alpha", &f.root, "icon: none\n");
    f.tick();
    assert_eq!(f.colors(), [None, None]);
    assert!(!drawn(&mut f.h, "tab-dot-alpha-icon") && drawn(&mut f.h, "tab-dot-alpha"), "the dot again");
}

#[gpui::test]
fn a_file_that_cant_be_an_icon_leaves_the_dot_and_says_why(cx: &mut TestAppContext) {
    let mut f = Followed::new(cx, "icon-refused");
    std::fs::write(f.root.join("notes.svg"), "just words").unwrap();
    std::fs::write(f.root.join("cut.png"), b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x08\0\0\0\x08\x08\x06\0\0\0").unwrap();
    std::fs::write(f.root.join("big.png"), vec![0u8; 6 * 1024 * 1024]).unwrap();
    std::fs::write(f._home.root.join("outside.svg"), RED).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(f._home.root.join("outside.svg"), f.root.join("link.svg")).unwrap();
    let cases = [
        "notes.svg",
        "cut.png",
        "big.png",
        "../outside.svg",
        "gone.svg",
        #[cfg(unix)]
        "link.svg",
    ];
    for case in cases {
        place("alpha", &f.root, &format!("icon: {case}\n"));
        f.tick();
        assert_eq!(f.colors(), [None, None], "{case}");
        assert!(f.problem(false).is_some(), "{case} says why");
        assert!(drawn(&mut f.h, "tab-dot-alpha") && !drawn(&mut f.h, "tab-dot-alpha-icon"), "{case}: the dot");
    }
}

// ---- a project on another machine -------------------------------------------

fn icons_asked(far: &FarHost) -> usize {
    far.asked.lock().unwrap().files().len()
}

/// The far project's folder, its icon red.
fn far_icon(far: &FarHost) -> PathBuf {
    let root = far.home().join("far-checkout");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.svg"), RED).unwrap();
    place(PROJECT, &root, "icon: a.svg\n");
    root
}

#[gpui::test]
fn a_remote_tab_shows_its_machines_icon_and_keeps_it_while_thats_away(cx: &mut TestAppContext) {
    setup(cx);
    cx.update(project_icons::enable);
    let far = FarHost::new("icon-far");
    let root = far_icon(&far);
    let handle = open_remote(cx, &far);
    let key = ProjectKey::remote(HOST, PROJECT);
    let color = |cx: &mut TestAppContext| cx.update(|cx| middle(&key, true, cx));
    draw(cx, handle);
    settle(cx, "the far icon", |cx| color(cx) == RED_BGR);
    let on_tab = |cx: &mut TestAppContext| {
        read(cx, handle, |w, cx| w.tab_props(cx).iter().find(|t| t.name == key.to_string()).unwrap().icon.is_some())
    };
    assert!(on_tab(cx));
    // It's asked for the project's icon, by no path.
    for asked in far.asked.lock().unwrap().files() {
        assert!(matches!(asked.file, shelbi_app::far_files::FileRef::ProjectIcon { .. }));
    }

    // Asked again later, it answers that it's the same.
    let before = icons_asked(&far);
    settle(cx, "another look", |_| icons_asked(&far) > before);
    linger(cx);
    let again = far.asked.lock().unwrap().files().split_off(before);
    let light = |r: &&shelbi_app::far_files::FileRequest| r.file == shelbi_app::far_files::FileRef::ProjectIcon { dark: false };
    assert!(again.iter().filter(light).all(|r| r.have.is_some() && r.at == 0), "only whether it changed: {again:?}");

    // A changed file comes.
    std::fs::write(root.join("a.svg"), BLUE).unwrap();
    settle(cx, "the far change", |cx| color(cx) == BLUE_BGR);

    // Away, it stays, and what changed meanwhile comes once it's back.
    far.drop_link();
    std::fs::write(root.join("a.svg"), format!("{RED}\n")).unwrap();
    cx.executor().advance_clock(Duration::from_secs(60));
    linger(cx);
    assert_eq!(color(cx), BLUE_BGR);
    assert!(on_tab(cx));
    far.restore_link();
    far.link.connect(&|| Ok(())).unwrap();
    settle(cx, "the change made while it was away", |cx| color(cx) == RED_BGR);
}

#[gpui::test]
fn a_remote_projects_rows_choose_among_the_images_there(cx: &mut TestAppContext) {
    use crate::views::settings_nav::SettingsPage;
    setup(cx);
    cx.update(|cx| {
        project_icons::enable(cx);
        cx.set_global(TerminalSettings::default());
    });
    let far = FarHost::new("icon-far-set");
    let root = far_icon(&far);
    place(PROJECT, &root, "");
    std::fs::write(root.join("dark.svg"), BLUE).unwrap();
    let handle = open_remote(cx, &far);
    update(cx, handle, |w, window, cx| w.open_settings(Some(SettingsPage::Properties), window, cx));
    let page = read(cx, handle, |w, cx| match &w.route {
        Route::Settings(view) => view.read(cx).properties(),
        _ => panic!("Settings is open"),
    });
    update(cx, handle, |_, window, cx| page.update(cx, |p, cx| p.load(window, cx)));
    settle(cx, "the far settings", |cx| cx.update(|cx| page.read(cx).form().editable()));

    let files = cx.update(|cx| page.read(cx).icon_files(false));
    update(cx, handle, |_, window, cx| files.update(cx, |s, cx| s.open(window, cx)));
    settle(cx, "the images there", |cx| cx.update(|cx| files.read(cx).shown_options(cx).len() == 2));
    let choose = |cx: &mut TestAppContext, dark, path: &str| {
        let path = path.to_string();
        update(cx, handle, |_, window, cx| page.update(cx, |p, cx| p.choose_icon(dark, path, window, cx)));
    };
    choose(cx, false, "a.svg");
    let saved = || shelbi_state::load_project(PROJECT).unwrap().icon.and_then(|i| i.icon().cloned());
    settle(cx, "the icon's save", |cx| saved().is_some() && !cx.update(|cx| page.read(cx).form().saving()));
    let key = ProjectKey::remote(HOST, PROJECT);
    settle(cx, "it on the tab", |cx| cx.update(|cx| middle(&key, false, cx)) == RED_BGR);
    choose(cx, true, "dark.svg");
    settle(cx, "the dark one on the tab", |cx| cx.update(|cx| middle(&key, true, cx)) == BLUE_BGR);

    // The far side refuses what isn't in its project.
    choose(cx, false, "../projects/far.yaml");
    settle(cx, "the refusal", |cx| cx.update(|cx| page.read(cx).form().icon_refused(false).is_some()));
    assert_eq!(saved().unwrap().light, "a.svg");
}
