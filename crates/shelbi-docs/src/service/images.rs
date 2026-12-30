//! The service's care for the images documents show ([`crate::images`]):
//! adding one, and keeping them right when a document is moved, copied or
//! removed.
//!
//! - **Moved** to another folder, a document takes its own images along (a
//!   copy, when another document shows one too), and every link to an image
//!   that isn't where it was is pointed at it.
//! - **Copied** to another folder, it gets copies of its own images.
//! - **Removed**, it takes its own images with it, but never one another
//!   document shows. A removed folder's images that a document outside it
//!   shows go to that document.
//!
//! An image that can't be moved or copied stays, and is linked where it is.

use std::collections::BTreeMap;

use super::*;
use crate::images::{self, Repoint};

/// The docs' images and the documents that show them, read before a change.
#[derive(Default)]
pub(super) struct Shown {
    files: BTreeSet<String>,
    by_doc: BTreeMap<String, BTreeSet<String>>,
    /// Those a held document's versions show. The one that isn't in its file
    /// may be the one that's kept.
    held: BTreeSet<String>,
}

impl Shown {
    fn read(root: &Path, engine: &Engine) -> Self {
        let files = images::files(root);
        if files.is_empty() {
            return Self::default();
        }
        let mut by_doc = BTreeMap::new();
        for doc in relink::documents(root) {
            let Ok(content) = std::fs::read_to_string(root.join(&doc)) else {
                continue;
            };
            let used = images::used(&content, &doc, &files);
            if !used.is_empty() {
                by_doc.insert(doc, used);
            }
        }
        let mut held = BTreeSet::new();
        for c in engine.conflicts() {
            for side in [&c.ours, &c.theirs].into_iter().flatten() {
                held.extend(images::used(side, &c.path, &files));
            }
        }
        Self { files, by_doc, held }
    }

    /// The document's own images that it shows.
    fn own(&self, doc: &str) -> Vec<String> {
        self.by_doc.get(doc).into_iter().flatten().filter(|i| images::is_own(doc, i)).cloned().collect()
    }

    /// Whether a document other than `doc` shows `image`.
    fn by_another(&self, image: &str, doc: &str) -> bool {
        self.held.contains(image) || self.by_doc.iter().any(|(d, used)| d != doc && used.contains(image))
    }
}

/// Where the file at `path` is once `from` is at `to`.
fn moved(path: &str, from: &str, to: &str) -> String {
    match path.strip_prefix(from) {
        Some("") => to.to_string(),
        Some(rest) if rest.starts_with('/') => format!("{to}{rest}"),
        _ => path.to_string(),
    }
}

fn is_in(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// Where the image `bytes` called `name` goes in docs-relative `folder`, and
/// whether it's there already: a name taken by another file gets a number.
fn choose(root: &Path, folder: &str, name: &str, bytes: &[u8]) -> (String, bool) {
    let dir = root.join(folder);
    // Names that differ only in case are one file on some of the machines the
    // docs are synced to.
    let taken: BTreeSet<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let mut n = 1;
    loop {
        let name = if n == 1 { name.to_string() } else { format!("{stem}-{n}{ext}") };
        let path = format!("{folder}/{name}");
        if !taken.contains(&name.to_lowercase()) {
            return (path, false);
        }
        if std::fs::read(dir.join(&name)).is_ok_and(|there| there == bytes) {
            return (path, true);
        }
        n += 1;
    }
}

fn write_image(root: &Path, path: &str, bytes: &[u8]) -> Result<(), OpError> {
    let abs = root.join(path);
    let fail = |e: String| OpError::Failed(format!("writing `{path}`: {e}"));
    if let Some(dir) = abs.parent() {
        std::fs::create_dir_all(dir).map_err(|e| fail(e.to_string()))?;
    }
    crate::fs::paths::write_atomic(&abs, bytes).map_err(|e| fail(e.to_string()))
}

/// Put an image in docs-relative `folder`, answering its path.
fn put_image(root: &Path, folder: &str, name: &str, bytes: &[u8]) -> Result<String, OpError> {
    let (path, there) = choose(root, folder, name, bytes);
    if !there {
        write_image(root, &path, bytes)?;
    }
    Ok(path)
}

/// Delete an image, and the folder it was in when that leaves it empty.
fn delete_image(root: &Path, image: &str) {
    let abs = root.join(image);
    if std::fs::remove_file(&abs).is_ok() {
        if let Some(dir) = abs.parent().filter(|d| *d != root) {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

impl DocsService {
    /// Add an image to the document at `path`: `bytes` are saved among the
    /// document's own images as `name` (with a number when that's taken by
    /// another image), and `embed` makes the document's new text from its text
    /// and the link to the image. Nothing is changed when either fails.
    /// Answers where the document and the image are.
    pub fn attach_image(
        &self,
        path: &str,
        name: &str,
        bytes: &[u8],
        source: ChangeSource,
        embed: impl FnOnce(&str, &str) -> Result<String, OpError>,
    ) -> Result<(Saved, String), OpError> {
        let abs = self.resolve_path(path)?;
        let root = &self.shared.root;
        let path = slashed(root, &abs);
        self.shared.mutate(source, |engine| {
            let content = read_existing(&abs, &path)?;
            if !path.ends_with(".md") {
                return Err(OpError::Invalid(format!("`{path}` isn't a document")));
            }
            let (image, there) = choose(root, &images::folder_of(&path), name, bytes);
            let next = embed(&content, &images::link_from(&path, &image))?;
            if !there {
                write_image(root, &image, bytes)?;
            }
            match self.shared.save(engine, &path, &next, Save::Replace, source) {
                Ok((saved, moves)) => Ok(((saved, image), moves)),
                Err(e) => {
                    if !there {
                        delete_image(root, &image);
                    }
                    Err(e)
                }
            }
        })
    }
}

impl Shared {
    /// Read before a document or folder is moved, copied or removed.
    pub(super) fn shown_images(&self, engine: &Engine) -> Shown {
        Shown::read(&self.root, engine)
    }

    /// `from` is at `to` now: bring a document's own images along, and point
    /// every link at where its image is.
    pub(super) fn images_after_move(&self, before: &Shown, from: &str, to: &str) {
        let brought = self.bring_images(before, from, to);
        for (old, new) in &brought {
            if old != new && !before.by_another(old, from) {
                delete_image(&self.root, old);
            }
        }
        let docs = before.by_doc.keys().map(|doc| (doc.clone(), moved(doc, from, to))).collect();
        self.repoint_images(before, docs, |doc, image| match brought.get(image) {
            Some(new) if doc == from => new.clone(),
            _ => moved(image, from, to),
        });
    }

    /// `to` is a copy of `from` now: give a document's copy its own images,
    /// and point the copies' links at where their images are.
    pub(super) fn images_after_copy(&self, before: &Shown, from: &str, to: &str) {
        let brought = self.bring_images(before, from, to);
        let docs = before
            .by_doc
            .keys()
            .filter(|doc| *doc == from || is_in(doc, from))
            .map(|doc| (doc.clone(), moved(doc, from, to)))
            .collect();
        self.repoint_images(before, docs, |_, image| match brought.get(image) {
            Some(new) => new.clone(),
            None => moved(image, from, to),
        });
    }

    /// `path` is about to be removed: copy the images in it that a document
    /// outside it shows to that document's own. Answers what
    /// [`Self::images_after_removal`] needs.
    pub(super) fn images_before_removal(&self, before: &Shown, path: &str) -> BTreeMap<String, String> {
        let mut kept = BTreeMap::new();
        for (doc, used) in &before.by_doc {
            // Asked to remove the document's images themselves: they go.
            if is_in(doc, path) || format!("{}/", images::folder_of(doc)).starts_with(&format!("{path}/")) {
                continue;
            }
            for image in used.iter().filter(|i| is_in(i, path)) {
                if kept.contains_key(image) {
                    continue;
                }
                let put = std::fs::read(self.root.join(image))
                    .ok()
                    .and_then(|bytes| put_image(&self.root, &images::folder_of(doc), relink::file_name(image), &bytes).ok());
                if let Some(put) = put {
                    kept.insert(image.clone(), put);
                }
            }
        }
        kept
    }

    /// `path` is gone: its own images go with it, unless another document
    /// shows them, and links to the ones `kept` are pointed at them.
    pub(super) fn images_after_removal(&self, before: &Shown, path: &str, kept: &BTreeMap<String, String>) {
        for image in before.own(path) {
            if !before.by_another(&image, path) {
                delete_image(&self.root, &image);
            }
        }
        if !kept.is_empty() {
            let docs = before.by_doc.keys().filter(|doc| !is_in(doc, path)).map(|doc| (doc.clone(), doc.clone())).collect();
            self.repoint_images(before, docs, |_, image| kept.get(image).cloned().unwrap_or_else(|| image.to_string()));
        }
    }

    /// The own images the document at `path` shows, and what's in them.
    pub(super) fn images_to_trash(&self, before: &Shown, path: &str) -> Vec<(String, Vec<u8>)> {
        before.own(path).into_iter().filter_map(|i| std::fs::read(self.root.join(&i)).ok().map(|bytes| (i, bytes))).collect()
    }

    /// The document at `path` is back: put back its images that are gone,
    /// under another name when another image has taken theirs.
    pub(super) fn restore_images(&self, path: &str, trashed: &[(String, Vec<u8>)]) -> Result<(), OpError> {
        let mut now = BTreeMap::new();
        for (image, bytes) in trashed {
            now.insert(image.clone(), put_image(&self.root, relink::folder(image), relink::file_name(image), bytes)?);
        }
        let before = Shown { files: now.keys().cloned().collect(), ..Shown::default() };
        self.repoint_images(&before, vec![(path.to_string(), path.to_string())], |_, image| {
            now.get(image).cloned().unwrap_or_else(|| image.to_string())
        });
        Ok(())
    }

    /// For a document that went from `from` to another folder, copies of its
    /// own images among those of `to`: where each one was, and is.
    fn bring_images(&self, before: &Shown, from: &str, to: &str) -> BTreeMap<String, String> {
        let folder = images::folder_of(to);
        if folder == images::folder_of(from) || !self.root.join(to).is_file() {
            return BTreeMap::new();
        }
        before
            .own(from)
            .into_iter()
            .filter_map(|image| {
                let bytes = std::fs::read(self.root.join(&image)).ok()?;
                let put = put_image(&self.root, &folder, relink::file_name(&image), &bytes).ok()?;
                Some((image, put))
            })
            .collect()
    }

    /// Point the image links of `docs` (where each was, and is) at where `now`
    /// says each image is, given where the document was. Like
    /// [`Self::relink`], a document that can't be written keeps its links.
    fn repoint_images(&self, before: &Shown, docs: Vec<(String, String)>, now: impl Fn(&str, &str) -> String) {
        if docs.is_empty() {
            return;
        }
        let has = images::files(&self.root);
        for (was, doc) in &docs {
            let abs = self.root.join(doc);
            let at = Repoint { was, had: &before.files, doc, has: &has };
            let next = std::fs::read_to_string(&abs).ok().and_then(|c| images::repoint(&c, &at, |image| now(was, image)));
            if let Some(next) = next {
                let _ = write_file(&abs, &next);
            }
        }
    }
}
