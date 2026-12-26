//! Images and attachments on a remote project's machine, as the views draw
//! them: the app's one [`FarFiles`] (`shelbi_app::far_files`, which decides
//! what's asked for and when), its copying off the UI thread, and the views
//! to draw again when a file lands.
//!
//! A view on a remote project holds a [`Using`] while it's open, which is how
//! its project's files are reached: once no view does, nothing here keeps the
//! connection. The copies outlive the views, so a page opened again shows
//! them at once.
//!
//! [`here`] is asked for each image drawn. The views that asked draw again
//! whenever a file lands, so an image waiting its turn starts then if it's
//! still in view. While a dropped connection keeps any from arriving, a timer
//! asks whether the machine is back ([`RETRY`]).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

use gpui::{App, EntityId, Global, SharedString, Window};
use shelbi_app::changelog::ImageSource;
use shelbi_app::far_files::{FarFile, FarFiles, Shown};
use shelbi_app::source::{ProjectKey, ProjectLink};

/// How often a dropped connection is looked at again.
const RETRY: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Files {
    files: FarFiles,
    /// The links the open views reach each project by.
    links: HashMap<ProjectKey, Vec<Weak<ProjectLink>>>,
    /// The views that drew a far image since the last file landed.
    waiting: HashSet<EntityId>,
    retrying: bool,
}

impl Global for Files {}

impl Files {
    /// A link to `project`, one that's up when there is one.
    fn link(&self, project: &ProjectKey) -> Option<Rc<ProjectLink>> {
        let links: Vec<_> = self.links.get(project)?.iter().filter_map(Weak::upgrade).collect();
        links.iter().find(|link| link.is_up()).or(links.first()).cloned()
    }
}

fn files(cx: &mut App) -> &mut Files {
    if !cx.has_global::<Files>() {
        cx.set_global(Files::default());
        cx.on_app_quit(|cx| {
            cx.global::<Files>().files.clean_up();
            async {}
        })
        .detach();
    }
    cx.global_mut::<Files>()
}

/// A view's hold on its project's files.
pub struct Using {
    link: Rc<ProjectLink>,
}

impl Using {
    pub fn project(&self) -> &ProjectKey {
        self.link.key()
    }
}

/// A view on `link`'s project opened: its images are reached over `link`
/// while the view keeps this. `None` for a project on this machine.
pub fn using(link: &ProjectLink, cx: &mut App) -> Option<Using> {
    if !link.is_remote() {
        return None;
    }
    let held = Rc::new(link.clone());
    let files = files(cx);
    let links = files.links.entry(link.key().clone()).or_default();
    links.retain(|link| link.strong_count() > 0);
    links.push(Rc::downgrade(&held));
    recheck(link.key(), cx);
    Some(Using { link: held })
}

/// Something of `project`'s changed, or a page of it was opened: ask about
/// each file again as it's drawn, and copy the ones that changed.
pub fn recheck(project: &ProjectKey, cx: &mut App) {
    if project.is_local() {
        return;
    }
    files(cx).files.recheck(project);
    draw_again(cx);
}

/// What `source` has to draw now: the source to draw here (`None` while it's
/// on its way), or why there's none. While drawing: the view draws again when
/// that changes.
pub fn here(source: &ImageSource, window: &Window, cx: &mut App) -> Result<Option<ImageSource>, SharedString> {
    let file = match source {
        ImageSource::File(_) | ImageSource::Web(_) => return Ok(Some(source.clone())),
        ImageSource::Missing(_) => return Err("Image missing".into()),
        ImageSource::Outside => return Err("Image is outside the changelog\u{2019}s folder".into()),
        ImageSource::Unavailable => return Err("Image not available here".into()),
        ImageSource::Far(file) => file,
    };
    let view = window.current_view();
    let store = files(cx);
    store.waiting.insert(view);
    let link = store.link(&file.project);
    let (shown, job) = store.files.want(file, link.as_ref().is_some_and(|link| link.is_up()));
    if let (Some(job), Some(link)) = (job, link) {
        let link = (*link).clone();
        cx.spawn(async move |cx| {
            let landed = cx.background_executor().spawn(async move { job.run(&link) }).await;
            cx.update(|cx| {
                files(cx).files.landed(landed);
                draw_again(cx);
            });
        })
        .detach();
    }
    watch_dropped(cx);
    match shown {
        Shown::File(path) => Ok(Some(ImageSource::File(path))),
        Shown::Loading => Ok(None),
        Shown::Failed(why) => Err(why.into()),
    }
}

/// `source`, or its copy here when it's a far one that has been copied.
/// Outside a draw: it asks for nothing.
pub fn as_copied(source: ImageSource, cx: &App) -> ImageSource {
    let copy = match &source {
        ImageSource::Far(file) => cx.try_global::<Files>().and_then(|f| f.files.copy_of(file)).map(PathBuf::from),
        _ => None,
    };
    copy.map_or(source, ImageSource::File)
}

/// Copy the attachment `file` here if it isn't, or changed, and hand it to
/// `open`; `view` draws again as it starts and ends.
pub fn open(file: &FarFile, view: EntityId, open: impl FnOnce(PathBuf, &mut App) + 'static, cx: &mut App) {
    let store = files(cx);
    let Some(link) = store.link(&file.project) else {
        return;
    };
    let Some(job) = store.files.open(file) else {
        return;
    };
    cx.notify(view);
    let (link, file) = ((*link).clone(), file.clone());
    cx.spawn(async move |cx| {
        let landed = cx.background_executor().spawn(async move { job.run(&link) }).await;
        cx.update(|cx| {
            let store = files(cx);
            store.files.landed(landed);
            // One copied before still opens when the machine can't say
            // whether it changed.
            let copy = store.files.copy_of(&file).map(PathBuf::from);
            cx.notify(view);
            if let Some(path) = copy {
                open(path, cx);
            }
        });
    })
    .detach();
}

/// What an attachment's row says beside its button in place of its size:
/// that it's being copied, or why it couldn't be.
pub fn note(file: &FarFile, cx: &App) -> Option<String> {
    if cx.try_global::<Files>()?.files.is_copying(file) {
        return Some("Downloading\u{2026}".into());
    }
    failed(file, cx)
}

/// Why `file` isn't here, when the last try failed.
pub fn failed(file: &FarFile, cx: &App) -> Option<String> {
    cx.try_global::<Files>()?.files.problem(file)
}

fn draw_again(cx: &mut App) {
    for view in std::mem::take(&mut files(cx).waiting) {
        cx.notify(view);
    }
}

/// While a dropped connection keeps files from arriving, look every
/// [`RETRY`] whether their machine is back, and draw again when it is.
fn watch_dropped(cx: &mut App) {
    let store = files(cx);
    if store.retrying || !store.links.keys().any(|project| store.files.has_dropped(project)) {
        return;
    }
    store.retrying = true;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(RETRY).await;
        cx.update(|cx| {
            let store = files(cx);
            store.retrying = false;
            let dropped: Vec<ProjectKey> =
                store.links.keys().filter(|project| store.files.has_dropped(project)).cloned().collect();
            for project in dropped {
                if store.link(&project).is_some_and(|link| link.is_up()) {
                    store.files.retry_dropped(&project);
                }
            }
            // Drawing asks again, and looks again while some are still
            // dropped.
            draw_again(cx);
        });
    })
    .detach();
}
