//! The docs' images: where a document keeps them, which ones it shows, and
//! pointing its links at them when it or they move. Shelbi's own code.
//!
//! A document's own images are in the [`FOLDER`] folder beside it
//! (`Plans/images/board.png` for `Plans/auth.md`), which it shares with the
//! other documents of its folder, and are linked by a path relative to the
//! document (`![Board](images/board.png)`). An image kept anywhere else is
//! linked just as well, but it belongs to no document: nothing here moves or
//! deletes it.
//!
//! A link is read as the apps read it: against the document's folder, or
//! failing that against the docs' root.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;

use crate::relink::{self, decode, destinations, encode, folder, resolve};

/// The folder beside a document that its images are in.
pub const FOLDER: &str = "images";

/// The extensions of the files treated as images.
const EXTENSIONS: &[&str] =
    &["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "tif", "tiff", "avif", "heic", "ico"];

/// Whether `path` names an image, by its extension.
pub fn is_image(path: &str) -> bool {
    let name = relink::file_name(path);
    name.rsplit_once('.').is_some_and(|(_, ext)| EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// The folder the images of the document at `doc` are in, docs-relative.
pub fn folder_of(doc: &str) -> String {
    match folder(doc) {
        "" => FOLDER.to_string(),
        dir => format!("{dir}/{FOLDER}"),
    }
}

/// Whether the image at `image` is one of the document's own.
pub fn is_own(doc: &str, image: &str) -> bool {
    image.strip_prefix(&folder_of(doc)).is_some_and(|rest| rest.starts_with('/'))
}

/// Whether the folder `dir` is there only for the images of the documents
/// beside it, so a list of folders and documents has nothing to show for it.
pub fn is_images_folder(dir: &Path) -> bool {
    if dir.file_name().is_none_or(|n| n != FOLDER) {
        return false;
    }
    let mut images = false;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if name.ends_with(".md") || entry.file_type().is_ok_and(|k| k.is_dir()) {
            return false;
        }
        images |= is_image(&name);
    }
    images
}

/// Every image under `root`, docs-relative, those in hidden folders aside.
pub fn files(root: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() && is_image(&name) {
                if let Ok(rel) = entry.path().strip_prefix(root) {
                    out.insert(crate::fs::paths::rel_to_slash(rel));
                }
            }
        }
    }
    out
}

/// The images among `files` that `content`, the document at `doc`, shows or
/// links to.
pub fn used(content: &str, doc: &str, files: &BTreeSet<String>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    relink::rewrite(content, |line| {
        let code = relink::code_spans(line);
        for link in links(line).into_iter().filter(|l| !code.iter().any(|c| c.contains(&l.start))) {
            out.extend(target(&line[link], doc, files));
        }
        Vec::new()
    });
    // A name with a space in it can be written in ways that aren't quite a
    // link, and that an app may show all the same.
    out.extend(files.iter().filter(|f| relink::file_name(f).contains(' ') && content.contains(relink::file_name(f))).cloned());
    out
}

/// Where a document's links to images pointed, and where they should.
pub struct Repoint<'a> {
    /// Where the document was when its links were right, and the images there
    /// were then.
    pub was: &'a str,
    pub had: &'a BTreeSet<String>,
    /// Where the document is, and the images there are.
    pub doc: &'a str,
    pub has: &'a BTreeSet<String>,
}

/// `content` with each link to an image pointing where `now` says that image
/// is; `None` when they all do already.
pub fn repoint(content: &str, at: &Repoint<'_>, now: impl Fn(&str) -> String) -> Option<String> {
    relink::rewrite(content, |line| {
        links(line)
            .into_iter()
            .filter_map(|link| {
                let text = &line[link.clone()];
                let wanted = now(&target(text, at.was, at.had)?);
                if target(text, at.doc, at.has).as_ref() == Some(&wanted) {
                    return None;
                }
                let path = path_part(text);
                let to = match path.starts_with('/') {
                    true => format!("/{}", encoded(&wanted)),
                    false => link_from(at.doc, &wanted),
                };
                Some((link.start..link.start + path.len(), to))
            })
            .collect()
    })
}

/// The link from the document at `doc` to the docs' file at `file`: a path
/// relative to the document, escaped for Markdown.
pub fn link_from(doc: &str, file: &str) -> String {
    let from: Vec<&str> = folder(doc).split('/').filter(|p| !p.is_empty()).collect();
    let to: Vec<&str> = folder(file).split('/').filter(|p| !p.is_empty()).collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_string(); from.len() - shared];
    parts.extend(to[shared..].iter().map(|p| encode(p)));
    parts.push(encode(relink::file_name(file)));
    parts.join("/")
}

fn encoded(path: &str) -> String {
    path.split('/').map(encode).collect::<Vec<_>>().join("/")
}

/// The destinations on `line` that can name an image: Markdown links, images
/// and link definitions, and an HTML tag's `src`.
fn links(line: &str) -> Vec<Range<usize>> {
    let mut out = destinations(line);
    for (i, _) in line.match_indices("src=") {
        let start = i + "src=".len();
        let Some(quote) = line[start..].chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            continue;
        };
        if let Some(len) = line[start + 1..].find(quote) {
            out.push(start + 1..start + 1 + len);
        }
    }
    out
}

/// A link's path, without its `#fragment` or `?query`.
fn path_part(link: &str) -> &str {
    link.split(['#', '?']).next().unwrap_or(link)
}

/// The image among `files` that `link` in the document at `doc` names.
fn target(link: &str, doc: &str, files: &BTreeSet<String>) -> Option<String> {
    let path = path_part(link);
    if path.is_empty() || path.split('/').next().is_some_and(|first| first.contains(':')) {
        return None;
    }
    let path = decode(path);
    [folder(doc), ""].into_iter().filter_map(|base| resolve(base, &path)).find(|p| files.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    #[test]
    fn a_documents_own_images_are_beside_it() {
        assert_eq!(folder_of("Plans/auth.md"), "Plans/images");
        assert_eq!(folder_of("README.md"), "images");
        assert!(is_own("Plans/auth.md", "Plans/images/a.png"));
        assert!(!is_own("Plans/auth.md", "images/a.png") && !is_own("Plans/auth.md", "Plans/images-old/a.png"));
    }

    #[test]
    fn every_way_to_show_an_image_counts_as_using_it() {
        let files = set(&["Plans/images/a.png", "Plans/images/b (1).png", "images/top.png", "Plans/images/my shot.png"]);
        let uses = |text: &str| used(text, "Plans/x.md", &files);
        let a = set(&["Plans/images/a.png"]);
        for text in [
            "![A](images/a.png)",
            "![A](./images/a.png \"Title\")",
            "[![A](images/a.png)](https://x.dev)",
            "![A][a]\n\n[a]: images/a.png\n",
            "<img alt=\"A\" src=\"images/a.png\">",
            "[A](/Plans/images/a.png)",
            "![A](../Plans/images/a.png?raw=1#x)",
        ] {
            assert_eq!(uses(text), a, "{text}");
        }
        assert_eq!(uses("![B](images/b%20%281%29.png)"), set(&["Plans/images/b (1).png"]));
        assert_eq!(uses("![S](images/my shot.png)"), set(&["Plans/images/my shot.png"]));
        // Not beside the document: the docs' root has it.
        assert_eq!(uses("![T](images/top.png)"), set(&["images/top.png"]));
        for text in ["![A](images/gone.png)", "![A](https://x.dev/images/a.png)", "`![A](images/a.png)`", "```\n![A](images/a.png)\n```\n"] {
            assert_eq!(uses(text), set(&[]), "{text}");
        }
    }

    #[test]
    fn links_are_repointed_from_where_the_document_is_now() {
        let had = set(&["Plans/images/a.png", "images/top.png"]);
        let moved = |text: &str, doc: &str, now: &dyn Fn(&str) -> String, has: &BTreeSet<String>| {
            repoint(text, &Repoint { was: "Plans/x.md", had: &had, doc, has }, now)
        };
        let same = |p: &str| p.to_string();
        let text = "![A](images/a.png \"t\") `![A](images/a.png)` <img src='images/a.png'> [b](b.md)\n";
        assert_eq!(
            moved(text, "Archive/2026/x.md", &same, &had).unwrap(),
            "![A](../../Plans/images/a.png \"t\") `![A](images/a.png)` <img src='../../Plans/images/a.png'> [b](b.md)\n"
        );
        // Still right where it is: left as written.
        assert_eq!(moved("![T](images/top.png)", "Archive/x.md", &same, &had), None);
        assert_eq!(moved(text, "Plans/y.md", &same, &had), None);
        let renamed = |p: &str| p.replace("Plans/images/a.png", "Archive/images/a 2.png");
        let has = set(&["Archive/images/a 2.png", "images/top.png"]);
        assert_eq!(
            moved("![A](images/a.png#x) [A](/Plans/images/a.png)", "Archive/x.md", &renamed, &has).unwrap(),
            "![A](images/a%202.png#x) [A](/Archive/images/a%202.png)"
        );
    }
}
