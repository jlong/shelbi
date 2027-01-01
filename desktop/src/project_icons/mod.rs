//! Project icons as the app draws them: each open project's image, read off
//! the UI thread ([`draw`](mod@draw)) once per file, size and mode, and kept
//! up with its settings and its file.
//!
//! A window says which projects its tabs show as it draws ([`want`]), and
//! draws what's here ([`icon`]). While any are wanted, a timer looks at them:
//!
//! - One on this machine each [`TICK`]: a few file checks, and nothing is read
//!   unless its settings or its icon's file changed
//!   (`shelbi_app::project_icon::look`).
//! - One on another machine each [`FAR_TICKS`], and as soon as its connection
//!   is back. It's asked for the project's icon, never for a path, over the
//!   connection the window has (`shelbi_app::far_files`), and sends a file only
//!   when it isn't the version here. The copy shows while the machine is away.
//!
//! What's here shows until its replacement is drawn, so a change never flashes
//! the dot. A file that's missing or can't be drawn leaves the tab its dot, and
//! Settings says why ([`problem`]).

mod draw;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Global, RenderImage, WindowId};
use image::{Frame, RgbaImage};
use shelbi_app::far_files::{FarFile, FarFiles, FileRef, FileRefusal, FileStamp};
use shelbi_app::project_icon::{look, read_file, Found, IconProblem, Seen, Version};
use shelbi_app::source::{ProjectKey, ProjectLink};

/// How often a project here is looked at.
const TICK: Duration = Duration::from_secs(1);
/// How many ticks apart a project on another machine is asked about.
const FAR_TICKS: u32 = 15;

/// An icon's side in a tab, in points.
pub const TAB_SIDE: f32 = 20.0;
/// And in Settings.
pub const PREVIEW_SIDE: f32 = 20.0;

/// The working dot on an icon's corner, as shares of the icon's side: its
/// middle, across and down, its width, and the radius of the room round it.
/// In a tab the middle is 18.25pt in, so the dot reaches 2pt past the icon's
/// bottom right, out over the corner it rounds off.
pub const BADGE_CENTER: f32 = 13.0 / 16.0 + 2.0 / TAB_SIDE;
pub const BADGE_SIDE: f32 = 6.0 / 16.0;
pub const BADGE_ROOM: f32 = 4.5 / 16.0;

/// An icon drawn at one size, with a macOS app icon's corners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawnIcon {
    pub whole: Arc<RenderImage>,
    /// With room in its corner for the working dot.
    pub notched: Arc<RenderImage>,
    /// What was cut for it, in its place: over [`Self::notched`], the whole
    /// icon.
    pub piece: Arc<RenderImage>,
}

impl DrawnIcon {
    fn new(image: RgbaImage) -> DrawnIcon {
        let image = draw::rounded(image);
        let notched = draw::notched(&image, BADGE_CENTER, BADGE_ROOM);
        let piece = draw::piece(&image, &notched);
        DrawnIcon { whole: texture(image), notched: texture(notched), piece: texture(piece) }
    }

    fn release(self, cx: &mut App) {
        cx.drop_image(self.whole, None);
        cx.drop_image(self.notched, None);
        cx.drop_image(self.piece, None);
    }
}

/// `image` as gpui takes one: blue first, not premultiplied.
fn texture(mut image: RgbaImage) -> Arc<RenderImage> {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(image)]))
}

/// The icon in one file, for one mode.
#[derive(Default)]
struct Picture {
    /// The version shown, or on its way.
    version: Option<Version>,
    /// By the side in device pixels.
    drawn: HashMap<u32, DrawnIcon>,
    problem: Option<String>,
}

#[derive(Default)]
struct Held {
    seen: Option<Seen>,
    /// It's to be looked at whatever [`Self::seen`] says.
    fresh: bool,
    /// It's being looked at.
    looking: bool,
    light: Picture,
    dark: Picture,
    /// Its machine answered last time (a remote one).
    up: bool,
}

impl Held {
    fn picture(&mut self, dark: bool) -> &mut Picture {
        if dark { &mut self.dark } else { &mut self.light }
    }
}

#[derive(Default)]
struct Icons {
    projects: HashMap<ProjectKey, Held>,
    /// The projects each window's tabs show.
    wanted: HashMap<WindowId, Vec<ProjectKey>>,
    /// The sides, in device pixels, the open windows draw them at.
    sides: Vec<u32>,
    /// The copies from other machines. Not the documents' ([`crate::far_files`]):
    /// an icon has no view that keeps its connection, and waits for no other
    /// file.
    far: FarFiles,
    ticking: bool,
    ticks: u32,
}

impl Global for Icons {}

fn icons(cx: &mut App) -> &mut Icons {
    if !cx.has_global::<Icons>() {
        cx.set_global(Icons::default());
        cx.on_app_quit(|cx| {
            cx.global::<Icons>().far.clean_up();
            async {}
        })
        .detach();
    }
    cx.global_mut::<Icons>()
}

fn pixels(side: f32, scale: f32) -> u32 {
    (side * scale).round().max(1.0) as u32
}

/// `window`, at `scale`, shows `projects` in its tabs: their icons are read,
/// and followed until it shows others or closes. Called as it draws, so it does
/// nothing when that's as it was.
pub fn want(window: WindowId, projects: Vec<ProjectKey>, scale: f32, cx: &mut App) {
    // A test's windows read nothing unless it asked for icons.
    if cfg!(test) && !cx.has_global::<Icons>() {
        return;
    }
    let store = icons(cx);
    let sizes = [TAB_SIDE, PREVIEW_SIDE].map(|side| pixels(side, scale));
    let resized = sizes.iter().any(|side| !store.sides.contains(side));
    if !resized && store.wanted.get(&window) == Some(&projects) {
        return;
    }
    if resized {
        store.sides.extend(sizes);
        store.sides.sort_unstable();
        store.sides.dedup();
    }
    let all: Vec<_> = store.wanted.values().flatten().cloned().collect();
    let new: Vec<_> = projects.iter().filter(|p| resized || !all.contains(p)).cloned().collect();
    store.wanted.insert(window, projects);
    if resized {
        for held in store.projects.values_mut() {
            // Drawn again, at the new size too.
            (held.light.version, held.dark.version) = (None, None);
        }
    }
    for project in new {
        recheck(&project, cx);
    }
    tick_later(cx);
}

/// `project`'s icon in a `dark` or a light window, `side` points square at
/// `scale`. `None` while it has none to draw.
pub fn icon(project: &ProjectKey, dark: bool, side: f32, scale: f32, cx: &App) -> Option<DrawnIcon> {
    let held = cx.try_global::<Icons>()?.projects.get(project)?;
    // With no dark one the icon serves both; with one that can't be drawn,
    // dark mode has the dot.
    let has_dark = held.dark.version.is_some() || held.dark.problem.is_some() || !held.dark.drawn.is_empty();
    let picture = if dark && has_dark { &held.dark } else { &held.light };
    let side = pixels(side, scale);
    picture.drawn.get(&side).or_else(|| picture.drawn.values().next()).cloned()
}

/// `project`'s light or `dark` icon itself, for Settings' row of it.
pub fn preview(project: &ProjectKey, dark: bool, scale: f32, cx: &App) -> Option<DrawnIcon> {
    let held = cx.try_global::<Icons>()?.projects.get(project)?;
    let picture = if dark { &held.dark } else { &held.light };
    picture.drawn.get(&pixels(PREVIEW_SIDE, scale)).cloned()
}

/// Why `project`'s light or `dark` icon isn't shown.
pub fn problem(project: &ProjectKey, dark: bool, cx: &App) -> Option<String> {
    let held = cx.try_global::<Icons>()?.projects.get(project)?;
    if dark { &held.dark } else { &held.light }.problem.clone()
}

/// `project`'s icon was changed here: look at it now.
pub fn recheck(project: &ProjectKey, cx: &mut App) {
    if cfg!(test) && !cx.has_global::<Icons>() {
        return;
    }
    let store = icons(cx);
    store.projects.entry(project.clone()).or_default().fresh = true;
    if project.is_local() {
        look_at(vec![project.clone()], cx);
    } else {
        store.far.recheck(project);
        ask(project, cx);
        for dark in [false, true] {
            show_far(&far_file(project, dark), dark, cx);
        }
    }
}

fn tick_later(cx: &mut App) {
    let store = icons(cx);
    if std::mem::replace(&mut store.ticking, true) {
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(TICK).await;
        if !cx.update(tick) {
            return;
        }
    })
    .detach();
}

/// Look at every project wanted. Whether any still is.
fn tick(cx: &mut App) -> bool {
    let open: Vec<_> = cx.windows().iter().map(|window| window.window_id()).collect();
    let store = icons(cx);
    store.wanted.retain(|window, _| open.contains(window));
    store.ticks = store.ticks.wrapping_add(1);
    let round = store.ticks.is_multiple_of(FAR_TICKS);
    let mut projects: Vec<_> = store.wanted.values().flatten().cloned().collect();
    projects.sort();
    projects.dedup();
    if projects.is_empty() {
        store.ticking = false;
        return false;
    }
    let (here, far): (Vec<_>, Vec<_>) = projects.into_iter().partition(ProjectKey::is_local);
    for project in far {
        let up = link(&project, cx).is_some_and(|link| link.is_up());
        let store = icons(cx);
        let was = store.projects.entry(project.clone()).or_default().up;
        if up && (round || !was) {
            store.far.recheck(&project);
        }
        ask(&project, cx);
    }
    look_at(here, cx);
    true
}

// ---- projects here ----------------------------------------------------------

fn look_at(projects: Vec<ProjectKey>, cx: &mut App) {
    let store = icons(cx);
    let asked: Vec<_> = projects
        .into_iter()
        .filter_map(|project| {
            let held = store.projects.entry(project.clone()).or_default();
            // On a disk that doesn't answer, one look waits for it.
            if std::mem::replace(&mut held.looking, true) {
                return None;
            }
            let fresh = std::mem::take(&mut held.fresh);
            let last = held.seen.clone().filter(|_| !fresh);
            Some((project, last))
        })
        .collect();
    if asked.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let looked = cx
            .background_executor()
            .spawn(async move {
                let look = |(project, last): (ProjectKey, Option<Seen>)| {
                    let found = look(&project.name, last.as_ref());
                    (project, found)
                };
                asked.into_iter().map(look).collect::<Vec<_>>()
            })
            .await;
        cx.update(|cx| {
            let mut again = Vec::new();
            for (project, found) in looked {
                let held = icons(cx).projects.entry(project.clone()).or_default();
                held.looking = false;
                if held.fresh {
                    again.push(project.clone());
                }
                let Some((seen, Found { light, dark })) = found else {
                    continue;
                };
                held.seen = Some(seen);
                let said = |found: Option<Result<Version, IconProblem>>| found.map(|f| f.map_err(|e| e.to_string()));
                show(&project, false, said(light), cx);
                show(&project, true, said(dark), cx);
            }
            look_at(again, cx);
        });
    })
    .detach();
}

// ---- projects on other machines ---------------------------------------------

/// The link to `project` over its machine's connection, which the app holds
/// while any window has tabs there.
fn link(project: &ProjectKey, cx: &App) -> Option<ProjectLink> {
    let remote = crate::machine_registry::try_registry(cx)?.remote(project.host()?)?;
    Some(remote.link_for(&project.name))
}

fn far_file(project: &ProjectKey, dark: bool) -> FarFile {
    FarFile { project: project.clone(), file: FileRef::ProjectIcon { dark } }
}

/// Ask `project`'s machine for its icons, those that are due.
fn ask(project: &ProjectKey, cx: &mut App) {
    let link = link(project, cx);
    let up = link.as_ref().is_some_and(ProjectLink::is_up);
    icons(cx).projects.entry(project.clone()).or_default().up = up;
    for dark in [false, true] {
        let file = far_file(project, dark);
        let (_, job) = icons(cx).far.want(&file, up);
        let (Some(job), Some(link)) = (job, link.clone()) else {
            continue;
        };
        cx.spawn(async move |cx| {
            let landed = cx.background_executor().spawn(async move { job.run(&link) }).await;
            cx.update(|cx| {
                icons(cx).far.landed(landed);
                show_far(&file, dark, cx);
            });
        })
        .detach();
    }
}

/// Show what `file`'s machine last sent. What's here stays when it said
/// nothing: it's away, or hasn't answered yet.
fn show_far(file: &FarFile, dark: bool, cx: &mut App) {
    let far = &icons(cx).far;
    if far.copy_of(file).is_none() && (far.is_dropped(file) || far.is_copying(file)) {
        return;
    }
    let found = match (far.copy_of(file), far.refusal(file)) {
        // Each version is a path of its own.
        (Some(path), _) => Some(Ok((path.to_path_buf(), FileStamp { size: 0, modified: None }))),
        (None, Some(FileRefusal::NotReferred)) => None,
        (None, _) => far.problem(file).map(Err),
    };
    show(&file.project, dark, found, cx);
}

// ---- drawing ----------------------------------------------------------------

/// `project`'s settings have `found` for its light or `dark` icon: draw it, if
/// it isn't what's here.
fn show(project: &ProjectKey, dark: bool, found: Option<Result<Version, String>>, cx: &mut App) {
    let store = icons(cx);
    let sides = store.sides.clone();
    let picture = store.projects.entry(project.clone()).or_default().picture(dark);
    let version = match found {
        Some(Ok(version)) => version,
        none => {
            picture.version = None;
            return clear(project, dark, none.and_then(Result::err), cx);
        }
    };
    if picture.version.as_ref() == Some(&version) {
        return;
    }
    picture.version = Some(version.clone());
    let project = project.clone();
    cx.spawn(async move |cx| {
        let path = version.0.clone();
        let drawn = cx.background_executor().spawn(async move { draw_file(&path, &sides) }).await;
        cx.update(|cx| {
            let picture = icons(cx).projects.entry(project.clone()).or_default().picture(dark);
            // Another came while this was drawn.
            if picture.version.as_ref() != Some(&version) {
                return;
            }
            match drawn {
                Ok(drawn) => {
                    picture.problem = None;
                    let old = std::mem::replace(&mut picture.drawn, drawn);
                    old.into_values().for_each(|icon| icon.release(cx));
                    cx.refresh_windows();
                }
                Err(why) => clear(&project, dark, Some(why.to_string()), cx),
            }
        });
    })
    .detach();
}

/// Show no light or `dark` icon for `project`, and say `why`.
fn clear(project: &ProjectKey, dark: bool, why: Option<String>, cx: &mut App) {
    let picture = icons(cx).projects.entry(project.clone()).or_default().picture(dark);
    let changed = picture.problem != why || !picture.drawn.is_empty();
    picture.problem = why;
    let old = std::mem::take(&mut picture.drawn);
    old.into_values().for_each(|icon| icon.release(cx));
    if changed {
        cx.refresh_windows();
    }
}

fn draw_file(path: &Path, sides: &[u32]) -> Result<HashMap<u32, DrawnIcon>, IconProblem> {
    let bytes = read_file(path)?;
    sides.iter().map(|side| Ok((*side, DrawnIcon::new(draw::draw(&bytes, *side)?)))).collect()
}

/// Read icons in this test's windows.
#[cfg(test)]
pub fn enable(cx: &mut App) {
    icons(cx);
}

/// Show the images `light` and `dark` for `project`, at once, from no file.
#[cfg(any(test, feature = "visual-check"))]
pub fn stage(project: &ProjectKey, light: Option<&[u8]>, dark: Option<&[u8]>, scale: f32, cx: &mut App) {
    let version = || Some((Default::default(), FileStamp { size: 0, modified: None }));
    let picture = |bytes: Option<&[u8]>| {
        let Some(bytes) = bytes else { return Picture::default() };
        let one = |side| (pixels(side, scale), DrawnIcon::new(draw::draw(bytes, pixels(side, scale)).unwrap()));
        Picture { version: version(), drawn: [TAB_SIDE, PREVIEW_SIDE].map(one).into(), problem: None }
    };
    let held = Held { light: picture(light), dark: picture(dark), ..Held::default() };
    icons(cx).projects.insert(project.clone(), held);
}

/// Say `why` in place of `project`'s light or `dark` icon.
#[cfg(any(test, feature = "visual-check"))]
pub fn stage_problem(project: &ProjectKey, dark: bool, why: &str, cx: &mut App) {
    clear(project, dark, Some(why.to_string()), cx);
}
