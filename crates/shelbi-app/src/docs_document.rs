//! A document open for editing in place (`docs-desktop-document`): what the
//! hub has, a save on its way, and what to do when the hub says the
//! document changed.
//!
//! The editor's text is the client's; [`DocSync`] only keeps the hub's side
//! of it. Typing restarts a short debounce ([`SAVE_AFTER`]); once it runs
//! out the text goes to the hub as one whole-document write, one at a time.
//! When the hub announces a change to the open document the client reads it
//! again and hands the text to [`DocSync::read`], which tells our own save's
//! echo from someone else's edit: with no unsaved edits of ours the editor
//! takes it in place ([`Read::Reload`]); with some, it is held
//! ([`Read::Elsewhere`]) and nothing saves until the user picks Reload
//! ([`DocSync::take_theirs`]) or Keep mine ([`DocSync::keep_mine`]).
//!
//! Also the toolbar's "Updated by … · 2m ago" line ([`Updated`]), from the
//! document's last commit or a change seen since, and where the document's
//! images are read from ([`ImageBase`]).

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::changelog::ImageSource;
use crate::docs::{Author, DocsCommit};
use crate::far_files::{FarFile, FileRef};
use crate::source::ProjectKey;

/// How long the typing has to pause before the document saves.
pub const SAVE_AFTER: Duration = Duration::from_millis(600);

/// What [`DocSync::read`] makes of the hub's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// Nothing to do: the editor already shows it, or it is our own save
    /// coming back.
    Same,
    /// Someone else changed it and we have no unsaved edits: show this.
    Reload(String),
    /// Someone else changed it while we have unsaved edits: the
    /// changed-elsewhere bar asks which to keep.
    Elsewhere,
}

/// The hub's side of one open document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocSync {
    path: String,
    /// The text the hub has, as far as we know: the last read, or the last
    /// save that landed.
    base: String,
    /// A save on its way: the text it sends.
    sending: Option<String>,
    /// When the editor last changed while it differs from `base`: the
    /// debounce runs from here.
    edited_at: Option<Instant>,
    /// The hub's text changed elsewhere while we had unsaved edits: theirs,
    /// held until the user picks.
    elsewhere: Option<String>,
    /// Why the last save failed.
    error: Option<String>,
}

impl DocSync {
    /// `path` just read from the hub as `text`.
    pub fn new(path: impl Into<String>, text: impl Into<String>) -> Self {
        DocSync {
            path: path.into(),
            base: text.into(),
            sending: None,
            edited_at: None,
            elsewhere: None,
            error: None,
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// The text the hub has, as far as we know.
    pub fn base(&self) -> &str {
        &self.base
    }

    /// The document moved (a rename in the tree, or its title renamed its
    /// file): the same text, at `path` now.
    pub fn moved_to(&mut self, path: impl Into<String>) {
        self.path = path.into();
    }

    /// Send `text` again though the hub has it, as an edit that is finished:
    /// a title typed a moment ago names its file now. None while a save is on
    /// its way or the changed-elsewhere bar waits.
    pub fn finish(&mut self, text: &str) -> Option<String> {
        if self.sending.is_some() || self.elsewhere.is_some() {
            return None;
        }
        self.sending = Some(text.to_string());
        self.sending.clone()
    }

    /// Whether `text` (the editor's) has edits the hub doesn't have yet.
    pub fn is_dirty(&self, text: &str) -> bool {
        text != self.base
    }

    /// A save is on its way.
    pub fn is_saving(&self) -> bool {
        self.sending.is_some()
    }

    /// The changed-elsewhere bar shows.
    pub fn changed_elsewhere(&self) -> bool {
        self.elsewhere.is_some()
    }

    /// Why the last save failed, until one lands.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The editor's text is now `text`: (re)start the debounce, or stop it
    /// when the edits were undone back to what the hub has.
    pub fn edited(&mut self, text: &str, now: Instant) {
        self.edited_at = (text != self.base).then_some(now);
    }

    /// When the next save is due, if one is waiting.
    pub fn due_at(&self) -> Option<Instant> {
        if self.sending.is_some() || self.elsewhere.is_some() {
            return None;
        }
        self.edited_at.map(|at| at + SAVE_AFTER)
    }

    /// The save due at `now` for the editor's `text` (or at once with
    /// `flush`: ⌘S, leaving the document): the text to send, which is then
    /// on its way. None while one is already on its way, while the
    /// changed-elsewhere bar waits, or when there is nothing new.
    pub fn take_save(&mut self, text: &str, now: Instant, flush: bool) -> Option<String> {
        if self.sending.is_some() || self.elsewhere.is_some() {
            return None;
        }
        if text == self.base {
            self.edited_at = None;
            return None;
        }
        let at = self.edited_at.get_or_insert(now);
        if !flush && now < *at + SAVE_AFTER {
            return None;
        }
        self.edited_at = None;
        self.sending = Some(text.to_string());
        Some(text.to_string())
    }

    /// The save on its way landed (`Ok`) or was refused. A refused save
    /// waits for the next edit, or a flush, to try again.
    pub fn saved(&mut self, result: Result<(), String>) {
        let Some(sent) = self.sending.take() else {
            return;
        };
        match result {
            Ok(()) => {
                self.base = sent;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    /// The hub's text `theirs`, read after it announced a change to this
    /// document, while the editor shows `ours`.
    pub fn read(&mut self, theirs: String, ours: &str) -> Read {
        if theirs == ours {
            // Whatever happened, both sides agree now.
            if self.sending.as_deref() != Some(theirs.as_str()) {
                self.base = theirs;
            }
            self.elsewhere = None;
            return Read::Same;
        }
        // Our own save coming back (the editor has moved on since), or a
        // read that raced ahead of it: nothing new.
        if self.sending.as_deref() == Some(theirs.as_str()) || theirs == self.base {
            return Read::Same;
        }
        if ours == self.base && self.sending.is_none() {
            self.base = theirs.clone();
            self.edited_at = None;
            return Read::Reload(theirs);
        }
        self.elsewhere = Some(theirs);
        Read::Elsewhere
    }

    /// The bar's Reload: theirs, our edits dropped. The text the editor
    /// takes.
    pub fn take_theirs(&mut self) -> Option<String> {
        let theirs = self.elsewhere.take()?;
        self.base = theirs.clone();
        self.edited_at = None;
        Some(theirs)
    }

    /// The bar's Keep mine: theirs is what the hub has, and ours is an edit
    /// of it, to save at once (a flush). `false` when the bar wasn't up.
    pub fn keep_mine(&mut self, now: Instant) -> bool {
        let Some(theirs) = self.elsewhere.take() else {
            return false;
        };
        self.base = theirs;
        self.edited_at = Some(now);
        true
    }
}

/// Who last changed a document, for the toolbar's line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    You,
    Agent,
    /// A commit's git author, when its hub didn't say (made elsewhere).
    Named(String),
}

/// A document's last change: who and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Updated {
    pub who: Who,
    pub at: DateTime<Utc>,
}

impl Updated {
    /// From the document's last commit.
    pub fn of_commit(c: &DocsCommit) -> Option<Updated> {
        let at = DateTime::parse_from_rfc3339(&c.date).ok()?.with_timezone(&Utc);
        let who = match c.by {
            Some(Author::Person) => Who::You,
            Some(Author::Agent) => Who::Agent,
            None => Who::Named(c.author.clone()),
        };
        Some(Updated { who, at })
    }

    /// From a change the hub announced (`local`, `agent`, `pull`) at `at`:
    /// `None` for a pull, whose commit says who made it.
    pub fn of_change(source: &str, at: DateTime<Utc>) -> Option<Updated> {
        let who = match source {
            "agent" => Who::Agent,
            "local" => Who::You,
            _ => return None,
        };
        Some(Updated { who, at })
    }

    /// `Updated by you · 2m ago`.
    pub fn line(&self, now: DateTime<Utc>) -> String {
        let who = match &self.who {
            Who::You => "you",
            Who::Agent => "an agent",
            Who::Named(name) if name.trim().is_empty() => "someone",
            Who::Named(name) => name.as_str(),
        };
        format!("Updated by {who} · {}", crate::jobs::age_label(self.at, now))
    }
}

/// Where an open document's images (`![alt](src)`) are read from: the docs
/// space's folder on this machine (`None` when the space is on another
/// one, or isn't known yet) and the document's path in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageBase {
    pub root: Option<PathBuf>,
    pub doc: String,
    /// The project, when it's on another machine: its images are copied from
    /// there ([`crate::far_files`]).
    pub far: Option<ProjectKey>,
}

impl ImageBase {
    /// Where image `url` is read from. A web image (`http(s)://`) is fetched
    /// wherever the space is. An absolute path (or `file://` URL) is that
    /// file. A relative one resolves in the docs space as ContextStore's
    /// editor resolves it, against the document's folder (`../` climbing
    /// out of it), or failing that against the space's root, so
    /// `assets/a.png` from `Plans/foo.md` finds `Plans/assets/a.png` or
    /// `assets/a.png`. Percent escapes (`%20`) are read. A file that isn't
    /// there is [`ImageSource::Missing`] (at the document-relative path). On a
    /// far project all of that happens there: the source is
    /// [`ImageSource::Far`]. With neither, it's
    /// [`ImageSource::Unavailable`].
    pub fn source(&self, url: &str) -> ImageSource {
        let url = url.trim();
        if url.starts_with("https://") || url.starts_with("http://") {
            return ImageSource::Web(url.to_string());
        }
        let Some(root) = &self.root else {
            return match &self.far {
                Some(project) => ImageSource::Far(FarFile {
                    project: project.clone(),
                    file: FileRef::DocsImage { doc: self.doc.clone(), url: url.to_string() },
                }),
                None => ImageSource::Unavailable,
            };
        };
        let raw = url.strip_prefix("file://").unwrap_or(url);
        let raw = raw.split(['#', '?']).next().unwrap_or(raw);
        let decoded = percent_decode(raw);
        let path = Path::new(&decoded);
        if decoded.is_empty() {
            return ImageSource::Missing(root.clone());
        }
        if path.is_absolute() {
            return if path.is_file() {
                ImageSource::File(path.to_path_buf())
            } else {
                ImageSource::Missing(path.to_path_buf())
            };
        }
        let folder = Path::new(&self.doc).parent().unwrap_or(Path::new(""));
        let near = normalized(&root.join(folder).join(path));
        if near.is_file() {
            return ImageSource::File(near);
        }
        let top = normalized(&root.join(path));
        if top.is_file() {
            return ImageSource::File(top);
        }
        ImageSource::Missing(near)
    }
}

/// `path` with its `.` and `..` parts worked out (no file system lookups).
pub(crate) fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The URL scheme of a link to a document from anywhere Markdown is
/// shown (a task body): `docs:Plans/foo.md`. New text writes this one.
pub const LINK_SCHEME: &str = "docs:";

/// The scheme such links had before Documentation was called that
/// (`wiki:Plans/foo.md`). Task bodies written then still carry it, so
/// [`link_path`] reads it as [`LINK_SCHEME`].
pub const LEGACY_LINK_SCHEME: &str = "wiki:";

/// The docs-relative path a `docs:` link points at (`docs:Plans/foo.md`,
/// `docs:/Plans/foo.md`, `docs://Plans/foo.md`, or the same under the legacy
/// `wiki:`), or `None` for any other URL. A `#section` is dropped, and
/// percent-escapes (`%20`) are read.
pub fn link_path(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url.strip_prefix(LINK_SCHEME).or_else(|| url.strip_prefix(LEGACY_LINK_SCHEME))?;
    let rest = rest.trim_start_matches('/');
    let rest = rest.split(['#', '?']).next().unwrap_or("");
    let path = percent_decode(rest);
    let path = path.trim_matches('/').to_string();
    (!path.is_empty()).then_some(path)
}

/// Where a link clicked in Markdown goes ([`link_target`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A document in the project's docs, by its docs-relative path: it opens
    /// in the Documentation (which says so when there's no such document).
    Doc(String),
    /// A URL with a scheme (`https:`, `mailto:`), or a bare `www.` one: the
    /// system opens it.
    External(String),
    /// A path that leaves the docs (`../../x.md` from `Plans/a.md`, a
    /// Windows drive path): opened nowhere.
    Outside(String),
}

/// Where link `url`, clicked in document `from` (docs-relative; `None` for
/// Markdown that isn't a document, such as a task body), goes.
///
/// A `docs:` (or legacy `wiki:`) link is its document, and any other URL
/// with a scheme is [`LinkTarget::External`]. A path with no scheme is a
/// document in the same docs: `setup.md` and `../Guides/setup.md` resolve
/// against `from`'s folder (against the docs' root with no `from`), a
/// leading `/` against the root. A `#section` or `?query` is dropped and
/// percent-escapes (`%20`) are read. One that climbs out of the docs is
/// [`LinkTarget::Outside`], so no link opens a file beside them. `None` is a
/// link to nothing to open: `#section` alone (this document), or the root.
pub fn link_target(url: &str, from: Option<&str>) -> Option<LinkTarget> {
    let url = url.trim();
    if let Some(path) = link_path(url) {
        return Some(LinkTarget::Doc(path));
    }
    match scheme_len(url) {
        // `C:\notes\x.md`, `C:/x.md`: a file on this machine, never a document.
        Some(1) => return Some(LinkTarget::Outside(url.to_string())),
        Some(_) => return Some(LinkTarget::External(url.to_string())),
        None => {}
    }
    if url.starts_with("www.") {
        return Some(LinkTarget::External(url.to_string()));
    }
    let raw = url.split(['#', '?']).next().unwrap_or("");
    if raw.is_empty() {
        // `#section`: this document.
        return None;
    }
    let decoded = percent_decode(raw);
    let (base, rel) = match decoded.strip_prefix('/') {
        Some(rel) => ("", rel),
        None => {
            let folder = from.and_then(|f| f.trim_matches('/').rsplit_once('/')).map_or("", |(dir, _)| dir);
            (folder, decoded.as_str())
        }
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(rel.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Some(LinkTarget::Outside(url.to_string()));
                }
            }
            // A name the docs' paths never hold: read as another machine's path.
            p if p.contains(['\\', ':', '\0']) => return Some(LinkTarget::Outside(url.to_string())),
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| LinkTarget::Doc(parts.join("/")))
}

/// The length of `url`'s scheme (`https` in `https://…`), if it starts with
/// one: a letter, then letters, digits, `+`, `-` or `.`, then `:`.
fn scheme_len(url: &str) -> Option<usize> {
    let (scheme, _) = url.split_once(':')?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .then_some(scheme.len())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64, t0: Instant) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn typing_saves_once_it_pauses_and_one_save_at_a_time() {
        let t0 = Instant::now();
        let mut d = DocSync::new("a.md", "# A\n");
        assert_eq!(d.take_save("# A\n", t0, false), None, "nothing new");
        d.edited("# A\nx", t0);
        assert_eq!(d.take_save("# A\nx", at(100, t0), false), None, "still typing");
        d.edited("# A\nxy", at(400, t0));
        assert_eq!(d.due_at(), Some(at(400, t0) + SAVE_AFTER), "each keystroke restarts it");
        assert_eq!(d.take_save("# A\nxy", at(1100, t0), false), Some("# A\nxy".into()));
        assert!(d.is_saving());
        d.edited("# A\nxyz", at(1200, t0));
        assert_eq!(d.take_save("# A\nxyz", at(5000, t0), true), None, "the first is still on its way");
        d.saved(Ok(()));
        assert_eq!(d.base(), "# A\nxy");
        assert!(d.is_dirty("# A\nxyz"));
        assert_eq!(d.take_save("# A\nxyz", at(5000, t0), false), Some("# A\nxyz".into()));
    }

    #[test]
    fn undoing_back_to_the_hubs_text_saves_nothing_and_a_flush_saves_at_once() {
        let t0 = Instant::now();
        let mut d = DocSync::new("a.md", "a");
        d.edited("ab", t0);
        d.edited("a", at(10, t0));
        assert_eq!(d.due_at(), None);
        assert_eq!(d.take_save("a", at(2000, t0), true), None);
        d.edited("abc", at(20, t0));
        assert_eq!(d.take_save("abc", at(30, t0), true), Some("abc".into()), "⌘S doesn't wait");
    }

    #[test]
    fn a_refused_save_is_kept_and_tried_again() {
        let t0 = Instant::now();
        let mut d = DocSync::new("a.md", "a");
        d.edited("ab", t0);
        assert!(d.take_save("ab", at(700, t0), false).is_some());
        d.saved(Err("the file is held".into()));
        assert_eq!(d.error(), Some("the file is held"));
        assert_eq!(d.base(), "a");
        assert_eq!(d.take_save("ab", at(800, t0), true), Some("ab".into()));
        d.saved(Ok(()));
        assert_eq!(d.error(), None);
    }

    #[test]
    fn our_own_saves_echo_changes_nothing() {
        let t0 = Instant::now();
        let mut d = DocSync::new("a.md", "a");
        d.edited("ab", t0);
        d.take_save("ab", at(700, t0), false);
        // The hub announces the write before its answer lands; the editor
        // has moved on.
        assert_eq!(d.read("ab".into(), "abc"), Read::Same);
        // A read that raced ahead of the write.
        assert_eq!(d.read("a".into(), "abc"), Read::Same);
        d.saved(Ok(()));
        assert_eq!(d.read("ab".into(), "abc"), Read::Same);
        assert!(!d.changed_elsewhere());
    }

    #[test]
    fn a_clean_document_takes_an_outside_change_in_place() {
        let mut d = DocSync::new("a.md", "a");
        assert_eq!(d.read("a, by an agent".into(), "a"), Read::Reload("a, by an agent".into()));
        assert_eq!(d.base(), "a, by an agent");
        assert!(!d.is_dirty("a, by an agent"));
    }

    #[test]
    fn a_dirty_document_holds_the_outside_change_for_the_bar() {
        let t0 = Instant::now();
        let mut d = DocSync::new("a.md", "a");
        d.edited("a, mine", t0);
        assert_eq!(d.read("a, theirs".into(), "a, mine"), Read::Elsewhere);
        assert!(d.changed_elsewhere());
        assert_eq!(d.due_at(), None, "nothing saves while the bar asks");
        assert_eq!(d.take_save("a, mine", at(5000, t0), true), None);

        // Reload: theirs.
        let mut reload = d.clone();
        assert_eq!(reload.take_theirs(), Some("a, theirs".into()));
        assert!(!reload.changed_elsewhere());
        assert!(!reload.is_dirty("a, theirs"));

        // Keep mine: saves over theirs at once.
        assert!(d.keep_mine(at(6000, t0)));
        assert_eq!(d.take_save("a, mine", at(6000, t0), true), Some("a, mine".into()));
        assert_eq!(d.base(), "a, theirs");
        d.saved(Ok(()));
        assert_eq!(d.base(), "a, mine");
    }

    #[test]
    fn the_same_text_from_both_sides_clears_the_bar() {
        let t0 = Instant::now();
        let mut d = DocSync::new("a.md", "a");
        d.edited("b", t0);
        assert_eq!(d.read("c".into(), "b"), Read::Elsewhere);
        assert_eq!(d.read("b".into(), "b"), Read::Same);
        assert!(!d.changed_elsewhere());
        assert_eq!(d.base(), "b");
    }

    #[test]
    fn the_updated_line_names_you_an_agent_or_the_commits_author() {
        let now = DateTime::parse_from_rfc3339("2026-11-27T12:10:00Z").unwrap().with_timezone(&Utc);
        let commit = |by, author: &str| DocsCommit {
            sha: "abc".into(),
            author: author.into(),
            date: "2026-11-27T12:00:00Z".into(),
            subject: "Update a.md".into(),
            paths: vec!["a.md".into()],
            by,
        };
        let line = |c: DocsCommit| Updated::of_commit(&c).unwrap().line(now);
        assert_eq!(line(commit(Some(Author::Person), "John")), "Updated by you · 10m ago");
        assert_eq!(line(commit(Some(Author::Agent), "John")), "Updated by an agent · 10m ago");
        assert_eq!(line(commit(None, "Jane Doe")), "Updated by Jane Doe · 10m ago");
        assert_eq!(Updated::of_change("agent", now).unwrap().line(now), "Updated by an agent · just now");
        assert_eq!(Updated::of_change("pull", now), None, "a pull's commit says");
    }

    #[test]
    fn docs_links_name_a_docs_path() {
        assert_eq!(link_path("docs:Plans/foo.md").as_deref(), Some("Plans/foo.md"));
        assert_eq!(link_path("docs:/Plans/foo.md").as_deref(), Some("Plans/foo.md"));
        assert_eq!(link_path("docs://Plans/foo.md#goals").as_deref(), Some("Plans/foo.md"));
        assert_eq!(link_path("docs:Plans/My%20plan.md").as_deref(), Some("Plans/My plan.md"));
        assert_eq!(link_path("docs:"), None);
        // Links written before the rename open the same documents.
        assert_eq!(link_path("wiki:Plans/foo.md").as_deref(), Some("Plans/foo.md"));
        assert_eq!(link_path("wiki://Plans/foo.md#goals").as_deref(), Some("Plans/foo.md"));
        assert_eq!(link_path(" wiki:Plans/My%20plan.md ").as_deref(), Some("Plans/My plan.md"));
        assert_eq!(link_path("wiki:"), None);
        assert_eq!(link_path("https://example.com/wiki:x"), None);
        assert_eq!(link_path("https://example.com/docs:x"), None);
    }

    #[test]
    fn relative_links_resolve_against_the_documents_folder() {
        let doc = |p: &str| Some(LinkTarget::Doc(p.to_string()));
        let from = Some("Plans/auth.md");
        // Up a folder, the same one, a folder down.
        assert_eq!(link_target("../Guides/setup.md", from), doc("Guides/setup.md"));
        assert_eq!(link_target("setup.md", from), doc("Plans/setup.md"));
        assert_eq!(link_target("./setup.md", from), doc("Plans/setup.md"));
        assert_eq!(link_target("Archive/old.md#goals", from), doc("Plans/Archive/old.md"));
        // Escapes are read, a section or query dropped.
        assert_eq!(link_target("My%20plan.md", from), doc("Plans/My plan.md"));
        assert_eq!(link_target("../Guides/Set%20up.md?x=1", from), doc("Guides/Set up.md"));
        // From the root, deeper, and with a leading `/` (the root).
        assert_eq!(link_target("Guides/setup.md", Some("README.md")), doc("Guides/setup.md"));
        assert_eq!(link_target("../../c.md", Some("A/B/C/d.md")), doc("A/c.md"));
        assert_eq!(link_target("/Guides/setup.md", from), doc("Guides/setup.md"));
        // Markdown that isn't a document (a task body): from the root.
        assert_eq!(link_target("Plans/auth.md", None), doc("Plans/auth.md"));
        // `docs:` links don't depend on where they're clicked.
        assert_eq!(link_target("docs:Plans/foo.md", from), doc("Plans/foo.md"));
    }

    #[test]
    fn links_out_of_the_docs_open_nothing_and_urls_open_outside() {
        let outside = |u: &str| Some(LinkTarget::Outside(u.to_string()));
        let from = Some("Plans/auth.md");
        assert_eq!(link_target("../../etc/passwd", from), outside("../../etc/passwd"));
        assert_eq!(link_target("../x.md", Some("README.md")), outside("../x.md"));
        assert_eq!(link_target("..%2F..%2Fx.md", from), outside("..%2F..%2Fx.md"));
        assert_eq!(link_target("/../x.md", from), outside("/../x.md"));
        assert_eq!(link_target("C:\\notes\\x.md", from), outside("C:\\notes\\x.md"));
        assert_eq!(link_target("..\\..\\x.md", from), outside("..\\..\\x.md"));
        // URLs are the system's, as before.
        let ext = |u: &str| Some(LinkTarget::External(u.to_string()));
        assert_eq!(link_target("https://example.com/a.md", from), ext("https://example.com/a.md"));
        assert_eq!(link_target("mailto:a@example.com", from), ext("mailto:a@example.com"));
        assert_eq!(link_target("www.example.com", from), ext("www.example.com"));
        // Nothing to open: this document's section, or the root.
        assert_eq!(link_target("#goals", from), None);
        assert_eq!(link_target("..", from), None);
    }

    /// The examples agents are shipped (the shared preamble, the
    /// `shelbi-docs` skill) go where their text says, clicked or shown.
    #[test]
    fn the_shipped_examples_resolve_as_they_say() {
        let dir = tempfile::tempdir().unwrap();
        let shown = dir.path().join("Plans/images/board.jpg");
        std::fs::create_dir_all(shown.parent().unwrap()).unwrap();
        std::fs::write(&shown, b"jpg").unwrap();
        let from = "Plans/auth.md";
        let base = ImageBase { far: None, root: Some(dir.path().to_path_buf()), doc: from.into() };
        let skill = include_str!("../../../plugins/shelbi-docs/skills/shelbi-docs/SKILL.md");
        for text in [shelbi_state::DEFAULT_SHARED_PREAMBLE, skill] {
            // The path in the text's own `[label](path)`.
            let path = |label: &str| {
                let (_, rest) = text.split_once(&format!("[{label}](")).expect(label);
                rest.split_once(')').unwrap().0
            };
            assert!(text.contains(&format!("In `{from}`")), "{text}");
            assert!(text.contains("Guides/setup.md`") || text.contains("opens Guides/setup.md"), "{text}");
            assert_eq!(link_target(path("Setup"), Some(from)), Some(LinkTarget::Doc("Guides/setup.md".into())));
            assert!(text.contains("Plans/images/board.jpg"), "{text}");
            assert_eq!(base.source(path("Board")), ImageSource::File(shown.clone()));
            // The path they say not to write is refused.
            let out = "../../src/main.rs";
            assert!(text.contains(out), "{text}");
            assert_eq!(link_target(out, Some(from)), Some(LinkTarget::Outside(out.into())));
        }
    }

    #[test]
    fn images_resolve_in_the_docs_space() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        for f in ["Plans/assets/near.png", "assets/top.png", "shared/up.png", "Plans/a b.png", "both.png", "Plans/both.png"] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"png").unwrap();
        }
        let base = ImageBase {
            far: None,
            root: Some(root.clone()),
            doc: "Plans/foo.md".into(),
        };
        let file = |f: &str| ImageSource::File(root.join(f));
        // Against the document's folder first, then the space's root.
        assert_eq!(base.source("assets/near.png"), file("Plans/assets/near.png"));
        assert_eq!(base.source("./assets/near.png"), file("Plans/assets/near.png"));
        assert_eq!(base.source("assets/top.png"), file("assets/top.png"));
        assert_eq!(base.source("both.png"), file("Plans/both.png"));
        assert_eq!(base.source("../shared/up.png"), file("shared/up.png"));
        assert_eq!(base.source("a%20b.png"), file("Plans/a b.png"));
        assert_eq!(base.source("a b.png"), file("Plans/a b.png"));
        // A document at the root.
        let at_root = ImageBase { doc: "README.md".into(), ..base.clone() };
        assert_eq!(at_root.source("both.png"), file("both.png"));
        // Absolute, file:// and web.
        let abs = root.join("assets/top.png");
        assert_eq!(base.source(abs.to_str().unwrap()), ImageSource::File(abs.clone()));
        assert_eq!(base.source(&format!("file://{}", abs.display())), ImageSource::File(abs));
        assert_eq!(base.source(" https://x.dev/a.png "), ImageSource::Web("https://x.dev/a.png".into()));
        // Missing: the path it would have had beside the document.
        assert_eq!(base.source("gone.png"), ImageSource::Missing(root.join("Plans/gone.png")));
        // A space that can't be read from here: only web images.
        let far = ImageBase { root: None, doc: "Plans/foo.md".into(), far: None };
        assert_eq!(far.source("assets/near.png"), ImageSource::Unavailable);
        assert_eq!(far.source("https://x.dev/a.png"), ImageSource::Web("https://x.dev/a.png".into()));
        // Known to be another machine's: asked for there, as written.
        let project = ProjectKey::remote("devbox", "demo");
        let far = ImageBase { far: Some(project.clone()), ..far };
        let file = FileRef::DocsImage { doc: "Plans/foo.md".into(), url: "assets/near.png".into() };
        assert_eq!(far.source(" assets/near.png"), ImageSource::Far(FarFile { project, file }));
        assert_eq!(far.source("https://x.dev/a.png"), ImageSource::Web("https://x.dev/a.png".into()));
    }
}
