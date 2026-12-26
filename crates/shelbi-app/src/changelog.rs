//! The Changelog page: the project's record of what has shipped, newest first.
//!
//! Both clients render the same [`ChangelogModel`]: the entries (read off the
//! UI thread by [`read_changelog`], each with its links resolved to a
//! [`LinkKind`] and a [`LinkTarget`]), a search query narrowing them, and
//! paging ([`PAGE_SIZE`] entries at a time, more on [`ChangelogModel::load_more`]).
//! A [`ChangelogWatch`] tells a client when to read again: it compares the
//! changelog directory's [`ChangelogStamp`], so an entry added by the
//! orchestrator or `shelbi changelog add` shows up on the client's next tick.
//!
//! An entry's files ([`ChangelogAttachment`]) resolve against the changelog
//! directory on this machine ([`ChangelogEntryView::dir`]), which never
//! crosses the wire: a remote window's entries have none, so its images and
//! files are copied from the project's machine as they're needed
//! ([`ImageSource::Far`], [`crate::far_files`]).
//!
//! The page draws a timeline down its left edge: a tick per entry, and a
//! marker per release (the project's `releases:` tag glob, read with the
//! entries by [`read_changelog`]) placed between the entries that came
//! before and after it ([`ChangelogModel::timeline`] over the shown pages,
//! [`ChangelogModel::strip`] over every match). The desktop draws it as a
//! strip of ticks pinned to the page's edge, a minimap of the whole list
//! that slides in step with the reader ([`strip_offset`], [`strip_progress`],
//! [`strip_end`]). Its ticks grow toward the pointer ([`strip_pull`]), a
//! click on one goes to its entry ([`strip_target`]), and the wheel over it
//! scrolls the strip itself ([`strip_scrolled`]). The desktop's list shows
//! the same slots as its rows ([`ChangelogModel::rows`]): each release a
//! version header between the entries around it, so a list item and a
//! strip slot share their index.
//!
//! Storage, the link syntax and search live in [`shelbi_state::changelog`];
//! this module is the view over them.

use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
pub use shelbi_state::changelog::Release;
use shelbi_state::changelog::{self, AttachmentKind, ChangelogStamp, Link};

use crate::changelog_files::{shown_name, within, Opening};
use crate::far_files::{local_name, FarFile, FileRef, FileRefusal};
use crate::source::ProjectKey;

/// How many entries a page shows, and how many more each
/// [`ChangelogModel::load_more`] adds.
pub const PAGE_SIZE: usize = 50;

/// What a link points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// A Shelbi issue.
    Issue,
    /// A pull request.
    Pr,
    /// Any other URL.
    Url,
}

/// Where following a link goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTarget {
    /// Open this Shelbi issue inside Shelbi.
    Issue(String),
    /// Open this URL in the browser.
    Url(String),
    /// Nowhere: a PR number with no known GitHub repository.
    Unresolved,
}

/// One resolved link, ready to draw.
///
/// On the wire it is the state layer's [`Link`] alone (`{"kind":"pr",…}`):
/// the kind, label and target are derived from it, so decoding rebuilds them
/// with [`ChangelogLink::new`] rather than trusting a second copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Link", into = "Link")]
pub struct ChangelogLink {
    pub kind: LinkKind,
    /// How it reads: the issue id, `#1942`, or the URL without its scheme.
    pub label: String,
    pub target: LinkTarget,
    /// The link as the state layer has it, for search.
    link: Link,
}

impl From<Link> for ChangelogLink {
    fn from(link: Link) -> Self {
        ChangelogLink::new(link)
    }
}

impl From<ChangelogLink> for Link {
    fn from(link: ChangelogLink) -> Self {
        link.link
    }
}

impl ChangelogLink {
    fn new(link: Link) -> Self {
        let (kind, label, target) = match &link {
            Link::Issue { id } => (LinkKind::Issue, id.clone(), LinkTarget::Issue(id.clone())),
            Link::Pr { number, url } => (
                LinkKind::Pr,
                match (number, url) {
                    (None, Some(url)) => display_url(url),
                    _ => link.label(),
                },
                url.clone().map_or(LinkTarget::Unresolved, LinkTarget::Url),
            ),
            Link::Url { url } => (
                LinkKind::Url,
                display_url(url),
                LinkTarget::Url(url.clone()),
            ),
        };
        ChangelogLink {
            kind,
            label,
            target,
            link,
        }
    }
}

/// A URL as a label: no scheme, no `www.`, no trailing slash.
fn display_url(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    rest.trim_end_matches('/').to_string()
}

/// One file on an entry, as a client lists or draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SentAttachment")]
pub struct ChangelogAttachment {
    /// The file's own name, as text ([`shown_name`]): never what the entry
    /// calls it. On another machine, the name its copy will have here.
    pub name: String,
    pub kind: AttachmentKind,
    /// Bytes.
    pub size: u64,
    /// Relative to the changelog directory: `assets/<entry-id>/<name>`.
    pub path: String,
    /// Whether it belongs in the entry's Attachments list: every file, and an
    /// image or a video the description doesn't show.
    pub listed: bool,
}

/// A [`ChangelogAttachment`] from another machine. Its name is read from its
/// path, which is what its copy is asked for and saved by.
#[derive(Deserialize)]
struct SentAttachment {
    kind: AttachmentKind,
    size: u64,
    path: String,
    listed: bool,
}

impl From<SentAttachment> for ChangelogAttachment {
    fn from(sent: SentAttachment) -> Self {
        let SentAttachment { kind, size, path, listed } = sent;
        ChangelogAttachment { name: local_name(&path), kind, size, path, listed }
    }
}

impl ChangelogAttachment {
    /// `12 KB`, `4.1 MB`.
    pub fn size_label(&self) -> String {
        changelog::format_size(self.size)
    }
}

/// Where an image in a description comes from, for a client to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    /// A file on this machine.
    File(PathBuf),
    /// A web image.
    Web(String),
    /// A local path whose file isn't there: draw the alt text, "image
    /// missing".
    Missing(PathBuf),
    /// A file on the project's own machine, which is copied here to be drawn
    /// ([`crate::far_files`]).
    Far(FarFile),
    /// A file outside the changelog's folder, which isn't read.
    Outside,
    /// It can't be read from here: draw the alt text.
    Unavailable,
}

/// One entry as a client draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangelogEntryView {
    /// The entry id (`shelbi changelog show <id>`).
    pub id: String,
    pub title: String,
    pub date: DateTime<FixedOffset>,
    /// `orchestrator`, `user`, or an agent's name.
    pub author: String,
    /// The description, in markdown.
    pub description: String,
    /// Every link: the frontmatter's, then the description's.
    pub links: Vec<ChangelogLink>,
    /// The links the description doesn't already show, for a client that
    /// renders the description and lists the rest beneath it.
    pub extra_links: Vec<ChangelogLink>,
    /// The entry's files, from its frontmatter.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ChangelogAttachment>,
    /// The changelog directory on this machine, that attachment paths and the
    /// description's relative image paths resolve against. Never sent over
    /// the wire, so `None` in a remote window, where the far directory can't
    /// be read.
    #[serde(skip)]
    pub dir: Option<PathBuf>,
}

/// Whether an image reference's destination is a video, which a client plays,
/// or opens in the system's player, instead of drawing.
pub fn is_video(url: &str) -> bool {
    changelog::has_video_extension(url.trim())
}

/// The file name in an image reference's destination: what a video's card is
/// labeled with.
pub fn file_name(url: &str) -> String {
    let path = url.trim().split(['?', '#']).next().unwrap_or_default();
    percent_decode(path.rsplit('/').next().unwrap_or(path))
}

/// Where one entry's images and videos come from: the changelog's folder here,
/// or its project's machine ([`ImageSource::Far`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryImages {
    pub dir: Option<PathBuf>,
    pub entry: String,
    pub project: ProjectKey,
    /// Each file the entry records, by path, and its size.
    pub sizes: Vec<(String, u64)>,
}

impl EntryImages {
    /// The image at `url`, as the entry's Markdown has it.
    pub fn source(&self, url: &str) -> ImageSource {
        match changelog_image(self.dir.as_deref(), url) {
            ImageSource::Unavailable if !self.project.is_local() => ImageSource::Far(FarFile {
                project: self.project.clone(),
                // A video has an attachment's limit, not an image's, and is
                // copied like one: when it's clicked.
                file: if is_video(url) {
                    FileRef::ChangelogAttachment { entry: self.entry.clone(), path: percent_decode(url.trim()) }
                } else {
                    FileRef::ChangelogImage { entry: self.entry.clone(), url: url.trim().to_string() }
                },
            }),
            source => source,
        }
    }

    /// What the file at `url` is called, as a video's card shows it: its own
    /// name, links followed. Reads the disk.
    pub fn name(&self, url: &str) -> String {
        match self.source(url) {
            ImageSource::File(path) => real_name(&path),
            ImageSource::Far(far) => far.file.name(),
            _ => shown_name(&file_name(url)),
        }
    }

    /// How large the file at `url` is, in bytes: what the entry recorded, or
    /// the file here. Reads the disk.
    pub fn size(&self, url: &str) -> Option<u64> {
        let path = percent_decode(url.trim());
        self.sizes.iter().find(|(p, _)| *p == path).map(|(_, size)| *size).or_else(|| match self.source(url) {
            ImageSource::File(path) => std::fs::metadata(path).ok().map(|m| m.len()),
            _ => None,
        })
    }
}

impl ChangelogEntryView {
    /// The view of one stored entry, its PR numbers resolved against `repo`
    /// (`owner/name`). [`read_changelog`] builds every entry with this; a
    /// client's tests build fixtures with it.
    pub fn new(entry: changelog::ChangelogEntry, repo: Option<&str>) -> Self {
        let listed: Vec<String> = entry
            .listed_attachments()
            .iter()
            .map(|a| a.path.clone())
            .collect();
        let dir = entry.dir().to_path_buf();
        let attachments = entry
            .attachments
            .iter()
            .map(|a| ChangelogAttachment {
                name: real_name(&within(&dir, &dir.join(&a.path)).unwrap_or_else(|_| PathBuf::from(&a.path))),
                kind: a.kind,
                size: a.size,
                path: a.path.clone(),
                listed: listed.contains(&a.path),
            })
            .collect();
        ChangelogEntryView {
            attachments,
            dir: Some(dir),
            links: entry
                .links(repo)
                .into_iter()
                .map(ChangelogLink::new)
                .collect(),
            extra_links: entry
                .extra_links(repo)
                .into_iter()
                .map(ChangelogLink::new)
                .collect(),
            id: entry.id,
            title: entry.title,
            date: entry.date,
            author: entry.author,
            description: entry.body,
        }
    }

    /// The day it shipped, spelled out like the docs changelog: `October 28, 2026`.
    pub fn date_label(&self) -> String {
        self.date.format("%B %-d, %Y").to_string()
    }

    /// The time it shipped, in the offset it was written in: `14:30`.
    pub fn time_label(&self) -> String {
        self.date.format("%H:%M").to_string()
    }

    /// The description for a client that draws every link as a chip under
    /// it: without a trailing list of bare links (each item one `issue:<id>`,
    /// `#<n>` or URL), which the chips show. The shipped template no longer
    /// writes one, but entries from the old default and templates that keep
    /// `{{links}}` still end with it. Any other description is the whole of
    /// it.
    pub fn prose(&self) -> &str {
        let text = self.description.trim_end();
        let mut cut = text.len();
        let mut items = 0;
        for line in text.lines().rev() {
            let Some(item) = line.trim().strip_prefix("- ") else {
                break;
            };
            if !is_bare_link(item.trim()) {
                return text;
            }
            items += 1;
            cut -= line.len();
            // The newline before it, if any.
            cut = text[..cut].strip_suffix('\n').map_or(cut, str::len);
            cut = text[..cut].strip_suffix('\r').map_or(cut, str::len);
        }
        if items == 0 {
            return text;
        }
        // The template sets the list apart with a blank line; a list right
        // under a line of prose is the prose's own.
        // (`rest` then ends with that blank line's newline).
        let rest = &text[..cut];
        if rest.is_empty() || rest.ends_with('\n') {
            rest.trim_end()
        } else {
            text
        }
    }

    /// The attachments for the entry's Attachments list
    /// ([`ChangelogAttachment::listed`]), in the order they were attached.
    pub fn listed_attachments(&self) -> impl Iterator<Item = &ChangelogAttachment> {
        self.attachments.iter().filter(|a| a.listed)
    }

    /// What a click on `attachment` does on this machine, or why it does
    /// nothing. `None` where the changelog can't be read from here (a remote
    /// window, which copies it: [`Self::far_attachment`]). Reads the disk.
    pub fn open_attachment(&self, attachment: &ChangelogAttachment) -> Option<Result<Opening, String>> {
        Some(Opening::in_changelog(self.dir.as_ref()?, &attachment.path))
    }

    /// Where the description's image `url` (a Markdown image's destination)
    /// comes from: a web URL as itself; a path relative to the changelog
    /// directory (`assets/<entry-id>/shot.png`, what `--image` writes), an
    /// absolute path or a `file://` URL as a file here when it exists and is
    /// in the changelog's folder.
    pub fn image_source(&self, url: &str) -> ImageSource {
        changelog_image(self.dir.as_deref(), url)
    }

    /// Where the images in its description come from, in a window on
    /// `project`.
    pub fn images(&self, project: &ProjectKey) -> EntryImages {
        EntryImages {
            dir: self.dir.clone(),
            entry: self.id.clone(),
            project: project.clone(),
            sizes: self.attachments.iter().map(|a| (a.path.clone(), a.size)).collect(),
        }
    }

    /// `attachment` on `project`'s machine, for a window here to copy.
    pub fn far_attachment(&self, project: &ProjectKey, attachment: &ChangelogAttachment) -> FarFile {
        FarFile {
            project: project.clone(),
            file: FileRef::ChangelogAttachment { entry: self.id.clone(), path: attachment.path.clone() },
        }
    }

    /// Whether the entry's title, description, or link targets hold every
    /// word of `query` (case-insensitive): the Changelog page's search, and
    /// the palette's over the same entries.
    pub fn matches(&self, query: &str) -> bool {
        let links: Vec<Link> = self.links.iter().map(|l| l.link.clone()).collect();
        changelog::matches_query(&self.title, &self.description, &links, query)
    }
}

/// One read of a project's changelog. Serializable for the remote window's
/// query service (`crate::wire` pins the JSON shape).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangelogData {
    pub project: String,
    /// Newest first.
    pub entries: Vec<ChangelogEntryView>,
    /// Entry files that couldn't be read and were left out.
    pub skipped: usize,
    /// Why the changelog couldn't be read at all, if it couldn't.
    pub error: Option<String>,
    /// The directory's stamp when it was read.
    pub stamp: ChangelogStamp,
    /// The project's releases (the git tags its `releases:` glob matches),
    /// newest first. Empty for a project with no `releases:` block.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub releases: Vec<Release>,
    /// Why the releases couldn't be read: a malformed `releases:` block, or
    /// a repository git couldn't list. The entries still show.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub releases_error: Option<String>,
    /// The project has no changelog yet: no `changelog:` block and no
    /// entries in its state folder. The page shows its set-up screen
    /// ([`crate::changelog_storage`]) in place of the entries.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub not_set_up: bool,
}

/// Read `project`'s changelog with its links resolved. Touches disk (the
/// entries, the project config, the repository's git config), so a client
/// runs it off its UI thread, e.g. on a [`crate::refresh::spawn_worker`].
pub fn read_changelog(project: &str) -> ChangelogData {
    // Stamp first: an entry landing mid-read then shows as a change next tick.
    let stamp = changelog::changelog_stamp(project);
    let config = shelbi_state::load_project(project).ok();
    let repo = config.as_ref().and_then(changelog::project_github_repo_of);
    // The tags are cached per repository, so a re-read with no new tag runs
    // no git.
    let releases = config
        .as_ref()
        .map(changelog::read_releases_of)
        .unwrap_or_default();
    let block = config.as_ref().and_then(|c| c.changelog.as_ref());
    let not_set_up = changelog::storage_for(project, block).is_ok_and(|s| !s.is_set_up());
    if not_set_up {
        return ChangelogData {
            project: project.to_string(),
            stamp,
            not_set_up,
            ..ChangelogData::default()
        };
    }
    match changelog::read_entries(project) {
        Ok(read) => ChangelogData {
            project: project.to_string(),
            skipped: read.skipped.len(),
            entries: read
                .entries
                .into_iter()
                .map(|e| ChangelogEntryView::new(e, repo.as_deref()))
                .collect(),
            error: None,
            stamp,
            releases: releases.releases,
            releases_error: releases.error,
            not_set_up: false,
        },
        Err(e) => ChangelogData {
            project: project.to_string(),
            error: Some(e.to_string()),
            stamp,
            ..ChangelogData::default()
        },
    }
}

/// The day a release was tagged, short: `Nov 19`.
pub fn release_day(release: &Release) -> String {
    release.date.format("%b %-d").to_string()
}

/// The day a release was tagged, spelled out as an entry's date line is
/// ([`ChangelogEntryView::date_label`]), as its version header writes it
/// beside the tag: `November 19, 2026`.
pub fn release_date(release: &Release) -> String {
    release.date.format("%B %-d, %Y").to_string()
}

/// What a version header's tag says on hover: the day spelled out with its
/// year, after the git tag when the label reads otherwise
/// (`v1.0.0 · November 19, 2026` under `Shelbi 1.0.0`).
pub fn release_tooltip(release: &Release) -> String {
    let day = release_date(release);
    if release.tag == release.label {
        day
    } else {
        format!("{} \u{b7} {day}", release.tag)
    }
}

/// Where each release goes among entries dated `entries` (newest first):
/// for each entry, the range of `releases` (newest first) drawn above it.
/// A release sits above the newest entry no newer than it, so every entry
/// made after a release sits above the release's marker (an entry made at
/// the release's very moment sits under it). A release older than every
/// entry has no place and is left out: the timeline doesn't run on past its
/// last entry.
pub fn place_releases(
    entries: &[DateTime<FixedOffset>],
    releases: &[DateTime<FixedOffset>],
) -> Vec<std::ops::Range<usize>> {
    let mut next = 0;
    entries
        .iter()
        .map(|date| {
            let start = next;
            while next < releases.len() && releases[next] >= *date {
                next += 1;
            }
            start..next
        })
        .collect()
}

/// One slot on the timeline strip, newest first: a tick per matching entry,
/// and one per release between the entries before and after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripSlot<'a> {
    /// The entry at position `ix` among the matches: its item in the list
    /// once its page is shown.
    Entry { ix: usize, entry: &'a ChangelogEntryView },
    Release(&'a Release),
}

impl StripSlot<'_> {
    /// What the strip's label says for the slot while the pointer is
    /// nearest it: the entry's title over its day (`Dec 6`). A release has
    /// none: its name is printed beside its tick already, so no label
    /// shows while it is the nearest.
    pub fn caption(&self) -> Option<StripCaption> {
        match self {
            StripSlot::Entry { entry, .. } => Some(StripCaption {
                title: entry.title.clone(),
                date: entry.date.format("%b %-d").to_string(),
            }),
            StripSlot::Release(_) => None,
        }
    }
}

/// An entry slot's label ([`StripSlot::caption`]): its title, and its day
/// on a muted line under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripCaption {
    pub title: String,
    pub date: String,
}

/// The slot of the entry at position `current` among the matches (the one
/// at the top of the view), if it has one.
pub fn strip_current(slots: &[StripSlot<'_>], current: usize) -> Option<usize> {
    slots
        .iter()
        .position(|s| matches!(s, StripSlot::Entry { ix, .. } if *ix == current))
}

/// The slot of the first entry at or after slot `k`: the entry a release's
/// slot heads (a header row is never the current entry), or `k`'s own.
pub fn entry_slot(slots: &[StripSlot<'_>], k: usize) -> Option<usize> {
    let from = slots.get(k..)?;
    from.iter()
        .position(|s| matches!(s, StripSlot::Entry { .. }))
        .map(|p| k + p)
}

/// Where each entry's run of slots starts, by entry: the first of the
/// releases right above it, else its own slot. The list's next and
/// previous entry keys step between these, so an entry under a version
/// header comes into view with its header over it.
pub fn entry_starts(slots: &[StripSlot<'_>]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut run = None;
    for (k, slot) in slots.iter().enumerate() {
        match slot {
            StripSlot::Release(_) => {
                run.get_or_insert(k);
            }
            StripSlot::Entry { .. } => starts.push(run.take().unwrap_or(k)),
        }
    }
    starts
}

/// How far the strip slides up: none while its `length` fits in its
/// `room`, else the overflow times the reader's `progress` (0 to 1,
/// [`strip_progress`]), so its last slot reaches the room's bottom when the
/// progress does 1.
pub fn strip_offset(length: f32, room: f32, progress: f32) -> f32 {
    (length - room).max(0.0) * progress.clamp(0.0, 1.0)
}

/// How far the pointer's pull on the strip's ticks reaches: a tick this far
/// from it, or farther, is at rest.
pub const STRIP_REACH: f32 = 100.0;

/// How much a tick `distance` from the pointer grows toward it, from 1 (the
/// pointer on the tick's end) down to 0 at [`STRIP_REACH`] and past it:
/// `cos²(π/2 · d / reach)`, which leaves the nearest ticks nearly full and
/// eases out to nothing, with no kink at either end.
pub fn strip_pull(distance: f32) -> f32 {
    // A NaN distance pulls nothing, as a far one.
    if distance.is_nan() || distance >= STRIP_REACH {
        return 0.0;
    }
    let c = (std::f32::consts::FRAC_PI_2 * distance.max(0.0) / STRIP_REACH).cos();
    c * c
}

/// The entry a click on slot `k` goes to, by its position among the
/// matches: an entry's own, or for a release the first entry under it (the
/// newest made before it).
pub fn strip_target(slots: &[StripSlot<'_>], k: usize) -> Option<usize> {
    slots.get(k..)?.iter().find_map(|s| match s {
        StripSlot::Entry { ix, .. } => Some(*ix),
        StripSlot::Release(_) => None,
    })
}

/// The strip's offset after the wheel moves it by `delta` (positive toward
/// its end) from `offset`: kept between its start (0) and where its last
/// slot reaches the bottom of the `room` (none when its `length` fits).
pub fn strip_scrolled(offset: f32, delta: f32, length: f32, room: f32) -> f32 {
    (offset + delta).clamp(0.0, (length - room).max(0.0))
}

/// Whether a pointer at `at` is within [`STRIP_REACH`] of the strip's
/// ticks: their line at `x`, from `span.0` down to `span.1` (heights from
/// the body's top). Over the column or off it among the entries alike.
pub fn within_reach(at: (f32, f32), x: f32, span: (f32, f32)) -> bool {
    let (px, y) = at;
    let (top, bottom) = span;
    let dy = if y < top { top - y } else { (y - bottom).max(0.0) };
    (px - x).hypot(dy) < STRIP_REACH
}

/// The slot whose tick is nearest a point `at` points down the strip from
/// its first tick (negative: above it), on a `pitch`, among `count` slots:
/// the first above them, the last below. `None` with no slots.
pub fn nearest_slot(at: f32, pitch: f32, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let k = if at.is_nan() || pitch <= 0.0 { 0.0 } else { (at / pitch).round() };
    Some(k.clamp(0.0, (count - 1) as f32) as usize)
}

/// The slot nearest the pointer at height `y` (from the body's top), with
/// the ticks spanning `span` down the body (the first at its top) and the
/// strip scrolled `offset`, `pitch` apart among `count` slots: past the
/// ends, the end's. `None` with no slots.
pub fn slot_at(y: f32, span: (f32, f32), offset: f32, pitch: f32, count: usize) -> Option<usize> {
    let (top, bottom) = span;
    let y = y.clamp(top, bottom.max(top));
    nearest_slot(y - (top + 0.5) + offset, pitch, count)
}

/// The height the label closes on: the pointer's (`at`, where it names a
/// slot: [`StripMotion::named`]) while the slot nearest it ([`slot_at`])
/// is `labelled` (an entry). `None`, so no label, while it is a release:
/// its name is printed beside its tick already.
pub fn label_target(
    at: Option<f32>,
    span: (f32, f32),
    offset: f32,
    pitch: f32,
    count: usize,
    labelled: impl Fn(usize) -> bool,
) -> Option<f32> {
    at.filter(|&y| slot_at(y, span, offset, pitch, count).is_some_and(labelled))
}

/// Where a `height` tall label's top goes for its middle to be at `middle`,
/// with all of it between `low` and `high` (its top at `low` when it's
/// taller than that).
pub fn label_top(middle: f32, height: f32, low: f32, high: f32) -> f32 {
    (middle - height / 2.0).min(high - height).max(low)
}

/// Whether the strip keeps its own offset once the pointer moves, rather
/// than following the reader: a hold starts only over the strip's column
/// (`over`), or anywhere `within` reach of it while the strip is still
/// `returning` from one, and once `held` it lasts while the pointer stays
/// `within` reach of the column (each client says how far that is: the
/// desktop 200pt, the TUI 20 columns). Being near the column while the strip
/// follows the reader never starts one.
pub fn strip_holds(held: bool, over: bool, within: bool, returning: bool) -> bool {
    if held {
        within
    } else {
        over || (within && returning)
    }
}

/// The reader's progress through the list: 0 at its top, 1 from the moment
/// the last entry's top comes into view at the bottom. Both are positions
/// of the view's top in items (an item's index plus the fraction of it
/// scrolled past): `top` where it is, `end` where it is at that moment
/// ([`strip_end`]). A last entry already in view at the top (`end` 0) is
/// reached as soon as the view moves.
pub fn strip_progress(top: f32, end: f32) -> f32 {
    if end <= 0.0 {
        return if top > 0.0 { 1.0 } else { 0.0 };
    }
    (top / end).clamp(0.0, 1.0)
}

/// Where the view's top is, in items, when the top of the last of `count`
/// entries reaches the bottom of a `viewport` tall view: `viewport` above
/// that entry's top, walking up through the entries' heights (`height(ix)`,
/// measured where known, else an estimate). 0 when the entries above the
/// last one are shorter than the view altogether.
pub fn strip_end(count: usize, viewport: f32, height: impl Fn(usize) -> f32) -> f32 {
    let mut room = viewport.max(0.0);
    for ix in (0..count.saturating_sub(1)).rev() {
        let h = height(ix).max(0.0);
        if h >= room {
            // `room` stays above 0 until here, so `h` is too.
            return ix as f32 + (h - room) / h.max(f32::EPSILON);
        }
        room -= h;
    }
    0.0
}

/// The Changelog page's state: the entries last read, the search query, and
/// how many matches are shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogModel {
    /// `None` until the first read lands (a client shows "Loading…").
    data: Option<ChangelogData>,
    query: String,
    /// Indices into the entries that match the query, newest first.
    matches: Vec<usize>,
    /// How many of the matches are shown.
    shown: usize,
}

impl Default for ChangelogModel {
    fn default() -> Self {
        ChangelogModel {
            data: None,
            query: String::new(),
            matches: Vec::new(),
            shown: PAGE_SIZE,
        }
    }
}

impl ChangelogModel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take a fresh read. The query and how far the user has paged survive,
    /// so a refresh while reading doesn't jump back to the first page.
    pub fn set_data(&mut self, data: ChangelogData) {
        self.data = Some(data);
        self.rematch();
    }

    /// The last read, or `None` before the first.
    pub fn data(&self) -> Option<&ChangelogData> {
        self.data.as_ref()
    }

    /// Whether the first read hasn't landed yet.
    pub fn is_loading(&self) -> bool {
        self.data.is_none()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Search: show only entries whose title, description, or link targets
    /// hold every word of `query` (case-insensitive). Back to the first page.
    pub fn set_query(&mut self, query: impl Into<String>) {
        let query = query.into();
        if query == self.query {
            return;
        }
        self.query = query;
        self.shown = PAGE_SIZE;
        self.rematch();
    }

    fn rematch(&mut self) {
        let entries = self.data.as_ref().map_or(&[][..], |d| &d.entries[..]);
        self.matches = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.matches(&self.query))
            .map(|(i, _)| i)
            .collect();
    }

    /// The entries on the shown pages, newest first.
    pub fn visible(&self) -> impl Iterator<Item = &ChangelogEntryView> {
        let entries = self.data.as_ref().map_or(&[][..], |d| &d.entries[..]);
        self.matches
            .iter()
            .take(self.shown)
            .filter_map(move |&i| entries.get(i))
    }

    /// How many entries match the query (all of them, with no query).
    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    /// How many entries there are in all.
    pub fn total(&self) -> usize {
        self.data.as_ref().map_or(0, |d| d.entries.len())
    }

    /// Whether more matches are past the shown pages.
    pub fn has_more(&self) -> bool {
        self.matches.len() > self.shown
    }

    /// Show the next page. A client calls this when the user scrolls near the
    /// end (or picks "Show more").
    pub fn load_more(&mut self) {
        if self.has_more() {
            self.shown += PAGE_SIZE;
        }
    }

    /// The entry with `id`, if it's in the last read.
    pub fn entry(&self, id: &str) -> Option<&ChangelogEntryView> {
        self.data.as_ref()?.entries.iter().find(|e| e.id == id)
    }

    /// The timeline strip: every match, not only the shown pages, newest
    /// first, with each release in its place between them
    /// ([`place_releases`]).
    pub fn strip(&self) -> Vec<StripSlot<'_>> {
        let Some(data) = &self.data else {
            return Vec::new();
        };
        let entries: Vec<&ChangelogEntryView> = self.matches.iter().filter_map(|&i| data.entries.get(i)).collect();
        let dates: Vec<DateTime<FixedOffset>> = entries.iter().map(|e| e.date).collect();
        let release_dates: Vec<DateTime<FixedOffset>> = data.releases.iter().map(|r| r.date).collect();
        let mut slots = Vec::with_capacity(entries.len() + data.releases.len());
        for (ix, (range, entry)) in place_releases(&dates, &release_dates).into_iter().zip(entries).enumerate() {
            slots.extend(data.releases[range].iter().map(StripSlot::Release));
            slots.push(StripSlot::Entry { ix, entry });
        }
        slots
    }

    /// The list's rows, newest first: the strip's slots ([`Self::strip`])
    /// down to the last shown entry, so row `k` is slot `k`. Each release
    /// is a version header between the shown entries around it (several in
    /// one gap stack, one newer than every entry heads the list); those
    /// older than the last shown entry wait for the page that reaches them,
    /// and one older than every entry has no row, as it has no slot.
    pub fn rows(&self) -> Vec<StripSlot<'_>> {
        let shown = self.shown.min(self.matches.len());
        let mut slots = self.strip();
        let end = slots
            .iter()
            .position(|s| matches!(s, StripSlot::Entry { ix, .. } if *ix + 1 == shown))
            .map_or(0, |k| k + 1);
        slots.truncate(end);
        slots
    }

    /// Why the releases couldn't be read, if they couldn't (the page says
    /// so over its entries).
    pub fn releases_error(&self) -> Option<&str> {
        self.data.as_ref()?.releases_error.as_deref()
    }
}

/// The name of the file at `path`, as text, once links are followed.
fn real_name(path: &Path) -> String {
    let real = path.canonicalize();
    let real = real.as_deref().unwrap_or(path);
    let name = real.file_name().unwrap_or(real.as_os_str());
    shown_name(&name.to_string_lossy())
}

/// [`resolve_image`] in the changelog's folder `dir`, and nowhere else.
fn changelog_image(dir: Option<&Path>, url: &str) -> ImageSource {
    let source = resolve_image(dir, url);
    match (dir, &source) {
        (Some(dir), ImageSource::File(path) | ImageSource::Missing(path))
            if within(dir, path) == Err(FileRefusal::Outside) =>
        {
            ImageSource::Outside
        }
        _ => source,
    }
}

/// Where the image `url` of a document comes from, its relative paths in
/// `dir` (`None` where that can't be read from here). A changelog's go
/// through [`ChangelogEntryView::image_source`], which keeps to its folder.
pub fn resolve_image(dir: Option<&Path>, url: &str) -> ImageSource {
    let url = url.trim();
    if url.starts_with("https://") || url.starts_with("http://") {
        return ImageSource::Web(url.to_string());
    }
    let Some(dir) = dir else {
        return ImageSource::Unavailable;
    };
    let raw = url.strip_prefix("file://").unwrap_or(url);
    let decoded = percent_decode(raw);
    let path = Path::new(&decoded);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        dir.join(path)
    };
    if path.is_file() {
        ImageSource::File(path)
    } else {
        ImageSource::Missing(path)
    }
}

/// `%20`-style escapes decoded (a Markdown image path with a space in it).
/// Anything that doesn't decode to UTF-8 is kept as written.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// `markdown` with every image (`![alt](url)`, outside code) as a text
/// placeholder, `[image: alt]` or `[video: alt]` ([`image_placeholder`]): how a
/// client that can't draw images (the TUI) shows where one sits.
pub fn image_placeholders(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut in_fence = false;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence || !line.contains("![") {
            out.push_str(line);
            continue;
        }
        // Outside code spans: the even pieces between backticks.
        for (i, piece) in line.split('`').enumerate() {
            if i > 0 {
                out.push('`');
            }
            if i % 2 == 1 {
                out.push_str(piece);
            } else {
                replace_images(piece, &mut out);
            }
        }
    }
    out
}

/// The images of `text` when it holds nothing else (whitespace aside), as
/// `(alt, url)` in order: a Markdown line (or paragraph) that's only images,
/// which a client that draws images inline (the TUI, on a kitty-graphics
/// terminal) shows as figures. The alt text reads as [`image_placeholders`]
/// shows it, escaped brackets plain. `None` for anything else, and for no
/// images at all.
pub fn image_line(text: &str) -> Option<Vec<(String, String)>> {
    let mut images = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let (alt, url, len) = parse_image(rest)?;
        images.push((alt.replace("\\[", "[").replace("\\]", "]"), url.to_string()));
        rest = rest[len..].trim_start();
    }
    (!images.is_empty()).then_some(images)
}

/// What an image's placeholder names it by: its alt text (escaped brackets
/// plain), or its file name when the alt text is empty.
pub fn image_label(alt: &str, url: &str) -> String {
    let label = if alt.trim().is_empty() {
        url.rsplit('/').next().unwrap_or(url).to_string()
    } else {
        alt.replace("\\[", "[").replace("\\]", "]")
    };
    label.trim().to_string()
}

/// What stands for an image, or a video, where it can't be drawn:
/// `[image: alt]`, `[video: alt]` ([`image_label`]).
pub fn image_placeholder(alt: &str, url: &str) -> String {
    let what = if is_video(url) { "video" } else { "image" };
    format!("[{what}: {}]", image_label(alt, url))
}

fn replace_images(text: &str, out: &mut String) {
    let mut rest = text;
    while let Some(start) = rest.find("![") {
        let Some((alt, url, len)) = parse_image(&rest[start..]) else {
            out.push_str(&rest[..start + 2]);
            rest = &rest[start + 2..];
            continue;
        };
        out.push_str(&rest[..start]);
        out.push_str(&image_placeholder(alt, url));
        rest = &rest[start + len..];
    }
    out.push_str(rest);
}

/// `![alt](url "title")` at the start of `s`: the alt, the url, and the
/// bytes it takes.
fn parse_image(s: &str) -> Option<(&str, &str, usize)> {
    let body = s.strip_prefix("![")?;
    let bytes = body.as_bytes();
    let mut i = 0;
    let mut depth = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' if depth == 0 => break,
            b']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    let alt = body.get(..i)?;
    let after = body.get(i + 1..)?.strip_prefix('(')?;
    let close = after.find(')')?;
    let dest = after[..close].trim();
    let url = match dest.strip_prefix('<') {
        Some(d) => d.split('>').next().unwrap_or(d),
        None => dest.split_whitespace().next().unwrap_or(""),
    };
    Some((alt, url, 2 + i + 1 + 1 + close + 1))
}

/// Whether `item` is one link and nothing else: `issue:<id>`, `#<n>`, or an
/// http(s) URL.
fn is_bare_link(item: &str) -> bool {
    if item.is_empty() || item.contains(char::is_whitespace) {
        return false;
    }
    let issue = item.strip_prefix("issue:").is_some_and(|id| !id.is_empty());
    let pr = item
        .strip_prefix('#')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    issue || pr || item.starts_with("https://") || item.starts_with("http://")
}

/// Where `query`'s words appear in `text`, for a client to highlight: the
/// byte ranges of every case-insensitive occurrence of each whitespace-
/// separated word (as [`ChangelogModel::set_query`] matches them), in order,
/// overlapping ones merged. Empty for an empty query.
pub fn match_ranges(text: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    // Lowercase `text`, remembering where each lowered byte came from:
    // lowercasing can change a character's length.
    let mut lower = String::with_capacity(text.len());
    let mut origin: Vec<usize> = Vec::with_capacity(text.len() + 1);
    for (at, c) in text.char_indices() {
        for l in c.to_lowercase() {
            let start = lower.len();
            lower.push(l);
            origin.extend(std::iter::repeat_n(at, lower.len() - start));
        }
    }
    origin.push(text.len());
    // A lowered byte's original character's end, for a match ending there.
    let end_of = |ix: usize| -> usize {
        let at = origin[ix - 1];
        at + text[at..].chars().next().map_or(0, char::len_utf8)
    };
    let mut ranges: Vec<std::ops::Range<usize>> = terms
        .iter()
        .filter(|t| !t.is_empty())
        .flat_map(|t| {
            lower
                .match_indices(t.as_str())
                .map(|(ix, m)| origin[ix]..end_of(ix + m.len()))
                .collect::<Vec<_>>()
        })
        .collect();
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<std::ops::Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// Tells a client when the changelog has changed on disk. Poll
/// [`ChangelogWatch::changed`] on the client's tick (it only lists one
/// directory) and re-read when it says so.
#[derive(Debug, Clone)]
pub struct ChangelogWatch {
    project: String,
    stamp: Option<ChangelogStamp>,
}

impl ChangelogWatch {
    /// A watch on `project`. Its first [`changed`](Self::changed) is `true`,
    /// so the first poll triggers the first read.
    pub fn new(project: impl Into<String>) -> Self {
        ChangelogWatch {
            project: project.into(),
            stamp: None,
        }
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    /// Whether the changelog differs from the last time this returned `true`.
    pub fn changed(&mut self) -> bool {
        self.observe(changelog::changelog_stamp(&self.project))
    }

    /// Record `stamp`, returning whether it differs from the last one.
    pub fn observe(&mut self, stamp: ChangelogStamp) -> bool {
        let changed = self.stamp != Some(stamp);
        self.stamp = Some(stamp);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::ENV_LOCK;
    use shelbi_state::changelog::{NewEntry, PrRef};
    use std::path::PathBuf;

    fn view(id: &str, title: &str, body: &str, links: Vec<Link>) -> ChangelogEntryView {
        ChangelogEntryView {
            id: id.into(),
            title: title.into(),
            date: DateTime::parse_from_rfc3339("2026-10-28T14:30:00-07:00").unwrap(),
            author: "orchestrator".into(),
            description: body.into(),
            links: links.into_iter().map(ChangelogLink::new).collect(),
            extra_links: vec![],
            attachments: vec![],
            dir: None,
        }
    }

    fn data(entries: Vec<ChangelogEntryView>) -> ChangelogData {
        ChangelogData {
            project: "p".into(),
            entries,
            ..ChangelogData::default()
        }
    }

    #[test]
    fn links_resolve_to_a_kind_label_and_target() {
        let links: Vec<ChangelogLink> = [
            Link::Issue {
                id: "tui-about".into(),
            },
            Link::Pr {
                number: Some(12),
                url: Some("https://github.com/a/b/pull/12".into()),
            },
            Link::Pr {
                number: Some(13),
                url: None,
            },
            Link::Pr {
                number: None,
                url: Some("https://gitlab.com/a/b/-/merge_requests/4".into()),
            },
            Link::Url {
                url: "https://www.shelbi.dev/docs/".into(),
            },
        ]
        .into_iter()
        .map(ChangelogLink::new)
        .collect();
        let got: Vec<(LinkKind, &str, &LinkTarget)> = links
            .iter()
            .map(|l| (l.kind, l.label.as_str(), &l.target))
            .collect();
        assert_eq!(
            got,
            [
                (
                    LinkKind::Issue,
                    "tui-about",
                    &LinkTarget::Issue("tui-about".into())
                ),
                (
                    LinkKind::Pr,
                    "#12",
                    &LinkTarget::Url("https://github.com/a/b/pull/12".into())
                ),
                (LinkKind::Pr, "#13", &LinkTarget::Unresolved),
                (
                    LinkKind::Pr,
                    "gitlab.com/a/b/-/merge_requests/4",
                    &LinkTarget::Url("https://gitlab.com/a/b/-/merge_requests/4".into())
                ),
                (
                    LinkKind::Url,
                    "shelbi.dev/docs",
                    &LinkTarget::Url("https://www.shelbi.dev/docs/".into())
                ),
            ]
        );
    }

    #[test]
    fn search_narrows_and_paging_extends() {
        let mut entries: Vec<ChangelogEntryView> = (0..(PAGE_SIZE + 5))
            .map(|i| view(&format!("e{i}"), &format!("Entry {i}"), "", vec![]))
            .collect();
        entries.push(view(
            "board",
            "Faster Board",
            "gpui lists",
            vec![Link::Issue {
                id: "dt-board-perf".into(),
            }],
        ));
        let mut m = ChangelogModel::new();
        assert!(m.is_loading());
        m.set_data(data(entries));
        assert!(!m.is_loading());
        assert_eq!(m.total(), PAGE_SIZE + 6);
        assert_eq!(m.visible().count(), PAGE_SIZE);
        assert!(m.has_more());
        m.load_more();
        assert_eq!(m.visible().count(), PAGE_SIZE + 6);
        assert!(!m.has_more());

        // A query matches title, description, and link targets; resets paging.
        for q in ["faster", "GPUI", "board-perf"] {
            m.set_query(q);
            let ids: Vec<&str> = m.visible().map(|e| e.id.as_str()).collect();
            assert_eq!(ids, ["board"], "query {q}");
        }
        m.set_query("");
        assert_eq!(m.match_count(), PAGE_SIZE + 6);
        assert_eq!(m.visible().count(), PAGE_SIZE);
    }

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    fn dated(id: &str, date: &str) -> ChangelogEntryView {
        let mut e = view(id, id, "", vec![]);
        e.date = at(date);
        e
    }

    fn release(tag: &str, date: &str) -> Release {
        Release {
            tag: tag.into(),
            label: tag.into(),
            date: at(date),
        }
    }

    #[test]
    fn releases_sit_between_the_entries_before_and_after_them() {
        let entries = [
            at("2026-11-20T10:00:00-08:00"),
            at("2026-11-19T12:00:00-08:00"),
            at("2026-11-18T09:00:00-08:00"),
            at("2026-11-16T09:00:00-08:00"),
        ];
        let releases = [
            // Newer than every entry: over the newest.
            at("2026-11-20T11:00:00-08:00"),
            // Between the 20th and 19th entries: over the 19th.
            at("2026-11-19T15:30:00-08:00"),
            // At the 18th entry's very moment: over it.
            at("2026-11-18T09:00:00-08:00"),
            // Two between the 18th and the 16th, newest first.
            at("2026-11-17T09:00:00Z"),
            at("2026-11-16T20:00:00Z"),
            // Older than every entry: nowhere.
            at("2026-11-01T00:00:00Z"),
        ];
        assert_eq!(place_releases(&entries, &releases), [0..1, 1..2, 2..3, 3..5]);
        // Offsets compare as instants: 17:00Z is 09:00-08:00.
        assert_eq!(
            place_releases(&[at("2026-11-16T09:00:00-08:00")], &[at("2026-11-16T17:00:00Z")]),
            vec![std::ops::Range { start: 0, end: 1 }]
        );
        assert_eq!(place_releases(&entries, &[]), [0..0, 0..0, 0..0, 0..0]);
        assert!(place_releases(&[], &releases).is_empty());
    }

    #[test]
    fn the_rows_follow_search_and_paging() {
        let mut m = ChangelogModel::new();
        let mut entries = vec![
            dated("tracker", "2026-11-20T10:00:00-08:00"),
            dated("labels", "2026-11-19T09:00:00-08:00"),
        ];
        // A full page of older entries, so the oldest release waits for the
        // second page.
        entries.extend((0..PAGE_SIZE).map(|i| dated(&format!("old{i}"), "2026-11-10T00:00:00Z")));
        entries.push(dated("first", "2026-10-01T00:00:00Z"));
        let mut d = data(entries);
        d.releases = vec![
            release("v0.14.0", "2026-11-19T15:30:00-08:00"),
            release("v0.13.3", "2026-11-16T12:00:00-08:00"),
            release("v0.1.0", "2026-10-02T00:00:00Z"),
        ];
        m.set_data(d);
        // Each shown entry with version headers over it, and theirs.
        let rows = |m: &ChangelogModel| -> Vec<(String, Vec<String>)> {
            let mut out = Vec::new();
            let mut over = Vec::new();
            for slot in m.rows() {
                match slot {
                    StripSlot::Release(r) => over.push(r.tag.clone()),
                    StripSlot::Entry { entry, .. } if !over.is_empty() => {
                        out.push((entry.id.clone(), std::mem::take(&mut over)));
                    }
                    StripSlot::Entry { .. } => {}
                }
            }
            out
        };
        let entries = |m: &ChangelogModel| m.rows().iter().filter(|s| matches!(s, StripSlot::Entry { .. })).count();
        assert_eq!(entries(&m), PAGE_SIZE);
        assert_eq!(
            rows(&m),
            [
                ("labels".to_string(), vec!["v0.14.0".to_string()]),
                ("old0".to_string(), vec!["v0.13.3".to_string()]),
            ]
        );
        m.load_more();
        assert_eq!(rows(&m).last().unwrap(), &("first".to_string(), vec!["v0.1.0".to_string()]));
        // A search keeps each release between the matches around it.
        m.set_query("tracker labels");
        assert!(m.rows().is_empty());
        m.set_query("labels");
        assert_eq!(rows(&m), [("labels".to_string(), vec!["v0.14.0".to_string()])]);
        assert_eq!(m.releases_error(), None);
        let tagged = release("v0.14.0", "2026-11-19T15:30:00-08:00");
        assert_eq!(release_day(&tagged), "Nov 19");
        assert_eq!(release_date(&tagged), "November 19, 2026");
        assert_eq!(release_date(&release("v0.15.0", "2027-01-02T09:00:00-08:00")), "January 2, 2027");
        assert_eq!(release_tooltip(&tagged), "November 19, 2026");
        let labeled = Release { label: "Shelbi 0.14.0".into(), ..tagged };
        assert_eq!(release_tooltip(&labeled), "v0.14.0 \u{b7} November 19, 2026");
    }

    #[test]
    fn the_strip_covers_every_match_with_releases_between() {
        let mut m = ChangelogModel::new();
        let mut entries = vec![
            dated("tracker", "2026-11-20T10:00:00-08:00"),
            dated("labels", "2026-11-19T09:00:00-08:00"),
        ];
        // Past the first page: the strip doesn't wait for it to load.
        entries.extend((0..PAGE_SIZE).map(|i| dated(&format!("old{i}"), "2026-11-10T00:00:00Z")));
        entries.push(dated("first", "2026-10-01T00:00:00Z"));
        let mut d = data(entries);
        d.releases = vec![
            release("v0.15.0", "2026-11-21T00:00:00Z"),
            release("v0.14.0", "2026-11-19T15:30:00-08:00"),
            release("v0.13.3", "2026-11-16T12:00:00-08:00"),
            release("v0.1.0", "2026-10-02T00:00:00Z"),
            // Older than every entry: no slot.
            release("v0.0.1", "2026-09-01T00:00:00Z"),
        ];
        m.set_data(d);
        let names = |m: &ChangelogModel| -> Vec<String> {
            m.strip()
                .iter()
                .map(|s| match s {
                    StripSlot::Entry { ix, entry } => format!("{ix}:{}", entry.id),
                    StripSlot::Release(r) => r.tag.clone(),
                })
                .collect()
        };
        let all = names(&m);
        assert_eq!(m.visible().count(), PAGE_SIZE);
        // Every entry and every placed release.
        assert_eq!(all.len(), PAGE_SIZE + 3 + 4);
        assert_eq!(&all[..5], ["v0.15.0", "0:tracker", "v0.14.0", "1:labels", "v0.13.3"]);
        assert_eq!(&all[all.len() - 3..], [format!("{}:old{}", PAGE_SIZE + 1, PAGE_SIZE - 1), "v0.1.0".into(), format!("{}:first", PAGE_SIZE + 2)]);
        // The current tick is the entry's own slot, past the releases.
        let strip = m.strip();
        assert_eq!(strip_current(&strip, 0), Some(1));
        assert_eq!(strip_current(&strip, 1), Some(3));
        assert_eq!(strip_current(&strip, 2), Some(5));
        assert_eq!(strip_current(&strip, PAGE_SIZE + 2), Some(all.len() - 1));
        assert_eq!(strip_current(&strip, PAGE_SIZE + 3), None);
        // The label says an entry's title over its day; a release has no
        // label (its name is beside its tick).
        let caption = StripCaption {
            title: "tracker".into(),
            date: "Nov 20".into(),
        };
        assert_eq!(strip[1].caption(), Some(caption));
        assert_eq!(strip[2].caption(), None);
        // A search: only the matches, each release between those around it.
        m.set_query("labels");
        assert_eq!(names(&m), ["v0.15.0", "v0.14.0", "0:labels"]);
        m.set_query("nothing matches this");
        assert!(m.strip().is_empty());
        assert!(ChangelogModel::new().strip().is_empty());
    }

    #[test]
    fn the_strip_slides_in_proportion_to_the_reader() {
        // Fits: it never moves.
        assert_eq!(strip_offset(100.0, 400.0, 0.0), 0.0);
        assert_eq!(strip_offset(100.0, 400.0, 0.7), 0.0);
        assert_eq!(strip_offset(400.0, 400.0, 1.0), 0.0);
        // Overflows by 200: none at the top, half way at half, all of it at
        // the last entry's point, and no further past it.
        assert_eq!(strip_offset(600.0, 400.0, 0.0), 0.0);
        assert_eq!(strip_offset(600.0, 400.0, 0.5), 100.0);
        assert_eq!(strip_offset(600.0, 400.0, 1.0), 200.0);
        assert_eq!(strip_offset(600.0, 400.0, 1.5), 200.0);
        assert_eq!(strip_offset(600.0, 400.0, -1.0), 0.0);

        // Progress: 0 at the top, 1 at the last entry's point and past it.
        assert_eq!(strip_progress(0.0, 8.0), 0.0);
        assert_eq!(strip_progress(2.0, 8.0), 0.25);
        assert_eq!(strip_progress(8.0, 8.0), 1.0);
        assert_eq!(strip_progress(9.5, 8.0), 1.0);
        // The last entry in view from the start.
        assert_eq!(strip_progress(0.0, 0.0), 0.0);
        assert_eq!(strip_progress(0.1, 0.0), 1.0);

        // The last entry's point: 10 entries 100 tall in a 250 view put the
        // top half way into the 7th (index 6) when the 10th's top is at the
        // bottom (entries 7 and 8 fill 200 of the 250).
        assert_eq!(strip_end(10, 250.0, |_| 100.0), 6.5);
        // An exact fit lands on an entry's top.
        assert_eq!(strip_end(10, 300.0, |_| 100.0), 6.0);
        // Measured heights where known.
        assert_eq!(strip_end(4, 150.0, |ix| if ix == 2 { 50.0 } else { 200.0 }), 1.5);
        // Entries shorter than the view altogether: in view from the top.
        assert_eq!(strip_end(3, 1000.0, |_| 100.0), 0.0);
        assert_eq!(strip_end(1, 100.0, |_| 100.0), 0.0);
        assert_eq!(strip_end(0, 100.0, |_| 100.0), 0.0);

        // Together, the strip's last slot reaches the room's bottom exactly
        // when the last entry's top reaches the view's.
        let end = strip_end(40, 600.0, |_| 120.0);
        assert_eq!(strip_offset(1000.0, 600.0, strip_progress(end, end)), 400.0);
        assert_eq!(strip_offset(1000.0, 600.0, strip_progress(end / 2.0, end)), 200.0);
    }

    #[test]
    fn a_ticks_pull_falls_off_smoothly_to_nothing_at_its_reach() {
        // On the tick: full; at and past the reach: none.
        assert_eq!(strip_pull(0.0), 1.0);
        assert_eq!(strip_pull(STRIP_REACH), 0.0);
        assert_eq!(strip_pull(STRIP_REACH + 40.0), 0.0);
        assert_eq!(strip_pull(f32::INFINITY), 0.0);
        assert_eq!(strip_pull(f32::NAN), 0.0);
        // Halfway: cos²(π/4), a half.
        assert!((strip_pull(STRIP_REACH / 2.0) - 0.5).abs() < 1e-6);
        // A quarter of the way: most of it still (not a straight ramp's
        // three quarters, nor a cliff).
        let quarter = strip_pull(STRIP_REACH / 4.0);
        assert!((quarter - 0.853_553_4).abs() < 1e-5, "{quarter}");
        // It only ever falls, and flattens out at both ends.
        let mut last = 1.0;
        for d in 1..=100 {
            let p = strip_pull(d as f32);
            assert!(p <= last, "{d}: {p} > {last}");
            last = p;
        }
        assert!(1.0 - strip_pull(1.0) < 1e-3, "flat at the tick");
        assert!(strip_pull(STRIP_REACH - 1.0) < 1e-3, "flat at the reach");
    }

    #[test]
    fn a_click_on_a_slot_goes_to_its_entry_or_the_one_under_its_release() {
        let mut m = ChangelogModel::new();
        let entries = vec![dated("new", "2026-11-20T10:00:00Z"), dated("mid", "2026-11-18T10:00:00Z"), dated("old", "2026-11-10T10:00:00Z")];
        let mut d = data(entries);
        // Two releases between "new" and "mid", one between "mid" and "old".
        d.releases = vec![
            release("v3", "2026-11-19T12:00:00Z"),
            release("v2", "2026-11-19T10:00:00Z"),
            release("v1", "2026-11-12T10:00:00Z"),
        ];
        m.set_data(d);
        let strip = m.strip();
        // new, v3, v2, mid, v1, old
        assert_eq!(strip.len(), 6);
        assert_eq!(strip_target(&strip, 0), Some(0));
        assert_eq!(strip_target(&strip, 1), Some(1), "a release: the entry under it");
        assert_eq!(strip_target(&strip, 2), Some(1));
        assert_eq!(strip_target(&strip, 3), Some(1));
        assert_eq!(strip_target(&strip, 4), Some(2));
        assert_eq!(strip_target(&strip, 5), Some(2), "the last tick");
        assert_eq!(strip_target(&strip, 6), None);
        assert_eq!(strip_target(&[], 0), None);
        // Past the first page: the position among the matches, whether or
        // not its page is shown.
        let many: Vec<ChangelogEntryView> =
            (0..PAGE_SIZE + 3).map(|i| view(&format!("e{i}"), "t", "", vec![])).collect();
        let mut m = ChangelogModel::new();
        m.set_data(data(many));
        let strip = m.strip();
        assert_eq!(strip_target(&strip, PAGE_SIZE + 2), Some(PAGE_SIZE + 2));
        assert!(m.visible().count() < PAGE_SIZE + 3);
    }

    #[test]
    fn the_lists_rows_put_a_version_header_between_the_entries_around_each_release() {
        let tags = |rows: &[StripSlot<'_>]| -> Vec<String> {
            rows.iter()
                .map(|s| match s {
                    StripSlot::Entry { ix, entry } => format!("{ix}:{}", entry.id),
                    StripSlot::Release(r) => r.tag.clone(),
                })
                .collect()
        };
        let mut m = ChangelogModel::new();
        assert!(m.rows().is_empty());
        let entries = vec![
            dated("new", "2026-11-20T10:00:00Z"),
            dated("mid", "2026-11-18T10:00:00Z"),
            dated("old", "2026-11-10T10:00:00Z"),
        ];
        let mut d = data(entries);
        d.releases = vec![
            // Newer than every entry: heads the list.
            release("v4", "2026-11-21T00:00:00Z"),
            // Two in one gap: they stack, newest first.
            release("v3", "2026-11-19T12:00:00Z"),
            release("v2", "2026-11-19T10:00:00Z"),
            // Made at an entry's very moment: over it.
            release("v1", "2026-11-10T10:00:00Z"),
            // Older than every entry: no header.
            release("v0", "2026-11-01T00:00:00Z"),
        ];
        m.set_data(d);
        let rows = m.rows();
        assert_eq!(tags(&rows), ["v4", "0:new", "v3", "v2", "1:mid", "v1", "2:old"]);
        // Every page shown: the rows are the strip, index for index.
        assert_eq!(rows, m.strip());
        // A header row is never the current entry: the entry it heads is.
        assert_eq!(entry_slot(&rows, 0), Some(1));
        assert_eq!(entry_slot(&rows, 1), Some(1));
        assert_eq!(entry_slot(&rows, 2), Some(4));
        assert_eq!(entry_slot(&rows, 3), Some(4));
        assert_eq!(entry_slot(&rows, 6), Some(6));
        assert_eq!(entry_slot(&rows, 7), None);
        assert_eq!(entry_slot(&[], 0), None);
        // Each entry's run starts at the first header over it.
        assert_eq!(entry_starts(&rows), [0, 2, 5]);
        assert_eq!(entry_starts(&[]), Vec::<usize>::new());
        // A search: headers only between the matches.
        m.set_query("mid");
        assert_eq!(tags(&m.rows()), ["v4", "v3", "v2", "0:mid"]);
        m.set_query("old");
        assert_eq!(tags(&m.rows()), ["v4", "v3", "v2", "v1", "0:old"]);
        m.set_query("nothing matches this");
        assert!(m.rows().is_empty());

        // Paged: the rows stop at the last shown entry, a release past it
        // waiting for the page that reaches it, while the strip has it.
        let mut many: Vec<ChangelogEntryView> = (0..PAGE_SIZE + 2)
            .map(|i| dated(&format!("e{i}"), "2026-11-20T00:00:00Z"))
            .collect();
        for (i, e) in many.iter_mut().enumerate() {
            e.date -= chrono::Duration::hours(i as i64);
        }
        let last_shown = many[PAGE_SIZE - 1].date;
        let mut d = data(many);
        d.releases = vec![release("past-the-page", &(last_shown - chrono::Duration::minutes(30)).to_rfc3339())];
        let mut m = ChangelogModel::new();
        m.set_data(d);
        let rows = m.rows();
        assert_eq!(rows.len(), PAGE_SIZE);
        assert!(rows.iter().all(|s| matches!(s, StripSlot::Entry { .. })));
        assert_eq!(rows[..], m.strip()[..PAGE_SIZE]);
        assert!(matches!(m.strip()[PAGE_SIZE], StripSlot::Release(_)));
        m.load_more();
        let rows = m.rows();
        assert_eq!(rows.len(), PAGE_SIZE + 3);
        assert_eq!(rows, m.strip());
        assert!(matches!(rows[PAGE_SIZE], StripSlot::Release(r) if r.tag == "past-the-page"));
    }

    #[test]
    fn the_wheel_scrolls_the_strip_within_its_overflow() {
        // 600 tall in a 400 room: 200 to scroll.
        assert_eq!(strip_scrolled(0.0, 50.0, 600.0, 400.0), 50.0);
        assert_eq!(strip_scrolled(50.0, -20.0, 600.0, 400.0), 30.0);
        assert_eq!(strip_scrolled(10.0, -50.0, 600.0, 400.0), 0.0, "not above its start");
        assert_eq!(strip_scrolled(180.0, 50.0, 600.0, 400.0), 200.0, "not past its end");
        assert_eq!(strip_scrolled(200.0, 1.0, 600.0, 400.0), 200.0);
        // A strip that fits doesn't move.
        assert_eq!(strip_scrolled(0.0, 50.0, 300.0, 400.0), 0.0);
        assert_eq!(strip_scrolled(0.0, -50.0, 300.0, 400.0), 0.0);
        // A room that shrank under a held offset pulls it back in.
        assert_eq!(strip_scrolled(250.0, 0.0, 600.0, 400.0), 200.0);
    }

    #[test]
    fn prose_drops_the_templates_trailing_link_list() {
        let prose = |body: &str| view("e", "t", body, vec![]).prose().to_string();
        assert_eq!(
            prose("Every page matches.\n\n- issue:tui-polish\n- https://github.com/a/b/pull/12\n- #13\n"),
            "Every page matches."
        );
        assert_eq!(prose("Fixed.\r\n\r\n- issue:x\r\n- #4\r\n"), "Fixed.");
        assert_eq!(prose("- issue:only"), "");
        // A list with prose in it, or right under a line of prose, stays.
        let keep = "Changes:\n- https://a.dev\n- #4";
        assert_eq!(prose(keep), keep);
        let keep = "Done.\n\n- faster boards\n- https://a.dev";
        assert_eq!(prose(keep), keep);
        assert_eq!(prose("No links here.\n"), "No links here.");
    }

    #[test]
    fn match_ranges_find_every_word_case_insensitively() {
        let text = "Faster Board: the board's gpui lists";
        assert_eq!(match_ranges(text, "board"), [7..12, 18..23]);
        // Each word on its own, overlaps merged, in order.
        assert_eq!(match_ranges(text, "LISTS gpui"), [26..30, 31..36]);
        assert_eq!(match_ranges(text, "boar oard"), [7..12, 18..23]);
        assert!(match_ranges(text, "  ").is_empty());
        assert!(match_ranges(text, "nothing").is_empty());
        // Ranges index the original text where lowercasing changes lengths
        // (`İ` lowers to two characters).
        let text = "İstanbul ships";
        let r = match_ranges(text, "ships");
        assert_eq!(&text[r[0].clone()], "ships");
        let r = match_ranges(text, "i̇stan");
        assert_eq!(&text[r[0].clone()], "İstan");
    }

    #[test]
    fn a_refresh_keeps_the_query_and_the_page() {
        let mut m = ChangelogModel::new();
        m.set_data(data(
            (0..(PAGE_SIZE * 3))
                .map(|i| view(&i.to_string(), "x", "", vec![]))
                .collect(),
        ));
        m.load_more();
        m.set_data(data(
            (0..(PAGE_SIZE * 3))
                .map(|i| view(&i.to_string(), "x", "", vec![]))
                .collect(),
        ));
        assert_eq!(m.visible().count(), PAGE_SIZE * 2);
        let first = m.visible().next().unwrap();
        assert_eq!(first.date_label(), "October 28, 2026");
        assert_eq!(first.time_label(), "14:30");
        m.set_query("nothing matches");
        m.set_data(data(vec![view("a", "x", "", vec![])]));
        assert_eq!(m.query(), "nothing matches");
        assert_eq!(m.visible().count(), 0);
        assert!(m.entry("a").is_some());
    }

    #[test]
    fn a_line_of_only_images_is_read_as_figures() {
        assert_eq!(
            image_line("  ![Board after](assets/e/b.png)\n"),
            Some(vec![("Board after".into(), "assets/e/b.png".into())])
        );
        assert_eq!(
            image_line("![a \\[1\\]](<a b.png> \"t\") ![](c.png)"),
            Some(vec![("a [1]".into(), "a b.png".into()), (String::new(), "c.png".into())])
        );
        // Text beside an image, a broken image, and nothing at all aren't.
        assert_eq!(image_line("See ![a](a.png)"), None);
        assert_eq!(image_line("![a](a.png) here"), None);
        assert_eq!(image_line("![not an image"), None);
        assert_eq!(image_line("   "), None);
    }

    #[test]
    fn images_become_placeholders_outside_code() {
        assert_eq!(
            image_placeholders("Before.\n\n![Jobs sheet after](assets/e/jobs.png)\n"),
            "Before.\n\n[image: Jobs sheet after]\n"
        );
        // No alt: the file name. Escaped brackets read plainly; a title is
        // dropped with the destination.
        assert_eq!(
            image_placeholders("![](assets/e/a.png) and ![x \\[1\\]](<b c.png> \"t\")"),
            "[image: a.png] and [image: x [1]]"
        );
        // Code is left as written, and so is a `![` that isn't an image.
        let code = "`![a](b.png)`\n```\n![a](b.png)\n```\n![not an image\n";
        assert_eq!(image_placeholders(code), code);
    }

    #[test]
    fn image_sources_resolve_against_the_changelog_dir() {
        let dir = std::env::temp_dir().join(format!("shelbi-app-cl-img-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("assets/e")).unwrap();
        std::fs::write(dir.join("assets/e/a b.png"), b"x").unwrap();
        let mut entry = view("e", "t", "", vec![]);
        entry.dir = Some(dir.clone());
        assert_eq!(
            entry.image_source("assets/e/a%20b.png"),
            ImageSource::File(dir.join("assets/e/a b.png"))
        );
        let abs = dir.join("assets/e/a b.png");
        assert_eq!(
            entry.image_source(&format!("file://{}", abs.display())),
            ImageSource::File(abs.clone())
        );
        assert_eq!(
            entry.image_source("assets/e/gone.png"),
            ImageSource::Missing(dir.join("assets/e/gone.png"))
        );
        assert_eq!(
            entry.image_source("https://x.dev/a.png"),
            ImageSource::Web("https://x.dev/a.png".into())
        );
        // No directory here (a remote window): the alt text, no error.
        entry.dir = None;
        assert_eq!(entry.image_source("assets/e/a%20b.png"), ImageSource::Unavailable);
        assert_eq!(entry.images(&ProjectKey::local("p")).source("a.png"), ImageSource::Unavailable);
        // On another machine: asked for there.
        let project = ProjectKey::remote("devbox", "p");
        let images = entry.images(&project);
        assert_eq!(images.source("https://x.dev/a.png"), ImageSource::Web("https://x.dev/a.png".into()));
        let file = FileRef::ChangelogImage { entry: entry.id.clone(), url: "assets/e/a%20b.png".into() };
        assert_eq!(images.source("assets/e/a%20b.png"), ImageSource::Far(FarFile { project, file }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_read_and_the_watch_follow_an_added_entry() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home: PathBuf = std::env::temp_dir().join(format!(
            "shelbi-app-changelog-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects")).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let mut watch = ChangelogWatch::new("p");
        assert!(watch.changed(), "the first poll reads");
        assert!(!watch.changed());
        let empty = read_changelog("p");
        assert!(empty.entries.is_empty() && empty.error.is_none());

        let added = changelog::add_entry(
            "p",
            NewEntry {
                title: "Changelog lands".into(),
                date: changelog::now(),
                author: "orchestrator".into(),
                issues: vec!["changelog".into()],
                prs: vec![PrRef::Number(7)],
                urls: vec![],
                description: "Sidebar row.".into(),
            },
        )
        .unwrap();
        assert!(watch.changed(), "an added entry is a change");
        // Attach an image and a file: the image shows inline, the file is
        // listed, and both resolve on this machine.
        let src = home.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("shot.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(src.join("bench.csv"), "a,b\n").unwrap();
        let files = changelog::prepare_attachments(&[
            changelog::NewAttachment {
                source: src.join("shot.png"),
                attach_as: changelog::AttachAs::Image,
                alt: Some("Sidebar".into()),
            },
            changelog::NewAttachment {
                source: src.join("bench.csv"),
                attach_as: changelog::AttachAs::File,
                alt: None,
            },
        ])
        .unwrap();
        changelog::attach_files(&added, &files).unwrap();
        let read = read_changelog("p");
        assert_eq!(read.entries.len(), 1);
        let e = &read.entries[0];
        assert_eq!(e.title, "Changelog lands");
        let listed: Vec<&str> = e.listed_attachments().map(|a| a.name.as_str()).collect();
        assert_eq!(listed, ["bench.csv"]);
        assert_eq!(e.attachments[1].size_label(), "4 B");
        let dir = changelog::changelog_dir("p").unwrap();
        assert_eq!(
            e.open_attachment(&e.attachments[1]),
            Some(Ok(Opening::Open(
                shelbi_core::platform::canonicalize(dir.join(format!("assets/{}/bench.csv", e.id))).unwrap()
            )))
        );
        assert_eq!(
            e.image_source(&e.attachments[0].path),
            ImageSource::File(dir.join(format!("assets/{}/shot.png", e.id)))
        );
        // Over the wire the directory stays behind: a remote window's entry
        // keeps its attachments but resolves none of them.
        let far: ChangelogEntryView =
            serde_json::from_str(&serde_json::to_string(e).unwrap()).unwrap();
        assert_eq!(far.attachments, e.attachments);
        assert_eq!(far.dir, None);
        assert_eq!(far.open_attachment(&far.attachments[1]), None);
        assert_eq!(far.image_source(&far.attachments[0].path), ImageSource::Unavailable);
        // No GitHub repository for this project: the PR stays unresolved.
        let kinds: Vec<(LinkKind, &LinkTarget)> =
            e.links.iter().map(|l| (l.kind, &l.target)).collect();
        assert_eq!(
            kinds,
            [
                (LinkKind::Issue, &LinkTarget::Issue("changelog".into())),
                (LinkKind::Pr, &LinkTarget::Unresolved),
            ]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_file_outside_the_changelog_doesnt_resolve() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("changelog");
        std::fs::create_dir_all(dir.join("assets/e")).unwrap();
        let mut entry = view("e", "t", "", vec![]);
        entry.dir = Some(dir.clone());
        let images = entry.images(&ProjectKey::local("p"));
        for name in ["other.png", "other.mp4"] {
            std::fs::write(home.path().join(name), b"x").unwrap();
            let absolute = home.path().join(name).display().to_string();
            let (up, url) = (format!("../{name}"), format!("file://{absolute}"));
            for path in [&up, &absolute, &url, &up.replace("..", "%2e%2e"), &up.replace("other", "gone")] {
                assert_eq!(entry.image_source(path), ImageSource::Outside, "{path}");
                assert_eq!(images.source(path), ImageSource::Outside, "{path}");
            }
            for path in [&up, &absolute] {
                let kind = AttachmentKind::File;
                let file = ChangelogAttachment { name: name.into(), kind, size: 1, path: path.clone(), listed: true };
                assert!(entry.open_attachment(&file).unwrap().is_err(), "{path}");
            }
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(home.path(), dir.join("assets/up")).unwrap();
            assert_eq!(images.source("assets/up/other.mp4"), ImageSource::Outside);
            std::fs::write(dir.join("assets/e/real.mp4"), b"x").unwrap();
            std::os::unix::fs::symlink("real.mp4", dir.join("assets/e/link.mp4")).unwrap();
            assert_eq!(images.name("assets/e/link.mp4"), "real.mp4");
        }
    }

    #[test]
    fn an_attachment_has_its_files_name_whatever_the_entry_calls_it() {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("assets/e");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("setup.command"), b"x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("setup.command", assets.join("link.pdf")).unwrap();
        let record = |path: &str| changelog::Attachment {
            path: path.into(),
            name: "notes.pdf".into(),
            size: 1,
            kind: AttachmentKind::File,
        };
        let text = "---\ntitle: E\ndate: 2026-12-01T10:00:00Z\nauthor: a\n---\nBody\n";
        let mut entry = changelog::parse_entry("e", &dir.path().join("e.md"), text).unwrap();
        entry.attachments =
            ["assets/e/setup.command", "assets/e/link.pdf", "../up.sh"].map(record).to_vec();
        let here = ChangelogEntryView::new(entry, None);
        assert_eq!(here.attachments[0].name, "setup.command");
        #[cfg(unix)]
        assert_eq!(here.attachments[1].name, "setup.command", "the file a link leads to");
        assert_eq!(here.attachments[2].name, "up.sh");

        // From another machine, it's the name the copy is asked for by and
        // saved as, whatever that machine says.
        let sent = r#"{"name":"notes.pdf","kind":"file","size":1,"path":"assets/e/setup.command","listed":true}"#;
        let far: ChangelogAttachment = serde_json::from_str(sent).unwrap();
        assert_eq!(far.name, "setup.command");
        assert_eq!(here.far_attachment(&ProjectKey::remote("box", "p"), &far).file.name(), far.name);
    }

    #[test]
    fn a_video_is_told_from_an_image_and_copied_as_an_attachment() {
        assert!(is_video("assets/e/demo.mp4") && is_video(" assets/e/DEMO.MOV ") && is_video("https://x.dev/a.m4v?t=1"));
        assert!(!is_video("assets/e/demo.gif") && !is_video("assets/e/mp4") && !is_video("assets/e/demo.mp4.png"));
        assert_eq!(file_name("assets/e/a%20demo.mp4?x=1"), "a demo.mp4");
        assert_eq!(
            image_placeholders("See ![Sliding](assets/e/demo.mp4) and ![](assets/e/b.mov), ![Still](c.png)."),
            "See [video: Sliding] and [video: b.mov], [image: Still]."
        );

        let project = ProjectKey::remote("box", "p");
        let far = EntryImages {
            dir: None,
            entry: "e".into(),
            project: project.clone(),
            sizes: vec![("assets/e/demo.mp4".into(), 2048)],
        };
        let file = |file| ImageSource::Far(FarFile { project: project.clone(), file });
        assert_eq!(
            far.source("assets/e/demo.mp4"),
            file(FileRef::ChangelogAttachment { entry: "e".into(), path: "assets/e/demo.mp4".into() })
        );
        assert_eq!(
            far.source("assets/e/c.png"),
            file(FileRef::ChangelogImage { entry: "e".into(), url: "assets/e/c.png".into() })
        );
        assert_eq!(far.size("assets/e/demo.mp4"), Some(2048));
        assert_eq!(far.size("assets/e/other.mp4"), None);
    }

    #[test]
    fn the_label_names_the_slot_nearest_the_pointer() {
        // Ticks 9 apart: halfway between two goes to the lower one, short
        // of it to the upper.
        assert_eq!(nearest_slot(0.0, 9.0, 5), Some(0));
        assert_eq!(nearest_slot(4.0, 9.0, 5), Some(0));
        assert_eq!(nearest_slot(4.5, 9.0, 5), Some(1));
        assert_eq!(nearest_slot(20.0, 9.0, 5), Some(2));
        assert_eq!(nearest_slot(22.6, 9.0, 5), Some(3));
        // Above the first tick: the first; below the last: the last.
        assert_eq!(nearest_slot(-40.0, 9.0, 5), Some(0));
        assert_eq!(nearest_slot(500.0, 9.0, 5), Some(4));
        // No slots, none; a NaN, the first.
        assert_eq!(nearest_slot(10.0, 9.0, 0), None);
        assert_eq!(nearest_slot(f32::NAN, 9.0, 5), Some(0));
    }

    #[test]
    fn the_label_names_entries_and_never_a_release() {
        // Ticks 10 apart from 8 down, slot 2 a release, the strip scrolled
        // 5: a slot's tick is at 8.5 + 10k - 5.
        let span = (8.0, 48.0);
        let release = |k: usize| k != 2;
        let target = |y: f32| label_target(Some(y), span, 5.0, 10.0, 5, release);
        assert_eq!(slot_at(13.5, span, 5.0, 10.0, 5), Some(1));
        assert_eq!(slot_at(23.5, span, 5.0, 10.0, 5), Some(2));
        // Nearest an entry: at the pointer.
        assert_eq!(target(13.5), Some(13.5));
        assert_eq!(target(17.0), Some(17.0));
        // Nearest the release, from halfway on either side of it: none.
        assert_eq!(target(18.5), None);
        assert_eq!(target(23.5), None);
        assert_eq!(target(28.4), None);
        // Past it, the next entry again.
        assert_eq!(target(28.5), Some(28.5));
        // Above or below the ticks, the end's slot names it.
        assert_eq!(slot_at(-30.0, span, 5.0, 10.0, 5), Some(0));
        assert_eq!(slot_at(400.0, span, 5.0, 10.0, 5), Some(4));
        // Nowhere it names a slot, or no slots: none.
        assert_eq!(label_target(None, span, 5.0, 10.0, 5, release), None);
        assert_eq!(label_target(Some(13.5), span, 5.0, 10.0, 0, release), None);
    }

    #[test]
    fn the_label_stays_inside_the_body() {
        // Centered on the pointer where there's room.
        assert_eq!(label_top(200.0, 40.0, 8.0, 592.0), 180.0);
        // Near the top or the foot: held inside.
        assert_eq!(label_top(10.0, 40.0, 8.0, 592.0), 8.0);
        assert_eq!(label_top(590.0, 40.0, 8.0, 592.0), 552.0);
        // Taller than the room: its top at the top.
        assert_eq!(label_top(50.0, 700.0, 8.0, 592.0), 8.0);
    }

    #[test]
    fn the_reach_takes_in_the_column_and_the_entries_beside_it() {
        // Ticks on x = 20 from 20 down to 380.
        let span = (20.0, 380.0);
        // Over the column, along the ticks.
        assert!(within_reach((10.0, 200.0), 20.0, span));
        // Off the column among the entries, 60pt right of the strip.
        assert!(within_reach((80.0, 200.0), 20.0, span));
        assert!(within_reach((119.0, 200.0), 20.0, span));
        // Past the reach across, or beyond the ends.
        assert!(!within_reach((120.0, 200.0), 20.0, span));
        assert!(within_reach((20.0, 470.0), 20.0, span));
        assert!(!within_reach((20.0, 480.0), 20.0, span));
        assert!(!within_reach((80.0, 460.0), 20.0, span), "60 across and 80 down is 100 away");
        assert!(within_reach((20.0, 0.0), 20.0, span));
    }

    #[test]
    fn a_hold_starts_over_the_column_and_lasts_within_its_reach() {
        // Following the reader: only the column itself starts a hold.
        assert!(strip_holds(false, true, true, false));
        assert!(!strip_holds(false, false, true, false), "near the column isn't over it");
        // Mid-return, coming back within reach holds it where it coasts to.
        assert!(strip_holds(false, false, true, true));
        // Held: it lasts while within reach, over the column or not, and
        // ends past it.
        assert!(strip_holds(true, false, true, false));
        assert!(!strip_holds(true, false, false, false));
        assert!(!strip_holds(false, false, false, true));
    }
}
