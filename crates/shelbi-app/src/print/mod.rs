//! Print (`print-documents`): what the focused part of a window can print,
//! and the page a printer gets for it. The desktop app runs it (File ▸
//! Print…, ⌘P, the palette, a document's and an issue's menus); the TUI,
//! being a terminal, never lists it.
//!
//! - **What prints** ([`target`]): the document the Documentation shows
//!   (its unsaved edits too), the issue the task pane shows, the result card
//!   of a result issue, and the Changelog's entry at the top of the view.
//!   A terminal, the board, a diff, Settings and every other view print
//!   nothing, and neither does a split's pane that isn't the page's own
//!   view. An `.html` file the app lists (a Changelog attachment) prints
//!   from its own menu.
//! - **The page** ([`page::build`]): one self-contained HTML document built
//!   from a [`PrintDoc`]: a title and the issue's details over the body (the
//!   Markdown rendered by [`markdown`], or an HTML file), then any sections
//!   (an issue's comments). Its images are inlined from what the caller
//!   fetched ([`image_links`]); one that couldn't be had prints its alt
//!   text.
//! - **Untrusted content** ([`sanitize`]): an issue body or an HTML file can
//!   come from anyone, so everything in the page's body passes one
//!   allowlist, and the page's policy refuses every load and script.
//! - **Without a print panel** ([`spool`]): where the app has no native print
//!   operation, the page is written to a private temporary file that the
//!   browser opens, and the page opens the browser's print dialog.

pub mod markdown;
pub mod page;
pub mod sanitize;
pub mod spool;

#[cfg(test)]
mod tests;

pub use page::{build, Mode};
pub use sanitize::{Embedded, Images};

/// What a page holds: a title and details over a body, then sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintDoc {
    /// The page's title (the print job's name, the `<title>`), shown over
    /// the body when [`Self::heading`] says so. Empty for an HTML file: its
    /// own `<title>` names the job.
    pub title: String,
    /// Whether the title is drawn over the body (a document that opens with
    /// its own `# Title` doesn't repeat it).
    pub heading: bool,
    /// The line under the title: an issue's number, status, assignee and
    /// date, joined with ` · `.
    pub details: Vec<String>,
    /// An issue's labels, as chips under the details.
    pub labels: Vec<String>,
    pub body: Body,
    /// What follows the body (an issue's comments).
    pub sections: Vec<Section>,
}

/// A page's body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Markdown(String),
    /// An HTML file, rendered (and sanitized).
    Html(String),
}

/// A titled run of entries after the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub entries: Vec<SectionEntry>,
}

/// One entry of a section: who and when, then its Markdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionEntry {
    pub byline: String,
    pub markdown: String,
}

impl PrintDoc {
    /// A Markdown document named `title`: the title is drawn only when the
    /// Markdown doesn't open with its own level-one heading.
    pub fn markdown(title: impl Into<String>, markdown: impl Into<String>) -> Self {
        let markdown = markdown.into();
        PrintDoc {
            title: title.into(),
            heading: !markdown::starts_with_title(&markdown),
            details: Vec::new(),
            labels: Vec::new(),
            body: Body::Markdown(markdown),
            sections: Vec::new(),
        }
    }

    /// An HTML file, rendered. `name` (the file's name) names the job when
    /// the file has no `<title>`; nothing is drawn over it.
    pub fn html(name: impl Into<String>, html: impl Into<String>) -> Self {
        let html = html.into();
        let title = sanitize::sanitize(&html, sanitize::Flavor::Document, &Images::new())
            .title
            .unwrap_or_else(|| name.into());
        PrintDoc {
            title,
            heading: false,
            details: Vec::new(),
            labels: Vec::new(),
            body: Body::Html(html),
            sections: Vec::new(),
        }
    }

    /// An issue: its title always drawn, its details and labels under it.
    pub fn issue(title: impl Into<String>, details: Vec<String>, labels: Vec<String>, body: impl Into<String>) -> Self {
        PrintDoc {
            title: title.into(),
            heading: true,
            details,
            labels,
            body: Body::Markdown(body.into()),
            sections: Vec::new(),
        }
    }
}

/// Every image link the page for `doc` shows, each once: what the caller
/// fetches into [`Images`] before [`build`].
pub fn image_links(doc: &PrintDoc) -> Vec<String> {
    let mut out = match &doc.body {
        Body::Markdown(md) => markdown::image_links(md),
        Body::Html(html) => markdown::html_image_links(html),
    };
    for entry in doc.sections.iter().flat_map(|s| &s.entries) {
        for link in markdown::image_links(&entry.markdown) {
            if !out.contains(&link) {
                out.push(link);
            }
        }
    }
    out
}

/// What the focused part of a window shows, as Print reads it. The client
/// describes it; [`target`] says what (if anything) prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// A pane that isn't its page's own view (a shell, an agent, a
    /// simulator, a split's load menu), or a shell tab.
    Pane,
    /// No project's view: the launch screen, a New tab, Settings.
    Nothing,
    /// The Documentation, with the title of the document it shows (`None`:
    /// none open, still loading, or its set-up screen).
    Docs(Option<String>),
    /// The task pane, showing this issue (over the board, a review or a
    /// workspace).
    Issue { id: String, title: String },
    /// A result issue's card.
    Result { id: String, title: String },
    /// The Changelog, with the title of the entry at the top of the view
    /// (`None`: no entries).
    Changelog(Option<String>),
    /// Any other view: the board, a terminal, a diff, Activity, Machines,
    /// Jobs.
    Other,
}

/// What prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrintKind {
    Document,
    Issue,
    Result,
    Entry,
    /// An HTML file.
    Page,
}

impl PrintKind {
    /// The command's title (`Print Document…`).
    pub fn command_title(self) -> &'static str {
        match self {
            PrintKind::Document => "Print Document\u{2026}",
            PrintKind::Issue => "Print Issue\u{2026}",
            PrintKind::Result => "Print Result\u{2026}",
            PrintKind::Entry => "Print Entry\u{2026}",
            PrintKind::Page => "Print Page\u{2026}",
        }
    }
}

/// What Print would print, and what it's called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintTarget {
    pub kind: PrintKind,
    /// The document's, issue's or entry's title, for the palette's subtitle.
    pub name: String,
}

impl PrintTarget {
    /// The palette's line under the command.
    pub fn subtitle(&self) -> String {
        let name = self.name.trim();
        if name.is_empty() {
            "Open the print dialog".to_string()
        } else {
            format!("Open the print dialog for \u{201c}{name}\u{201d}")
        }
    }
}

/// What `shown` prints, or `None` when nothing there is printable.
pub fn target(shown: &Shown) -> Option<PrintTarget> {
    let (kind, name) = match shown {
        Shown::Pane | Shown::Nothing | Shown::Other => return None,
        Shown::Docs(title) => (PrintKind::Document, title.clone()?),
        Shown::Issue { id, title } => (PrintKind::Issue, if title.trim().is_empty() { id.clone() } else { title.clone() }),
        Shown::Result { id, title } => (PrintKind::Result, if title.trim().is_empty() { id.clone() } else { title.clone() }),
        Shown::Changelog(title) => (PrintKind::Entry, title.clone()?),
    };
    Some(PrintTarget { kind, name })
}

/// Whether `name` is an HTML file, by its extension: what gets a Print of
/// its own where the app lists files.
pub fn is_html_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with(".html") || lower.ends_with(".htm") || lower.ends_with(".xhtml")
}

/// The media type of a picture, from its first bytes (and, for SVG, its
/// text): `None` for anything a page doesn't draw.
pub fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    use crate::diff::image::ImageFormat;
    match ImageFormat::sniff(bytes) {
        Some(ImageFormat::Png) => Some("image/png"),
        Some(ImageFormat::Jpeg) => Some("image/jpeg"),
        Some(ImageFormat::Gif) => Some("image/gif"),
        Some(ImageFormat::Webp) => Some("image/webp"),
        Some(ImageFormat::Bmp) => Some("image/bmp"),
        None => {
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
            head.contains("<svg").then_some("image/svg+xml")
        }
    }
}

/// A picture read from `bytes`, when it's one a page draws.
pub fn embedded(bytes: Vec<u8>) -> Option<Embedded> {
    let mime = image_mime(&bytes)?;
    Some(Embedded { mime: mime.to_string(), bytes })
}

/// `YYYY-MM-DD HH:MM UTC` (the task detail's dates) as a page writes a day:
/// `Jan 1, 2027`. Anything else is kept as it is.
pub fn day_label(stamp: &str) -> String {
    let day = stamp.split_whitespace().next().unwrap_or(stamp);
    match chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d") {
        Ok(date) => date.format("%b %-d, %Y").to_string(),
        Err(_) => stamp.trim().to_string(),
    }
}

/// The issue shown in the task pane, as a page: its title (`title`, the
/// pane's title as typed) over its number, status, who has it and when it
/// was last updated, then `body` (the pane's body, unsaved edits too).
pub fn issue_doc(detail: &crate::view::TaskDetailModel, title: &str, body: &str) -> PrintDoc {
    use shelbi_state::TrackerOwner;
    let id = detail.id.trim();
    let number = if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) { format!("#{id}") } else { id.to_string() };
    let status = if detail.status_name.trim().is_empty() { detail.status_label.clone() } else { detail.status_name.clone() };
    let who = match &detail.tracker_owner {
        Some(TrackerOwner::Other(logins) | TrackerOwner::Unknown(logins)) if !logins.is_empty() => {
            Some(format!("Assigned to {}", logins.join(", ")))
        }
        Some(TrackerOwner::Me) => Some("Assigned to you".to_string()),
        _ => detail.assignee.as_ref().filter(|a| !a.trim().is_empty()).map(|a| format!("Assigned to {a}")),
    };
    let mut details = vec![number, status];
    details.extend(who);
    if let Some(pr) = &detail.pr {
        details.push(format!("PR #{}", pr.number));
    }
    details.push(day_label(&detail.updated));
    let title = if title.trim().is_empty() { detail.title.clone() } else { title.to_string() };
    PrintDoc::issue(title, details, Vec::new(), body)
}

/// A result issue's card as a page: its title, then each round's result,
/// newest first as the card shows them, with its outcome and links.
pub fn result_doc(info: &crate::review::result::ResultInfo) -> PrintDoc {
    let mut rounds: Vec<&crate::source::answers::ResultRound> = info.rounds.iter().collect();
    rounds.sort_by_key(|r| std::cmp::Reverse(r.round));
    let latest = rounds.first();
    let details = latest.map_or_else(Vec::new, |r| {
        vec![info.task_id.clone(), outcome_label(r.outcome).to_string(), r.saved_at.format("%b %-d, %Y").to_string()]
    });
    let body = latest.map(|r| round_markdown(r)).unwrap_or_default();
    let mut doc = PrintDoc::issue(info.title.clone(), details, Vec::new(), body);
    if rounds.len() > 1 {
        doc.sections.push(Section {
            heading: "Earlier rounds".into(),
            entries: rounds[1..]
                .iter()
                .map(|r| SectionEntry {
                    byline: format!(
                        "Round {} \u{b7} {} \u{b7} {}",
                        r.round,
                        outcome_label(r.outcome),
                        r.saved_at.format("%b %-d, %Y")
                    ),
                    markdown: round_markdown(r),
                })
                .collect(),
        });
    }
    doc
}

fn outcome_label(outcome: shelbi_core::ResultOutcome) -> &'static str {
    match outcome {
        shelbi_core::ResultOutcome::Succeeded => "Succeeded",
        shelbi_core::ResultOutcome::Failed => "Failed",
        shelbi_core::ResultOutcome::Partial => "Partial",
    }
}

/// A round's body, then its links as a list.
fn round_markdown(round: &crate::source::answers::ResultRound) -> String {
    let mut out = round.body.trim_end().to_string();
    if !round.links.is_empty() {
        out.push_str("\n\n**Links**\n\n");
        for link in &round.links {
            out.push_str(&format!("- {}\n", link.trim()));
        }
    }
    out
}

/// A Changelog entry as a page: its title over its date and author, then
/// its description and its links.
pub fn entry_doc(entry: &crate::changelog::ChangelogEntryView) -> PrintDoc {
    let mut details = vec![entry.date.format("%b %-d, %Y").to_string()];
    if !entry.author.trim().is_empty() {
        details.push(entry.author.clone());
    }
    let mut body = entry.prose().trim_end().to_string();
    let links: Vec<String> = entry
        .links
        .iter()
        .map(|l| match &l.target {
            crate::changelog::LinkTarget::Url(url) => format!("<{}>", url.trim()),
            crate::changelog::LinkTarget::Issue(id) => format!("Issue {id}"),
            crate::changelog::LinkTarget::Unresolved => l.label.clone(),
        })
        .collect();
    if !links.is_empty() {
        body.push_str("\n\n**Links**\n\n");
        for link in links {
            body.push_str(&format!("- {link}\n"));
        }
    }
    PrintDoc::issue(entry.title.clone(), details, Vec::new(), body)
}

/// Where a picture of the HTML file in `folder` comes from: a relative or
/// absolute path only when it is a file inside the file's own folder (what
/// the file is entitled to show); anything outside is
/// [`Outside`](crate::changelog::ImageSource::Outside). A web picture isn't
/// fetched ([`Unavailable`](crate::changelog::ImageSource::Unavailable)): an
/// HTML file's own tracking pixel would report the print. Each prints its
/// alt text instead.
pub fn file_image(folder: &std::path::Path, url: &str) -> crate::changelog::ImageSource {
    use crate::changelog::ImageSource;
    let source = match crate::changelog::resolve_image(Some(folder), url) {
        ImageSource::Web(_) => return ImageSource::Unavailable,
        other => other,
    };
    let ImageSource::File(path) = &source else {
        return source;
    };
    match (path.canonicalize(), folder.canonicalize()) {
        (Ok(path), Ok(folder)) if path.starts_with(&folder) => ImageSource::File(path),
        _ => ImageSource::Outside,
    }
}
