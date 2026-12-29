//! A document's table of contents (`docs-table-of-contents`): its headings
//! under the title, and which documents show them.
//!
//! [`headings`] reads the outline from the same rows the editor draws
//! ([`Doc`]), so a `#` in a code block is never an entry and an entry's text
//! is what the document shows. The document's title, its first `#` heading, is
//! no part of it.
//!
//! A document shows its contents by [`shown_by_default`] of how many headings
//! it has now, until the user shows or hides them. [`ContentsShown`] keeps
//! those choices, per project and document, for as long as the app runs: it is
//! never saved.

use std::collections::{BTreeMap, HashMap};

use crate::docs_sub::DocsMove;
use crate::docs_tree_edit as edit;
use crate::markdown_edit::{Doc, Row, RowKind};
use crate::source::ProjectKey;

/// How many headings under its title a document has to have to show its
/// contents by default.
pub const SHOWN_FROM: usize = 8;

/// Whether a document with `count` headings under its title shows its contents
/// when the user hasn't said.
pub fn shown_by_default(count: usize) -> bool {
    count >= SHOWN_FROM
}

/// One entry of a document's contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    /// What it says, its Markdown read (an image is its alt text).
    pub text: String,
    /// How many headings it is under, the title aside. One that skips a level
    /// (`####` right under `##`) is one step in.
    pub depth: usize,
    /// Where its text starts in the source.
    pub source: usize,
}

/// The headings of `doc`, which is `text` read, in order, without the title.
/// One with no text yet is left out.
pub fn headings(doc: &Doc, text: &str) -> Vec<Heading> {
    let start = frontmatter_end(text);
    let mut titled = false;
    // The levels of the headings the next one may be under.
    let mut over: Vec<u8> = Vec::new();
    let mut out = Vec::new();
    for row in doc.rows.iter().filter(|r| r.lines.start >= start) {
        let RowKind::Heading(level) = row.kind else {
            continue;
        };
        let text = label(row);
        if text.is_empty() {
            continue;
        }
        if level == 1 && !std::mem::replace(&mut titled, true) {
            continue;
        }
        while over.last().is_some_and(|l| *l >= level) {
            over.pop();
        }
        out.push(Heading {
            text,
            depth: over.len(),
            source: row.snap(row.content_start),
        });
        over.push(level);
    }
    out
}

/// What `row` shows, on one line, its images as their alt text.
fn label(row: &Row) -> String {
    let mut out = String::new();
    let mut at = 0;
    for image in &row.images {
        let from = row.display_of(image.source.start).max(at);
        let to = row.display_of(image.source.end).max(from);
        out.push_str(&row.display[at..from]);
        out.push_str(&image.alt);
        at = to;
    }
    out.push_str(&row.display[at..]);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where `text` starts past a leading frontmatter block, whose lines the
/// editor's rows would otherwise read as Markdown (a key over the closing
/// `---` is a heading to them).
fn frontmatter_end(text: &str) -> usize {
    let mut at = 0;
    for (n, line) in text.split_inclusive('\n').enumerate() {
        at += line.len();
        match (n, line.trim() == "---") {
            (0, false) => return 0,
            (0, true) => {}
            (_, true) => return at,
            (_, false) => {}
        }
    }
    0
}

/// The documents whose contents the user showed or hid since the app started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContentsShown {
    projects: HashMap<ProjectKey, BTreeMap<String, bool>>,
}

impl ContentsShown {
    /// What the user chose for the document at `path`, if they did.
    pub fn get(&self, project: &ProjectKey, path: &str) -> Option<bool> {
        self.projects.get(project)?.get(path).copied()
    }

    pub fn set(&mut self, project: &ProjectKey, path: &str, shown: bool) {
        self.projects.entry(project.clone()).or_default().insert(path.to_string(), shown);
    }

    /// Documents or folders are somewhere else now: the choices go with them.
    /// The same moves again change nothing (every window of a project hears of
    /// them).
    pub fn follow(&mut self, project: &ProjectKey, moves: &[DocsMove]) {
        let Some(paths) = self.projects.get_mut(project) else {
            return;
        };
        let moved: Vec<(String, String)> =
            paths.keys().filter_map(|p| Some((p.clone(), edit::followed(p, moves)?))).collect();
        // All out before any goes in: two documents may have traded names.
        let shown: Vec<(String, bool)> =
            moved.into_iter().filter_map(|(from, to)| Some((to, paths.remove(&from)?))).collect();
        paths.extend(shown);
    }

    /// Forget the choices for `path` and everything in it, which was deleted,
    /// and hand them over for [`Self::put_back`].
    pub fn take(&mut self, project: &ProjectKey, path: &str) -> Vec<(String, bool)> {
        let Some(paths) = self.projects.get_mut(project) else {
            return Vec::new();
        };
        let inside = format!("{path}/");
        let gone: Vec<String> = paths.keys().filter(|p| *p == path || p.starts_with(&inside)).cloned().collect();
        gone.into_iter().filter_map(|p| paths.remove_entry(&p)).collect()
    }

    /// The delete that [took](Self::take) `shown` was undone.
    pub fn put_back(&mut self, project: &ProjectKey, shown: Vec<(String, bool)>) {
        if !shown.is_empty() {
            self.projects.entry(project.clone()).or_default().extend(shown);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<(usize, String)> {
        headings(&Doc::parse(text), text).into_iter().map(|h| (h.depth, h.text)).collect()
    }

    fn entries(want: &[(usize, &str)]) -> Vec<(usize, String)> {
        want.iter().map(|(d, t)| (*d, t.to_string())).collect()
    }

    #[test]
    fn headings_nest_in_order_without_the_title() {
        let text = "# Title\n\n## Overview\n\n## Configuration\n\n### Remote hosts\n\n#### Keys\n\n## Last\n";
        assert_eq!(
            read(text),
            entries(&[(0, "Overview"), (0, "Configuration"), (1, "Remote hosts"), (2, "Keys"), (0, "Last")])
        );
    }

    #[test]
    fn every_level_counts_and_a_skipped_one_is_a_single_step() {
        assert_eq!(
            read("# T\n\n## A\n\n#### B\n\n### C\n\n###### D\n\n# Part two\n\n## E\n"),
            entries(&[(0, "A"), (1, "B"), (1, "C"), (2, "D"), (0, "Part two"), (1, "E")])
        );
    }

    #[test]
    fn only_the_first_h1_is_the_title_wherever_it_is() {
        assert_eq!(read("## Before\n\n# Title\n\n## After\n"), entries(&[(0, "Before"), (0, "After")]));
        assert_eq!(read("Title\n=====\n\nSection\n-------\n"), entries(&[(0, "Section")]));
        assert_eq!(read("## No\n\n### Title\n"), entries(&[(0, "No"), (1, "Title")]));
        assert_eq!(read("Just text.\n"), []);
    }

    #[test]
    fn code_frontmatter_and_empty_headings_are_not_entries() {
        assert_eq!(read("# T\n\n```sh\n# a comment\n## another\n```\n\n## Real\n\n## \n"), entries(&[(0, "Real")]));
        assert_eq!(read("---\n# note\nowner: john\n---\n# T\n\n## Real\n"), entries(&[(0, "Real")]));
        // A rule at the top that opens no frontmatter.
        assert_eq!(read("---\n\n# T\n\n## Real\n"), entries(&[(0, "Real")]));
    }

    #[test]
    fn an_entry_says_what_the_heading_shows() {
        let text = "# T\n\n## The **bold** `code` and [a link](https://x.dev)\n\n## ![Logo](logo.png) Shelbi\n";
        assert_eq!(read(text), entries(&[(0, "The bold code and a link"), (0, "Logo Shelbi")]));
    }

    #[test]
    fn an_entry_knows_where_its_text_starts() {
        let text = "# T\n\n## Same\n\n## Same\n";
        let at: Vec<usize> = headings(&Doc::parse(text), text).iter().map(|h| h.source).collect();
        assert_eq!(at, [text.find("Same").unwrap(), text.rfind("Same").unwrap()]);
    }

    #[test]
    fn eight_headings_show_it_by_default_and_seven_dont() {
        assert!(!shown_by_default(0) && !shown_by_default(7));
        assert!(shown_by_default(8) && shown_by_default(30));
    }

    fn step(from: &str, to: &str) -> DocsMove {
        DocsMove { from: from.into(), to: to.into() }
    }

    #[test]
    fn a_choice_is_one_projects_one_document() {
        let (here, far) = (ProjectKey::local("app"), ProjectKey::remote("devbox", "app"));
        let mut shown = ContentsShown::default();
        shown.set(&here, "README.md", true);
        shown.set(&here, "Plans/a.md", false);
        assert_eq!(shown.get(&here, "README.md"), Some(true));
        assert_eq!(shown.get(&here, "Plans/a.md"), Some(false));
        assert_eq!(shown.get(&here, "Plans/b.md"), None);
        assert_eq!(shown.get(&far, "README.md"), None);
        assert_eq!(shown.get(&ProjectKey::local("other"), "README.md"), None);
    }

    #[test]
    fn a_choice_follows_its_document() {
        let app = ProjectKey::local("app");
        let mut shown = ContentsShown::default();
        shown.set(&app, "Plans/a.md", true);
        shown.set(&app, "b.md", false);
        for _ in 0..2 {
            shown.follow(&app, &[step("Plans", "Old"), step("b.md", "c.md")]);
            assert_eq!(shown.get(&app, "Old/a.md"), Some(true));
            assert_eq!(shown.get(&app, "c.md"), Some(false));
            assert_eq!(shown.get(&app, "Plans/a.md").or(shown.get(&app, "b.md")), None);
        }
    }

    #[test]
    fn a_deleted_documents_choice_goes_and_undo_brings_it_back() {
        let app = ProjectKey::local("app");
        let mut shown = ContentsShown::default();
        for path in ["Plans/a.md", "Plans/In/b.md", "Plans.md"] {
            shown.set(&app, path, true);
        }
        let gone = shown.take(&app, "Plans");
        assert_eq!(shown.get(&app, "Plans/a.md").or(shown.get(&app, "Plans/In/b.md")), None);
        assert_eq!(shown.get(&app, "Plans.md"), Some(true));
        shown.put_back(&app, gone);
        assert_eq!(shown.get(&app, "Plans/In/b.md"), Some(true));
    }
}
