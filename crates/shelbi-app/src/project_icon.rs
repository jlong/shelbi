//! A project's icon file: which files may be one, and reading it. The CLI,
//! `shelbi config lint`, Settings, the desktop's tabs and a remote project's
//! machine all go by this. What the setting itself says is
//! [`shelbi_core::icon`]'s.
//!
//! - **Inside the project.** The path is relative to the project's folder,
//!   and the file must be in that folder once every link and `..` in its path
//!   is followed ([`within`]). The folder is a repository that may not be the
//!   user's own, so nothing here trusts what it names.
//! - **PNG, SVG, JPEG or ICO**, told by the file's bytes and not its name (a
//!   `favicon.ico` is often a PNG). At most [`MAX_BYTES`], and a picture of at
//!   most [`MAX_SIDE`] pixels a side.
//! - **[`check`] reads the header**, not the picture: enough to refuse what
//!   isn't an image before it's saved, with no decoder here. A damaged picture
//!   with a good header is found when the desktop draws it, and Settings says
//!   so.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use shelbi_core::platform::canonicalize;
use shelbi_core::{Host, IconSetting, Project, ProjectIcon};

use crate::changelog_files::within;
use crate::diff::git::{GitRunner, HostGit};
use crate::diff::image::{dimensions, file_size, ImageFormat, LFS_POINTER};
use crate::docs_document::normalized;
use crate::far::{Reply, Request};
use crate::far_files::{FileRefusal, FileStamp};
use crate::source::ProjectLink;

/// The largest icon file read.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// The most pixels a side of a picture may have.
pub const MAX_SIDE: u32 = 4096;
/// The most files [`candidates`] names.
pub const MAX_CANDIDATES: usize = 1000;
/// The extensions a file picker offers.
pub const EXTENSIONS: &[&str] = &["svg", "png", "ico", "jpg", "jpeg"];
/// The formats, as the user reads them.
pub const FORMATS: &str = "PNG, SVG, JPEG or ICO";

/// What kind of image a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconFormat {
    Png,
    Svg,
    Jpeg,
    Ico,
}

impl IconFormat {
    pub fn label(self) -> &'static str {
        match self {
            IconFormat::Png => "PNG",
            IconFormat::Svg => "SVG",
            IconFormat::Jpeg => "JPEG",
            IconFormat::Ico => "ICO",
        }
    }
}

/// Why a file can't be the icon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconProblem {
    Missing,
    /// It's outside the project's folder, itself or by a link.
    Outside,
    /// More than [`MAX_BYTES`].
    TooLarge { size: u64 },
    /// More than [`MAX_SIDE`] a side.
    TooManyPixels { width: u32, height: u32 },
    /// It isn't one of the four formats.
    NotAnImage,
    /// A Git LFS pointer: the image itself was never downloaded.
    LfsPointer,
    /// It's one of them, but damaged.
    Damaged(IconFormat),
    /// It couldn't be read, and why.
    Unreadable(String),
    /// The project has no folder on this machine.
    NoFolder,
}

/// What's wrong, as a sentence with no name in it.
impl std::fmt::Display for IconProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IconProblem::Missing => f.write_str("The file is missing."),
            IconProblem::Outside => f.write_str("The file is outside the project\u{2019}s folder."),
            IconProblem::TooLarge { size } => write!(
                f,
                "The file is too large ({}, over {} MB).",
                file_size(usize::try_from(*size).unwrap_or(usize::MAX)),
                MAX_BYTES / (1024 * 1024)
            ),
            IconProblem::TooManyPixels { width, height } => {
                write!(f, "The image is too large ({width} \u{d7} {height}, over {MAX_SIDE} pixels a side).")
            }
            IconProblem::NotAnImage => write!(f, "The file isn\u{2019}t a {FORMATS} image."),
            IconProblem::LfsPointer => f.write_str("Git LFS hasn\u{2019}t downloaded the image."),
            IconProblem::Damaged(format) => write!(f, "The {} image is damaged.", format.label()),
            IconProblem::Unreadable(why) => write!(f, "The file couldn\u{2019}t be read ({why})."),
            IconProblem::NoFolder => f.write_str("The project has no folder on this machine."),
        }
    }
}

impl From<FileRefusal> for IconProblem {
    fn from(why: FileRefusal) -> IconProblem {
        match why {
            FileRefusal::Missing | FileRefusal::NotReferred => IconProblem::Missing,
            FileRefusal::Outside => IconProblem::Outside,
            FileRefusal::TooLarge { size, .. } => IconProblem::TooLarge { size },
            FileRefusal::Failed(why) => IconProblem::Unreadable(why),
        }
    }
}

/// `project`'s folder on this machine.
pub fn folder(project: &Project) -> Result<PathBuf, IconProblem> {
    shelbi_state::git_host::hub_checkout(project).ok_or(IconProblem::NoFolder)
}

/// The folder on this machine of the project called `name`, or why there's
/// none. Blocking.
pub fn folder_of(name: &str) -> Result<PathBuf, String> {
    let project = shelbi_state::load_project(name).map_err(|e| e.to_string())?;
    folder(&project).map_err(|why| why.to_string())
}

/// The real path of the icon written as `path` in the project at `root`.
pub fn find(root: &Path, path: &str) -> Result<PathBuf, IconProblem> {
    Ok(within(root, &root.join(path))?)
}

/// The bytes of the icon written as `path`, and what they are. Blocking.
pub fn read(root: &Path, path: &str) -> Result<(IconFormat, Vec<u8>), IconProblem> {
    let bytes = read_file(&find(root, path)?)?;
    Ok((inspect(&bytes)?, bytes))
}

/// Whether the icon written as `path` can be one, and what it is. Blocking.
pub fn check(root: &Path, path: &str) -> Result<IconFormat, IconProblem> {
    read(root, path).map(|(format, _)| format)
}

/// The file at `path`, when it's no larger than an icon may be. Blocking.
pub fn read_file(path: &Path) -> Result<Vec<u8>, IconProblem> {
    let failed = |e| IconProblem::from(crate::changelog_files::unreadable(e));
    // Before it's opened: opening a pipe would wait for its writer.
    if !std::fs::metadata(path).map_err(failed)?.is_file() {
        return Err(IconProblem::Missing);
    }
    let file = std::fs::File::open(path).map_err(failed)?;
    let size = file.metadata().map_err(failed)?.len();
    if size > MAX_BYTES {
        return Err(IconProblem::TooLarge { size });
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(failed)?;
    match bytes.len() as u64 {
        size if size > MAX_BYTES => Err(IconProblem::TooLarge { size }),
        _ => Ok(bytes),
    }
}

/// `chosen` (absolute, or from the project's folder) as the setting writes
/// it: relative to `root`, with `/` between names. Refuses a file outside it.
pub fn relative(root: &Path, chosen: &Path) -> Result<String, IconProblem> {
    let real = within(root, &root.join(chosen))?;
    // As it was chosen, through a link in the project too; by its real path
    // only when it was chosen from outside through one.
    let (root, real_root) = (normalized(root), canonicalize(root).unwrap_or_else(|_| root.to_path_buf()));
    let chosen = normalized(&root.join(chosen));
    let inside = [&root, &real_root]
        .into_iter()
        .find_map(|root| chosen.strip_prefix(root).ok())
        .or_else(|| real.strip_prefix(&real_root).ok())
        .ok_or(IconProblem::Outside)?;
    let names: Vec<_> = inside
        .components()
        .filter(|part| !matches!(part, Component::CurDir))
        .map(|part| part.as_os_str().to_str().ok_or_else(|| IconProblem::Unreadable("its name isn\u{2019}t text".into())))
        .collect::<Result<_, _>>()?;
    let path = names.join("/");
    // `icon: none` means there's none.
    Ok(if path.eq_ignore_ascii_case(shelbi_core::icon::REMOVED) { format!("./{path}") } else { path })
}

/// What `bytes` are, when they can be an icon: the format by its first bytes,
/// and the picture's size by its header.
pub fn inspect(bytes: &[u8]) -> Result<IconFormat, IconProblem> {
    if bytes.starts_with(LFS_POINTER.as_bytes()) {
        return Err(IconProblem::LfsPointer);
    }
    let format = match ImageFormat::sniff(bytes) {
        Some(ImageFormat::Png) => IconFormat::Png,
        Some(ImageFormat::Jpeg) => IconFormat::Jpeg,
        Some(_) => return Err(IconProblem::NotAnImage),
        None if bytes.starts_with(&[0, 0, 1, 0]) => IconFormat::Ico,
        None if is_svg(bytes) => IconFormat::Svg,
        None => return Err(IconProblem::NotAnImage),
    };
    let damaged = || IconProblem::Damaged(format);
    let (width, height) = match format {
        IconFormat::Png => dimensions(ImageFormat::Png, bytes).filter(|_| png_is_whole(bytes)),
        IconFormat::Jpeg => dimensions(ImageFormat::Jpeg, bytes),
        IconFormat::Ico => return best_ico(bytes, u32::MAX).map(|_| format).ok_or_else(damaged),
        IconFormat::Svg => return Ok(format),
    }
    .filter(|(width, height)| *width > 0 && *height > 0)
    .ok_or_else(damaged)?;
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(IconProblem::TooManyPixels { width, height });
    }
    Ok(format)
}

/// Whether a PNG's chunks go all the way to its last one.
fn png_is_whole(bytes: &[u8]) -> bool {
    let mut at = 8;
    while let Some(head) = bytes.get(at..at + 8) {
        if &head[4..] == b"IEND" {
            return true;
        }
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(next) = at.checked_add(12).and_then(|at| at.checked_add(len)) else { return false };
        at = next;
    }
    false
}

/// Whether `bytes` are an SVG document: text whose first element is `<svg>`.
fn is_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        let after = |end: &str| rest.find(end).map(|at| rest[at + end.len()..].trim_start());
        let skipped = if rest.starts_with("<?") {
            after("?>")
        } else if rest.starts_with("<!--") {
            after("-->")
        } else if rest.starts_with("<!DOCTYPE") {
            // Its own subset, in brackets, may hold more `>`.
            match (rest.find('['), rest.find('>')) {
                (Some(open), Some(close)) if open < close => after("]").and_then(|r| r.strip_prefix('>')).map(str::trim_start),
                _ => after(">"),
            }
        } else {
            break;
        };
        match skipped {
            Some(after) => rest = after,
            None => return false,
        }
    }
    let Some(tag) = rest.strip_prefix('<') else { return false };
    let name = tag.split(|c: char| c.is_whitespace() || c == '>' || c == '/').next().unwrap_or_default();
    name.rsplit(':').next() == Some("svg")
}

/// One picture in an ICO file.
struct IcoEntry<'a> {
    /// Its row in the file's list, as it is.
    row: &'a [u8],
    data: &'a [u8],
    width: u32,
    height: u32,
    bits: u16,
}

/// The ICO file `bytes` with only the picture that suits a square of `side`
/// pixels: the smallest that covers it, or else the largest, the one with the
/// most colors of those. `None` when it holds no picture that may be read.
pub fn best_ico(bytes: &[u8], side: u32) -> Option<Vec<u8>> {
    let le16 = |b: &[u8], at: usize| Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?));
    let le32 = |b: &[u8], at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let count = usize::from(le16(bytes, 4)?);
    let entry = |ix: usize| {
        let row = bytes.get(6 + ix * 16..22 + ix * 16)?;
        let start = le32(row, 12)? as usize;
        let data = bytes.get(start..start.checked_add(le32(row, 8)? as usize)?)?;
        // The size in the picture itself: the list's is a byte, and some
        // files get it wrong.
        let (width, height) = match ImageFormat::sniff(data) {
            Some(ImageFormat::Png) => dimensions(ImageFormat::Png, data)?,
            // A bitmap with no file header, twice as tall for its mask.
            _ if le32(data, 0)? == 40 => (le32(data, 4)?, (le32(data, 8)? as i32).unsigned_abs() / 2),
            _ => return None,
        };
        let readable = (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height);
        readable.then(|| IcoEntry { row, data, width, height, bits: le16(row, 6).unwrap_or_default() })
    };
    let best = (0..count).filter_map(entry).max_by_key(|e| {
        let own = e.width.min(e.height);
        let covers = own >= side;
        // Of those that cover it the smallest, of the rest the largest.
        (covers, if covers { u32::MAX - own } else { own }, e.bits)
    })?;
    let mut one = vec![0, 0, 1, 0, 1, 0];
    one.extend(&best.row[..12]);
    // Its real size, 256 as 0: a decoder refuses a list that disagrees.
    (one[6], one[7]) = (best.width as u8, best.height as u8);
    one.extend(22u32.to_le_bytes());
    one.extend(best.data);
    Some(one)
}

/// The images in the project at `root` that Choose… lists for a project on
/// another machine, the likeliest icons first: those Git doesn't ignore, or in
/// a folder with no Git, those outside installed and built files. Blocking.
pub fn candidates(root: &Path) -> Vec<String> {
    let mut args: Vec<String> = ["ls-files", "-co", "--exclude-standard", "-z", "--"].map(String::from).into();
    args.extend(EXTENSIONS.iter().map(|e| format!(":(icase)*.{e}")));
    let git = HostGit { host: Host::Local, worktree: root.to_string_lossy().into_owned() };
    let mut found: Vec<String> = match git.git(&args, &[0]) {
        Ok(listed) => listed.split('\0').filter(|p| !p.is_empty()).map(String::from).collect(),
        Err(_) => shelbi_state::folder_listing::scan(root, &|_| false).files.into_keys().collect(),
    };
    found.retain(|path| {
        let extension = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
        extension.is_some_and(|e| EXTENSIONS.contains(&e.as_str()))
    });
    found.sort_by_cached_key(|path| (likelihood(path), path.matches('/').count(), path.clone()));
    // A file in a merge is listed once for each side.
    found.dedup();
    found.truncate(MAX_CANDIDATES);
    found
}

/// How likely the file at `path` is to be the project's icon: lower first.
fn likelihood(path: &str) -> usize {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let starts = ["favicon", "icon", "app-icon", "appicon", "apple-touch-icon", "logo"];
    match starts.iter().position(|s| name.starts_with(s)) {
        Some(at) => at,
        None if lower.contains(".appiconset/") || lower.contains("/icons/") => starts.len(),
        None => starts.len() + 1,
    }
}

// ---- following a project here ------------------------------------------------

/// What [`look`] read a project's icon from: its settings files and the icon's
/// own, each as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen(Vec<(PathBuf, Option<FileStamp>)>);

/// An icon's file, and which version of it.
pub type Version = (PathBuf, FileStamp);

/// A project's icon as its settings have it now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// `None` when there's no icon.
    pub light: Option<Result<Version, IconProblem>>,
    /// `None` when there's no dark one.
    pub dark: Option<Result<Version, IconProblem>>,
}

fn stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp { size: meta.len(), modified: meta.modified().ok() })
}

/// Look at the icon of `project`, on this machine: `None` while everything it
/// was read from is as `last` saw it, which costs a few file checks. Blocking.
pub fn look(project: &str, last: Option<&Seen>) -> Option<(Seen, Found)> {
    if last.is_some_and(|Seen(files)| files.iter().all(|(path, was)| stamp(path) == *was)) {
        return None;
    }
    let mut files = Vec::new();
    // Each is stamped before it's read, so a change in between is seen next
    // time.
    let mut note = |path: PathBuf| {
        let version = stamp(&path);
        files.push((path, version));
        version
    };
    if let Ok(projects) = shelbi_state::projects_dir() {
        note(projects.join(format!("{project}.yaml")));
        note(projects.join(project).join("local.yaml"));
    }
    let Ok(loaded) = shelbi_state::load_project(project) else {
        return Some((Seen(files), Found::default()));
    };
    let folder = folder(&loaded);
    if let Ok(folder) = &folder {
        let shared = folder.join(".shelbi/project.yaml");
        note(shared);
    }
    // Read again now that all its files are stamped.
    let loaded = shelbi_state::load_project(project).unwrap_or(loaded);
    let mut file = |path: &String| {
        let folder = folder.clone()?;
        let version = note(folder.join(path));
        let real = find(&folder, path)?;
        Ok((real, version.ok_or(IconProblem::Missing)?))
    };
    let icon = loaded.icon.as_ref().and_then(IconSetting::icon);
    let found = Found { light: icon.map(|i| file(&i.light)), dark: icon.and_then(|i| i.dark.as_ref()).map(&mut file) };
    Some((Seen(files), found))
}

// ---- a project on another machine -------------------------------------------

/// What Settings asks a remote project's machine about its icon, in the app's
/// own requests ([`crate::far`]). The icon itself comes as a file
/// ([`crate::far_files::FileRef::ProjectIcon`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconRequest {
    /// The images to choose from ([`candidates`]).
    Candidates,
    /// Whether the file at this path in the project can be the icon.
    Check { path: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconReply {
    Candidates(Vec<String>),
    /// The path as the setting writes it, or why the file can't be one.
    Checked(Result<String, IconProblem>),
}

/// Answer `request` for `project` on its own machine. Blocking.
pub fn answer(project: &str, request: IconRequest) -> IconReply {
    let root = shelbi_state::load_project(project)
        .map_err(|e| IconProblem::Unreadable(e.to_string()))
        .and_then(|project| folder(&project));
    match request {
        IconRequest::Candidates => IconReply::Candidates(root.map(|root| candidates(&root)).unwrap_or_default()),
        IconRequest::Check { path } => IconReply::Checked(root.and_then(|root| choose(&root, Path::new(&path)))),
    }
}

/// Ask `request` of the project `link` is to, wherever it is. Blocking.
pub fn ask(link: &ProjectLink, request: IconRequest) -> Result<IconReply, String> {
    if !link.is_remote() {
        return Ok(answer(&link.key().name, request));
    }
    match link.far_request(&Request::Icon(request)) {
        Ok(Reply::Icon(reply)) => Ok(reply),
        Ok(other) => Err(format!("the far daemon answered something else ({other:?})")),
        // From before projects had icons.
        Err(e) if e.contains("unknown variant") => {
            let host = crate::remote_window::bare_host(link.key().host().unwrap_or_default());
            Err(format!("Update Shelbi on {host} to choose an icon here."))
        }
        Err(e) => Err(e),
    }
}

/// `chosen` as the setting writes it, once it's a file that can be the icon.
/// Blocking.
pub fn choose(root: &Path, chosen: &Path) -> Result<String, IconProblem> {
    let path = relative(root, chosen)?;
    check(root, &path)?;
    Ok(path)
}

/// The file `project`'s settings name for the mode: `Ok(None)` when they name
/// none. A dark icon is only ever the one set as such.
pub fn setting_path(project: &str, dark: bool) -> Result<Option<(PathBuf, String)>, IconProblem> {
    let project = shelbi_state::load_project(project).map_err(|e| IconProblem::Unreadable(e.to_string()))?;
    let Some(ProjectIcon { light, dark: other }) = project.icon.as_ref().and_then(IconSetting::icon) else {
        return Ok(None);
    };
    let Some(path) = (if dark { other.as_ref() } else { Some(light) }) else { return Ok(None) };
    Ok(Some((folder(&project)?, path.clone())))
}

#[cfg(test)]
#[path = "project_icon_tests.rs"]
mod tests;
