//! Files a remote project's changelog and docs refer to, copied here to show:
//! the images in an entry or a document, and an entry's attachments. And the
//! project's icon, which its settings name ([`crate::project_icon`]).
//!
//! - **The request** ([`FileRequest`]) names what refers to the file and how
//!   it's written there ([`FileRef`]), never a path to read. It's one of the
//!   app's requests ([`crate::far`]), as a diff's images are, with the same
//!   [`ImageBytes`] and the same [`MAX_IMAGE_BYTES`].
//! - **The far side** ([`answer`]) reads the entry or the document, checks
//!   that it does refer to the file, resolves the reference as a window there
//!   would ([`resolve_image`], [`ImageBase`]), and refuses one that ends up
//!   outside the changelog's or the docs' folder, by `..`, a symlink or an
//!   absolute path.
//! - **Pieces.** A file comes [`PIECE`] bytes at a time, each asked for once
//!   the one before it is here, so the terminals on the same connection never
//!   wait behind a whole file. It's also how a 50 MB attachment fits the
//!   control socket's frames.
//! - **The near side** keeps each file it copied ([`FarFiles`]) in a private
//!   folder under the temp directory, for as long as the app runs, and draws
//!   it from there. [`FarFiles::want`] says what to show for one now, and
//!   hands out a [`Job`] when it's this file's turn. A file already here is
//!   asked about again after [`FarFiles::recheck`], and copied again only
//!   when it changed.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use shelbi_client::ClientError;
use shelbi_state::changelog::attachments::MAX_ATTACHMENT_BYTES;
use shelbi_state::FileTime;

use crate::changelog::{file_name, is_video, resolve_image, ImageSource};
use crate::changelog_files::{shown_name, unreadable, within};
use crate::diff::image::{file_size, ImageBytes, MAX_IMAGE_BYTES};
use crate::docs_document::ImageBase;
use crate::far::{Reply, Request};
use crate::source::{ProjectKey, ProjectLink};

/// The most of a file one answer carries. Small enough that a terminal's
/// output on the same connection waits a moment at most.
pub const PIECE: usize = 128 * 1024;
/// How many images are copied at a time.
pub const AT_ONCE: usize = 3;
/// How many times a copy starts over because the file changed under it.
const RESTARTS: usize = 3;

/// A file, by what refers to it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileRef {
    /// An image in changelog entry `entry`'s description, as written there.
    ChangelogImage { entry: String, url: String },
    /// One of changelog entry `entry`'s attachments, by its recorded path, or
    /// a video its description shows.
    ChangelogAttachment { entry: String, path: String },
    /// An image in the docs' document `doc`, as written there.
    DocsImage { doc: String, url: String },
    /// The project's icon, or the one it has for dark mode.
    ProjectIcon { dark: bool },
}

impl FileRef {
    /// The largest file read for this.
    fn max(&self) -> u64 {
        match self {
            FileRef::ChangelogImage { .. } | FileRef::DocsImage { .. } => MAX_IMAGE_BYTES as u64,
            FileRef::ChangelogAttachment { .. } => MAX_ATTACHMENT_BYTES,
            FileRef::ProjectIcon { .. } => crate::project_icon::MAX_BYTES,
        }
    }

    /// The name its copy has here: the one it's asked for by, which is the
    /// one its button shows ([`local_name`]).
    pub fn name(&self) -> String {
        match self {
            FileRef::ChangelogImage { url, .. } | FileRef::DocsImage { url, .. } => local_name(&file_name(url)),
            FileRef::ChangelogAttachment { path, .. } => local_name(path),
            FileRef::ProjectIcon { .. } => "icon".to_string(),
        }
    }

    /// Whether a file named `sent` on its machine is the one asked for. An
    /// image is only ever drawn, so a link to one of another name will do.
    fn is_named(&self, sent: &str) -> bool {
        match self {
            FileRef::ChangelogImage { .. } | FileRef::DocsImage { .. } | FileRef::ProjectIcon { .. } => true,
            FileRef::ChangelogAttachment { .. } => self.name().eq_ignore_ascii_case(&local_name(sent)),
        }
    }
}

/// A [`FileRef`] in a project on another machine.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FarFile {
    pub project: ProjectKey,
    pub file: FileRef,
}

/// Which version of a file it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    pub modified: Option<FileTime>,
}

impl FileStamp {
    pub(crate) fn of(meta: &std::fs::Metadata) -> FileStamp {
        FileStamp { size: meta.len(), modified: FileTime::modified(meta) }
    }
}

/// Asks for a piece of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRequest {
    pub file: FileRef,
    /// The version the asker has, whole (`at` is 0) or up to `at`.
    #[serde(default)]
    pub have: Option<FileStamp>,
    /// Where the piece starts.
    #[serde(default)]
    pub at: u64,
}

/// The far daemon's answer to a [`FileRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileReply {
    /// It's the version the asker has.
    Same,
    /// It isn't the version the asker has part of: start over.
    Changed,
    Piece { name: String, stamp: FileStamp, bytes: ImageBytes },
    Refused(FileRefusal),
}

/// Why the far side doesn't send a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileRefusal {
    /// It isn't there.
    Missing,
    TooLarge { size: u64, max: u64 },
    /// It's outside the changelog's or the docs' folder, or for an icon the
    /// project's.
    Outside,
    /// The entry or the document, as it's saved there, doesn't refer to it. Or
    /// the project's settings name no icon.
    NotReferred,
    /// It couldn't be read, and why.
    Failed(String),
}

// ---- the far side -----------------------------------------------------------

/// The docs' folder here and the text of one of its documents, for
/// [`answer`]: the docs' service's, which this crate sits below.
pub type ReadDoc<'a> = dyn Fn(&str) -> Result<(PathBuf, String), String> + 'a;

/// Answer `request` on `project`'s machine.
pub fn answer(project: &str, request: &FileRequest, doc: &ReadDoc<'_>) -> FileReply {
    let piece = locate(project, &request.file, doc).and_then(|path| read_piece(&path, request));
    piece.unwrap_or_else(FileReply::Refused)
}

/// The file `file` means, all links in its path followed.
fn locate(project: &str, file: &FileRef, doc: &ReadDoc<'_>) -> Result<PathBuf, FileRefusal> {
    match file {
        FileRef::ChangelogImage { entry, url } => {
            let (dir, entry) = changelog_entry(project, entry)?;
            if !shows_image(&entry.body, url) {
                return Err(FileRefusal::NotReferred);
            }
            inside(&dir, resolve_image(Some(&dir), url))
        }
        FileRef::ChangelogAttachment { entry, path } => {
            let (dir, entry) = changelog_entry(project, entry)?;
            let recorded = entry.attachments.iter().any(|a| a.path == *path);
            if !recorded && !(is_video(path) && shows_image(&entry.body, path)) {
                return Err(FileRefusal::NotReferred);
            }
            inside(&dir, ImageSource::File(dir.join(path)))
        }
        FileRef::DocsImage { doc: path, url } => {
            let (root, text) = doc(path).map_err(FileRefusal::Failed)?;
            let drawn = crate::markdown_edit::blocks::Doc::parse(&text);
            if !drawn.rows.iter().flat_map(|row| &row.images).any(|image| image.url.trim() == url) {
                return Err(FileRefusal::NotReferred);
            }
            let base = ImageBase { root: Some(root.clone()), doc: path.clone(), far: None };
            inside(&root, base.source(url))
        }
        FileRef::ProjectIcon { dark } => {
            let failed = |e: crate::project_icon::IconProblem| FileRefusal::Failed(e.to_string());
            let (root, path) =
                crate::project_icon::setting_path(project, *dark).map_err(failed)?.ok_or(FileRefusal::NotReferred)?;
            within(&root, &root.join(path))
        }
    }
}

/// `project`'s changelog folder, and its entry `id`.
fn changelog_entry(
    project: &str,
    id: &str,
) -> Result<(PathBuf, shelbi_state::changelog::ChangelogEntry), FileRefusal> {
    use shelbi_state::changelog;
    let failed = |e: shelbi_core::Error| FileRefusal::Failed(e.to_string());
    let mut parts = Path::new(id).components();
    if !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) {
        return Err(FileRefusal::NotReferred);
    }
    let dir = changelog::changelog_dir(project).map_err(failed)?;
    let path = dir.join(format!("{id}.md"));
    let text = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FileRefusal::NotReferred,
        _ => FileRefusal::Failed(e.to_string()),
    })?;
    Ok((dir, changelog::parse_entry(id, &path, &text).map_err(failed)?))
}

/// Whether `markdown` shows an image whose destination is `url`.
fn shows_image(markdown: &str, url: &str) -> bool {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    Parser::new_ext(markdown, options)
        .any(|event| matches!(event, Event::Start(Tag::Image { dest_url, .. }) if dest_url.trim() == url))
}

/// The file `source` names, when it's in `root` once every link in its path
/// is followed.
fn inside(root: &Path, source: ImageSource) -> Result<PathBuf, FileRefusal> {
    match source {
        ImageSource::File(path) | ImageSource::Missing(path) => within(root, &path),
        ImageSource::Outside => Err(FileRefusal::Outside),
        ImageSource::Web(_) | ImageSource::Far(_) | ImageSource::Unavailable => Err(FileRefusal::NotReferred),
    }
}

/// The piece of the file at `path` that `request` asks for.
fn read_piece(path: &Path, request: &FileRequest) -> Result<FileReply, FileRefusal> {
    // Before it's opened: opening a pipe would wait for its writer.
    if !std::fs::metadata(path).map_err(unreadable)?.is_file() {
        return Err(FileRefusal::Missing);
    }
    let mut file = std::fs::File::open(path).map_err(unreadable)?;
    let meta = file.metadata().map_err(unreadable)?;
    let stamp = FileStamp::of(&meta);
    let max = request.file.max();
    if stamp.size > max {
        return Err(FileRefusal::TooLarge { size: stamp.size, max });
    }
    match (request.at, request.have) {
        (0, Some(have)) if have == stamp => return Ok(FileReply::Same),
        (0, _) => {}
        (_, have) if have != Some(stamp) => return Ok(FileReply::Changed),
        _ => {}
    }
    file.seek(SeekFrom::Start(request.at)).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(PIECE as u64).read_to_end(&mut bytes).map_err(unreadable)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(FileReply::Piece { name, stamp, bytes: ImageBytes(bytes) })
}

// ---- the near side ----------------------------------------------------------

/// Why a file isn't here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    Refused(FileRefusal),
    /// The far machine couldn't be asked, or stopped answering partway.
    Dropped,
    /// The Shelbi there is from before it could send files.
    TooOld,
    /// What came isn't named as the file asked for: its name there.
    Misnamed(String),
    /// The two machines don't both have it: why, and which to update.
    NotAgreed(String),
    Failed(String),
}

impl FetchError {
    /// What a file's place says, for one on `host`.
    pub fn message(&self, host: &str) -> String {
        let host = crate::remote_window::bare_host(host);
        let size = |n: &u64| file_size(usize::try_from(*n).unwrap_or(usize::MAX));
        match self {
            FetchError::Refused(FileRefusal::Missing) => format!("The file is missing on {host}"),
            FetchError::Refused(FileRefusal::TooLarge { size: n, max }) => {
                format!("Too large to show here ({}, over {} MB)", size(n), max / (1024 * 1024))
            }
            FetchError::Refused(FileRefusal::Outside) => {
                format!("The file is outside the project\u{2019}s own folder on {host}")
            }
            FetchError::Refused(FileRefusal::NotReferred) => format!("Not saved on {host} yet"),
            FetchError::Dropped => format!("The connection to {host} dropped"),
            FetchError::TooOld => format!("Update Shelbi on {host} to see this here"),
            FetchError::NotAgreed(why) => why.clone(),
            FetchError::Misnamed(name) => format!("The file on {host} has another name: {}", shown_name(name)),
            FetchError::Refused(FileRefusal::Failed(why)) | FetchError::Failed(why) => {
                format!("Couldn\u{2019}t copy it from {host}: {why}")
            }
        }
    }

    fn of(e: ClientError) -> FetchError {
        match e {
            ClientError::Mutation(e) if e.to_string().contains("unknown variant") => FetchError::TooOld,
            ClientError::Mutation(e) => FetchError::Failed(e.to_string()),
            ClientError::ControlProtocolMismatch { .. } | ClientError::RelayServicesUnsupported { .. } => {
                FetchError::TooOld
            }
            ClientError::NotAgreed(why) => FetchError::NotAgreed(why),
            ClientError::Io(e) if e.kind() == std::io::ErrorKind::InvalidData => FetchError::Failed(e.to_string()),
            _ => FetchError::Dropped,
        }
    }
}

/// A file copied whole.
struct Copied {
    /// [`FileRef::name`].
    name: String,
    stamp: FileStamp,
    bytes: Vec<u8>,
}

/// Copy `file` over `link`, a piece at a time; `None` when it's still the
/// version `have`. Blocking.
fn copy(link: &ProjectLink, file: &FileRef, have: Option<FileStamp>) -> Result<Option<Copied>, FetchError> {
    let copied = link.far_talk(|ask| {
        let copied = copy_with(file, have, &mut |request| match ask(&Request::File(request))? {
            Reply::File(reply) => Ok(reply),
            other => Err(ClientError::Relay(format!("the far daemon answered something else ({other:?})"))),
        });
        match copied {
            Ok(copied) => Ok(Ok(copied)),
            Err(CopyError::Fetch(e)) => Ok(Err(e)),
            // The talk's own to judge: it starts over on a daemon that
            // replaces one on its way out.
            Err(CopyError::Client(e)) => Err(e),
        }
    });
    copied.map_err(FetchError::of)?
}

enum CopyError {
    Client(ClientError),
    Fetch(FetchError),
}

type AskFile<'a> = dyn FnMut(FileRequest) -> Result<FileReply, ClientError> + 'a;

fn copy_with(file: &FileRef, have: Option<FileStamp>, ask: &mut AskFile<'_>) -> Result<Option<Copied>, CopyError> {
    let failed = |why: &str| Err(CopyError::Fetch(FetchError::Failed(why.to_string())));
    'start: for _ in 0..RESTARTS {
        let mut got: Option<Copied> = None;
        loop {
            let (have, at) = match &got {
                None => (have, 0),
                Some(got) => (Some(got.stamp), got.bytes.len() as u64),
            };
            match ask(FileRequest { file: file.clone(), have, at }).map_err(CopyError::Client)? {
                FileReply::Same if got.is_none() => return Ok(None),
                FileReply::Same | FileReply::Changed => continue 'start,
                FileReply::Refused(why) => return Err(CopyError::Fetch(FetchError::Refused(why))),
                FileReply::Piece { name, stamp, bytes } => {
                    // The far side keeps to the limit; so does this one.
                    if stamp.size > file.max() {
                        let why = FileRefusal::TooLarge { size: stamp.size, max: file.max() };
                        return Err(CopyError::Fetch(FetchError::Refused(why)));
                    }
                    if !file.is_named(&name) {
                        return Err(CopyError::Fetch(FetchError::Misnamed(name)));
                    }
                    let file = got.get_or_insert_with(|| Copied { name: file.name(), stamp, bytes: Vec::new() });
                    if file.stamp != stamp || (bytes.0.is_empty() && (file.bytes.len() as u64) < stamp.size) {
                        continue 'start;
                    }
                    file.bytes.extend(bytes.0);
                    match (file.bytes.len() as u64).cmp(&stamp.size) {
                        std::cmp::Ordering::Less => {}
                        std::cmp::Ordering::Equal => return Ok(got),
                        std::cmp::Ordering::Greater => return failed("more came than the file holds"),
                    }
                }
            }
        }
    }
    failed("it kept changing")
}

/// A name a file from another machine may have here: its last component, with
/// nothing Windows won't have in one, and nothing that doesn't show.
pub(crate) fn local_name(name: &str) -> String {
    let name = shown_name(&shelbi_client::relay::services::put_file_name(name));
    let name: String = name.chars().map(|c| if "<>:\"|?*".contains(c) { '-' } else { c }).collect();
    match name.trim_end_matches(['.', ' ']) {
        "" => "file".to_string(),
        name => name.to_string(),
    }
}

/// Where copies are kept, made when the first one is.
#[derive(Debug, Default)]
struct Store {
    /// The images', which goes when the app quits, and the attachments',
    /// which doesn't: another app may have one open.
    dirs: Mutex<(Option<PathBuf>, Option<PathBuf>)>,
}

impl Store {
    /// Save `copied`, in a folder of its own: a new version is a new path, so
    /// nothing that keeps images by path shows the old one. It's marked as
    /// downloaded, or it isn't kept.
    fn save(&self, file: &FileRef, copied: &Copied) -> std::io::Result<PathBuf> {
        use shelbi_client::relay::services::fresh_private_dir;
        let root = {
            let mut dirs = self.dirs.lock().unwrap_or_else(|p| p.into_inner());
            let dir = match file {
                FileRef::ChangelogAttachment { .. } => &mut dirs.1,
                FileRef::ChangelogImage { .. } | FileRef::DocsImage { .. } | FileRef::ProjectIcon { .. } => &mut dirs.0,
            };
            match dir {
                Some(dir) if dir.is_dir() => dir.clone(),
                dir => dir.insert(fresh_private_dir(&std::env::temp_dir(), "shelbi-files-")?).clone(),
            }
        };
        let path = fresh_private_dir(&root, "")?.join(local_name(&copied.name));
        std::fs::write(&path, &copied.bytes)?;
        if let Err(e) = shelbi_core::platform::mark_downloaded(&path) {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        Ok(path)
    }

    /// Delete the images' folder.
    fn clean_up(&self) {
        if let Some(dir) = self.dirs.lock().unwrap_or_else(|p| p.into_inner()).0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.clean_up();
    }
}

/// What to show for a far file now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// On its way, or waiting its turn.
    Loading,
    /// Here.
    File(PathBuf),
    /// Not here, and why ([`FetchError::message`]).
    Failed(String),
}

/// What's known of one far file.
#[derive(Debug, Default)]
struct Held {
    copy: Option<(PathBuf, FileStamp)>,
    error: Option<FetchError>,
    /// The project's round ([`FarFiles::recheck`]) it was last asked about in.
    asked: Option<u64>,
    loading: bool,
}

/// The far files the app has copied, and what became of the rest. One per
/// app, on its UI thread; the copying is each [`Job`]'s, off it.
#[derive(Debug, Default)]
pub struct FarFiles {
    files: HashMap<FarFile, Held>,
    /// Each project's round: a file is asked about once a round.
    rounds: HashMap<ProjectKey, u64>,
    copying: usize,
    store: Arc<Store>,
}

/// One file to copy, off the UI thread.
#[derive(Debug)]
pub struct Job {
    file: FarFile,
    have: Option<FileStamp>,
    round: u64,
    /// It holds one of the [`AT_ONCE`] places.
    placed: bool,
    store: Arc<Store>,
}

/// How a [`Job`] ended, for [`FarFiles::landed`].
#[derive(Debug)]
pub struct Landed {
    file: FarFile,
    round: u64,
    placed: bool,
    /// The copy, or `None` when the one here is still right.
    result: Result<Option<(PathBuf, FileStamp)>, FetchError>,
}

impl Job {
    /// Copy it over `link`. Blocking.
    pub fn run(self, link: &ProjectLink) -> Landed {
        let result = copy(link, &self.file.file, self.have).and_then(|copied| match copied {
            None => Ok(None),
            Some(copied) => match self.store.save(&self.file.file, &copied) {
                Ok(path) => Ok(Some((path, copied.stamp))),
                Err(e) => Err(FetchError::Failed(format!("it couldn\u{2019}t be saved here ({e})"))),
            },
        });
        Landed { file: self.file, round: self.round, placed: self.placed, result }
    }
}

impl FarFiles {
    /// What to show for `file` now, and the job to run when it's to be copied
    /// (or asked about again) and a place is free. A client calls this for
    /// each image it draws, and draws again when one lands: so the files
    /// waiting are the ones in view, and one scrolled past never starts.
    /// `up` is whether its machine can be asked.
    pub fn want(&mut self, file: &FarFile, up: bool) -> (Shown, Option<Job>) {
        let round = self.rounds.get(&file.project).copied().unwrap_or_default();
        let held = self.files.entry(file.clone()).or_default();
        let mut job = None;
        if !held.loading && held.asked != Some(round) {
            if !up {
                held.error = Some(FetchError::Dropped);
            } else {
                // Back again: it's loading, not dropped.
                if held.error == Some(FetchError::Dropped) {
                    held.error = None;
                }
                if self.copying < AT_ONCE {
                    self.copying += 1;
                    held.loading = true;
                    job = Some(held.job(file, round, true, &self.store));
                }
            }
        }
        (held.shown(file), job)
    }

    /// The job that copies `file` now, whatever else is copying: an
    /// attachment the user asked for. `None` while it's already on its way.
    pub fn open(&mut self, file: &FarFile) -> Option<Job> {
        let round = self.rounds.get(&file.project).copied().unwrap_or_default();
        let held = self.files.entry(file.clone()).or_default();
        if std::mem::replace(&mut held.loading, true) {
            return None;
        }
        held.error = None;
        Some(held.job(file, round, false, &self.store))
    }

    /// `file`'s copy, when it's here, asking for nothing.
    pub fn copy_of(&self, file: &FarFile) -> Option<&Path> {
        self.files.get(file)?.copy.as_ref().map(|(path, _)| path.as_path())
    }

    /// Whether `file` is being copied now.
    pub fn is_copying(&self, file: &FarFile) -> bool {
        self.files.get(file).is_some_and(|held| held.loading)
    }

    /// Why `file` isn't here, when the last try failed.
    pub fn problem(&self, file: &FarFile) -> Option<String> {
        match self.files.get(file)?.shown(file) {
            Shown::Failed(why) => Some(why),
            Shown::Loading | Shown::File(_) => None,
        }
    }

    /// Why `file` isn't here, as its machine said it.
    pub fn refusal(&self, file: &FarFile) -> Option<&FileRefusal> {
        match self.files.get(file)?.error.as_ref()? {
            FetchError::Refused(why) => Some(why),
            _ => None,
        }
    }

    /// Whether a dropped connection kept `file` from arriving.
    pub fn is_dropped(&self, file: &FarFile) -> bool {
        self.files.get(file).is_some_and(|held| held.error == Some(FetchError::Dropped))
    }

    /// `job` ended.
    pub fn landed(&mut self, landed: Landed) {
        if landed.placed {
            self.copying = self.copying.saturating_sub(1);
        }
        let held = self.files.entry(landed.file).or_default();
        held.loading = false;
        held.asked = Some(landed.round);
        held.error = None;
        match landed.result {
            Ok(None) => {}
            Ok(Some(copy)) => held.copy = Some(copy),
            Err(e) => {
                // The copy here may still be right: only the machine's own
                // word drops it.
                if matches!(e, FetchError::Refused(_) | FetchError::Misnamed(_)) {
                    held.copy = None;
                }
                held.error = Some(e);
            }
        }
    }

    /// Something of `project`'s changed, or its page was opened: ask about
    /// each of its files again the next time it's wanted. What's here still
    /// shows meanwhile.
    pub fn recheck(&mut self, project: &ProjectKey) {
        *self.rounds.entry(project.clone()).or_default() += 1;
    }

    /// Whether a dropped connection kept one of `project`'s files from
    /// arriving.
    pub fn has_dropped(&self, project: &ProjectKey) -> bool {
        self.files.iter().any(|(file, held)| file.project == *project && held.error == Some(FetchError::Dropped))
    }

    /// `project`'s machine can be asked again: the images a dropped
    /// connection kept from arriving are asked for the next time they're
    /// wanted. An attachment waits for another click, its note gone.
    pub fn retry_dropped(&mut self, project: &ProjectKey) {
        for (file, held) in &mut self.files {
            if file.project == *project && held.error == Some(FetchError::Dropped) {
                held.error = None;
                held.asked = None;
            }
        }
    }

    /// Delete the images copied here (the app is quitting).
    pub fn clean_up(&self) {
        self.store.clean_up();
    }
}

impl Held {
    fn job(&self, file: &FarFile, round: u64, placed: bool, store: &Arc<Store>) -> Job {
        // Asked about only while the copy is still there (temp folders get
        // cleaned); else it's copied again.
        let have = self.copy.as_ref().filter(|(path, _)| path.is_file()).map(|(_, stamp)| *stamp);
        Job { file: file.clone(), have, round, placed, store: store.clone() }
    }

    fn shown(&self, file: &FarFile) -> Shown {
        match (&self.copy, &self.error) {
            (Some((path, _)), _) => Shown::File(path.clone()),
            (None, Some(e)) => Shown::Failed(e.message(file.project.host().unwrap_or("the project\u{2019}s machine"))),
            (None, None) => Shown::Loading,
        }
    }
}

#[cfg(test)]
#[path = "far_files_tests.rs"]
mod tests;
