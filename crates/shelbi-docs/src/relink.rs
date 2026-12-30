//! Pointing the docs' links at a document's new file name. Shelbi's own code.
//!
//! Three kinds of link name a document's file, and all of them are used in
//! real docs:
//!
//! - Markdown links and link definitions, relative to the document they are in
//!   (`[Auth](../Plans/auth.md#goals)`) or to the docs' root (`/Plans/auth.md`);
//! - `docs:` links (`docs:Plans/auth.md`, and the older `wiki:`), in a Markdown
//!   link or on their own in the text;
//! - `[[auth]]`, by file name alone, or with its folder.
//!
//! Only the file name in a link changes: a rename leaves the document in its
//! folder, so everything before it still holds. Code is left as written.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;

use crate::doc_rename::{closes_fence, opens_fence};

/// A document's rename, as docs-relative paths in one folder.
#[derive(Debug, Clone, Copy)]
pub struct Rename<'a> {
    pub from: &'a str,
    pub to: &'a str,
    /// No other document has `from`'s file name, so `[[name]]` can only have
    /// meant this one.
    pub unique: bool,
}

/// `content` (the document at `doc`) with its links to `rename.from` pointing
/// at `rename.to`; `None` when it has none.
pub fn retarget(content: &str, doc: &str, rename: Rename<'_>) -> Option<String> {
    rewrite(content, |line| {
        let mut edits: Vec<Edit> =
            destinations(line).into_iter().filter_map(|dest| retarget_destination(line, dest, doc, rename)).collect();
        edits.extend(scheme_links(line, rename));
        edits.extend(wiki_links(line, rename));
        edits
    })
}

/// What to put in place of a range of a line.
pub(crate) type Edit = (Range<usize>, String);

/// `content` with the edits `edits_in` makes to each of its lines, those in
/// code aside; `None` when there are none.
pub(crate) fn rewrite(content: &str, mut edits_in: impl FnMut(&str) -> Vec<Edit>) -> Option<String> {
    let mut edits: BTreeMap<usize, (usize, String)> = BTreeMap::new();
    let mut fence: Option<(char, usize)> = None;
    let mut at = 0;
    for raw in content.split_inclusive('\n') {
        let start = at;
        at += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        let trimmed = line.trim();
        match fence {
            Some(open) => {
                if closes_fence(trimmed, open) {
                    fence = None;
                }
                continue;
            }
            None => {
                if let Some(open) = opens_fence(trimmed) {
                    fence = Some(open);
                    continue;
                }
            }
        }
        let code = code_spans(line);
        for (range, text) in edits_in(line) {
            if !code.iter().any(|c| c.start < range.end && range.start < c.end) {
                edits.insert(start + range.start, (start + range.end, text));
            }
        }
    }
    if edits.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(content.len());
    let mut done = 0;
    for (start, (end, text)) in edits {
        if start < done {
            continue;
        }
        out.push_str(&content[done..start]);
        out.push_str(&text);
        done = end;
    }
    out.push_str(&content[done..]);
    Some(out)
}

/// Every Markdown document under `root`, docs-relative, git's and the docs'
/// own settings aside.
pub fn documents(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !name.starts_with('.') {
                    stack.push(path);
                }
            } else if kind.is_file() && name.ends_with(".md") {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(crate::fs::paths::rel_to_slash(rel));
                }
            }
        }
    }
    out.sort();
    out
}

/// `path`'s last part.
pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

pub(crate) fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn stem(path: &str) -> &str {
    let name = file_name(path);
    name.strip_suffix(".md").unwrap_or(name)
}

/// Whether `[[name]]` can only mean `from`, among `docs`.
pub fn is_unique(docs: &[String], from: &str) -> bool {
    !docs.iter().any(|d| d != from && stem(d) == stem(from))
}

/// The inline code on `line`: a run of backticks to the next run as long.
pub(crate) fn code_spans(line: &str) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let run = |from: usize| bytes[from..].iter().take_while(|b| **b == b'`').count();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let open = run(i);
        let mut j = i + open;
        let mut end = None;
        while j < bytes.len() {
            if bytes[j] != b'`' {
                j += 1;
                continue;
            }
            let close = run(j);
            j += close;
            if close == open {
                end = Some(j);
                break;
            }
        }
        match end {
            Some(end) => {
                out.push(i..end);
                i = end;
            }
            None => i += open,
        }
    }
    out
}

/// The destinations of the Markdown links and link definitions on `line`.
pub(crate) fn destinations(line: &str) -> Vec<Range<usize>> {
    let mut starts: Vec<usize> = line.match_indices("](").map(|(i, _)| i + 2).collect();
    let indent = line.len() - line.trim_start().len();
    if line[indent..].starts_with('[') && !line[indent..].starts_with("[[") {
        if let Some(i) = line.find("]:") {
            starts.push(i + 2);
        }
    }
    starts
        .into_iter()
        .filter_map(|from| {
            let start = from + (line[from..].len() - line[from..].trim_start().len());
            let rest = &line[start..];
            if let Some(inner) = rest.strip_prefix('<') {
                return inner.find('>').map(|n| start + 1..start + 1 + n);
            }
            let mut depth = 0usize;
            let mut end = rest.len();
            for (i, c) in rest.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' if depth == 0 => {
                        end = i;
                        break;
                    }
                    ')' => depth -= 1,
                    c if c.is_whitespace() => {
                        end = i;
                        break;
                    }
                    _ => {}
                }
            }
            (end > 0).then_some(start..start + end)
        })
        .collect()
}

fn retarget_destination(line: &str, dest: Range<usize>, doc: &str, rename: Rename<'_>) -> Option<(Range<usize>, String)> {
    let text = &line[dest.clone()];
    let path = text.split(['#', '?']).next().unwrap_or(text);
    // A URL (`docs:` links are found on their own).
    if path.is_empty() || path.split('/').next().is_some_and(|first| first.contains(':')) {
        return None;
    }
    if resolve(folder(doc), &decode(path))? != rename.from {
        return None;
    }
    let start = dest.start + path.rfind('/').map_or(0, |i| i + 1);
    Some((start..dest.start + path.len(), encode(file_name(rename.to))))
}

/// `path` from a document in `folder`, as a docs-relative path; `None` when it
/// leaves the docs.
pub(crate) fn resolve(folder: &str, path: &str) -> Option<String> {
    let (base, path) = match path.strip_prefix('/') {
        Some(rest) => ("", rest),
        None => (folder, path),
    };
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// The `docs:` (and `wiki:`) links on `line` to `rename.from`.
fn scheme_links(line: &str, rename: Rename<'_>) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    for scheme in ["docs:", "wiki:"] {
        for (i, _) in line.match_indices(scheme) {
            if line[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric()) {
                continue;
            }
            let after = &line[i + scheme.len()..];
            let slashes = after.len() - after.trim_start_matches('/').len();
            let rest = &after[slashes..];
            let encoded = rename.from.split('/').map(encode).collect::<Vec<_>>().join("/");
            let Some(written) = [encoded.as_str(), rename.from].into_iter().find(|p| rest.starts_with(p)) else {
                continue;
            };
            // `docs:Plans/auth.md` isn't in `docs:Plans/auth.mdx`.
            if rest[written.len()..].starts_with(|c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '/')) {
                continue;
            }
            let start = i + scheme.len() + slashes;
            let name = start + written.rfind('/').map_or(0, |i| i + 1);
            out.push((name..start + written.len(), encode(file_name(rename.to))));
        }
    }
    out
}

/// The `[[name]]` links on `line` to `rename.from`.
fn wiki_links(line: &str, rename: Rename<'_>) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    for (i, _) in line.match_indices("[[") {
        let start = i + 2;
        let Some(len) = line[start..].find("]]") else {
            continue;
        };
        let target = line[start..start + len].split(['|', '#']).next().unwrap_or("").trim_end();
        let (bare, ext) = match target.strip_suffix(".md") {
            Some(bare) => (bare, ".md"),
            None => (target, ""),
        };
        let from = rename.from.strip_suffix(".md").unwrap_or(rename.from);
        let hit = match bare.contains('/') {
            true => bare.trim_start_matches('/') == from,
            false => rename.unique && bare == stem(rename.from),
        };
        if hit {
            let name = start + target.rfind('/').map_or(0, |i| i + 1);
            out.push((name..start + target.len(), format!("{}{ext}", stem(rename.to))));
        }
    }
    out
}

/// `name` as part of a link's destination.
pub(crate) fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        match c {
            ' ' | '(' | ')' | '<' | '>' | '#' | '?' | '%' => out.push_str(&format!("%{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn decode(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| bytes.get(i + 1..i + 3)).flatten();
        let byte = hex.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match byte {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RENAME: Rename<'static> = Rename {
        from: "Plans/auth.md",
        to: "Plans/sign-in.md",
        unique: true,
    };

    fn after(doc: &str, content: &str) -> String {
        retarget(content, doc, RENAME).unwrap_or_else(|| content.to_string())
    }

    #[test]
    fn markdown_links_follow_from_any_folder() {
        assert_eq!(after("Plans/b.md", "See [a](auth.md)."), "See [a](sign-in.md).");
        assert_eq!(after("Plans/b.md", "[a](./auth.md#goals \"t\")"), "[a](./sign-in.md#goals \"t\")");
        assert_eq!(after("Research/deep/c.md", "[a](../../Plans/auth.md)"), "[a](../../Plans/sign-in.md)");
        assert_eq!(after("README.md", "[a](Plans/auth.md) [b](/Plans/auth.md)"), "[a](Plans/sign-in.md) [b](/Plans/sign-in.md)");
        assert_eq!(after("README.md", "[a]: <Plans/auth.md>\n"), "[a]: <Plans/sign-in.md>\n");
        // Another folder's document of the same name.
        assert_eq!(after("Research/c.md", "[a](auth.md)"), "[a](auth.md)");
        assert_eq!(after("README.md", "[a](https://x.dev/Plans/auth.md)"), "[a](https://x.dev/Plans/auth.md)");
        assert_eq!(after("README.md", "[a](../Plans/auth.md)"), "[a](../Plans/auth.md)", "outside the docs");
    }

    #[test]
    fn docs_links_follow_in_a_link_and_in_the_text() {
        assert_eq!(
            after("Research/c.md", "Plan: docs:Plans/auth.md. [p](docs:/Plans/auth.md#x), wiki:Plans/auth.md"),
            "Plan: docs:Plans/sign-in.md. [p](docs:/Plans/sign-in.md#x), wiki:Plans/sign-in.md"
        );
        assert_eq!(after("c.md", "docs:Plans/auth.mdx mydocs:Plans/auth.md"), "docs:Plans/auth.mdx mydocs:Plans/auth.md");
    }

    #[test]
    fn wiki_links_follow_by_name_or_path() {
        assert_eq!(
            after("c.md", "[[auth]] [[auth|the plan]] [[Plans/auth#goals]] [[auth.md]] [[auth-2]]"),
            "[[sign-in]] [[sign-in|the plan]] [[Plans/sign-in#goals]] [[sign-in.md]] [[auth-2]]"
        );
        // Two documents have the name: which one is meant isn't known.
        let shared = Rename { unique: false, ..RENAME };
        assert_eq!(retarget("[[auth]]", "c.md", shared), None);
    }

    #[test]
    fn code_is_left_as_written() {
        let text = "`[a](Plans/auth.md)` and ``docs:Plans/auth.md``\n\n```md\n[a](Plans/auth.md)\n```\n";
        assert_eq!(retarget(text, "README.md", RENAME), None);
        assert_eq!(after("README.md", "`x` [a](Plans/auth.md) `y`"), "`x` [a](Plans/sign-in.md) `y`");
    }

    #[test]
    fn names_with_spaces_are_escaped_in_links() {
        let rename = Rename {
            from: "My plan.md",
            to: "Our plan (new).md",
            unique: true,
        };
        assert_eq!(
            retarget("[a](My%20plan.md) docs:My%20plan.md [[My plan]] é", "c.md", rename).unwrap(),
            "[a](Our%20plan%20%28new%29.md) docs:Our%20plan%20%28new%29.md [[Our plan (new)]] é"
        );
    }
}
