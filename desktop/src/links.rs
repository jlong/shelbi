//! A link clicked in Markdown (a task body, a document): a document in the
//! project's docs (`docs:Plans/foo.md`, or a path such as `../Guides/setup.md`
//! from the document it's in) opens in the window's Documentation
//! ([`OpenDocLink`], which the window handles as the palette's docs result:
//! `CommandKind::OpenDoc`); a path out of the docs opens nothing and says so
//! ([`RefusedDocLink`]); a URL opens in the browser.

use gpui::{App, Window};
use shelbi_app::docs_document::LinkTarget;
use shelbi_state::tailnet::ssh::ApprovalLink;

/// Open the document at `path` (docs-relative) in this window's Documentation.
#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = shelbi_links, no_json)]
pub struct OpenDocLink {
    pub path: String,
}

/// Link `url` led out of the project's docs, so it wasn't opened: the window
/// says so.
#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = shelbi_links, no_json)]
pub struct RefusedDocLink {
    pub url: String,
}

/// Open `url`, clicked in Markdown that isn't a document (a task body): a
/// path is a document from the docs' root.
pub fn open(url: &str, window: &mut Window, cx: &mut App) {
    open_from(url, None, window, cx)
}

/// Open `url`, clicked in document `from` (docs-relative), as
/// [`shelbi_app::docs_document::link_target`] reads it: a document in the
/// Documentation, a URL in the browser.
pub fn open_from(url: &str, from: Option<&str>, window: &mut Window, cx: &mut App) {
    match shelbi_app::docs_document::link_target(url, from) {
        Some(LinkTarget::Doc(path)) => window.dispatch_action(Box::new(OpenDocLink { path }), cx),
        Some(LinkTarget::External(url)) => cx.open_url(&url),
        Some(LinkTarget::Outside(url)) => window.dispatch_action(Box::new(RefusedDocLink { url }), cx),
        None => {}
    }
}

/// Open the page where a sign-in is approved, if that is still what `link` is.
pub fn open_approval(link: &ApprovalLink, cx: &App) {
    match link.to_open() {
        Some(url) => cx.open_url(url),
        None => tracing::warn!("a link to approve a sign-in isn't Tailscale's, so it wasn't opened"),
    }
}

/// `link` as one from a file, which nothing checked.
#[cfg(any(test, feature = "visual-check"))]
pub fn staged_approval(link: &str) -> ApprovalLink {
    serde_json::from_value(link.into()).expect("any text")
}
