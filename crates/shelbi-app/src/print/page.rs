//! The page a printer gets: one self-contained HTML document, its pictures
//! inlined, its stylesheet its own, black on white whatever the app's
//! theme.
//!
//! ```text
//! ┌──────────────────────────────────────────────┐
//! │ Board columns scroll smoothly                │  title
//! │ #3190 · In review · Jan 1, 2027              │  details (issues)
//! │ [bug] [desktop]                              │  labels
//! │                                              │
//! │ ## Current Behavior                          │
//! │ Body text in a readable proportional font…   │
//! │ ┌──────────────────────────────────────────┐ │
//! │ │ code, highlighted for light paper, wraps │ │
//! │ └──────────────────────────────────────────┘ │
//! │ Comments                                     │
//! └──────────────────────────────────────────────┘
//! ```
//!
//! Its Content-Security-Policy allows no load at all but the `data:`
//! pictures and fonts in it and its own inline styles, and no script. The
//! one exception is [`Mode::Browser`]: the page a browser opens (where the
//! app has no print panel of its own) carries one script, under a nonce,
//! that opens the browser's print dialog once the page has drawn.
//!
//! The stylesheet keeps a heading with what follows it, a table row, an
//! image and a short code block on one page, repeats a table's header on
//! each page, and wraps long code lines instead of cutting them off.

use super::markdown;
use super::sanitize::{escape_all, sanitize, Flavor, Images};
use super::{Body, PrintDoc};

/// Where the page is going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// The app's own print panel (macOS's web view): no script at all.
    Native,
    /// A browser, where the page opens the print dialog itself: the one
    /// inline script, allowed by this nonce.
    Browser { nonce: String },
}

/// The page for `doc`, its images from `images` by link (what the caller
/// fetched for [`super::image_links`]; any other prints its alt text).
pub fn build(doc: &PrintDoc, images: &Images, mode: &Mode) -> String {
    let (body, file_title) = match &doc.body {
        Body::Markdown(md) => (sanitize(&markdown::to_html(md), Flavor::Fragment, images).html, None),
        Body::Html(html) => {
            let cleaned = sanitize(html, Flavor::Document, images);
            (cleaned.html, cleaned.title)
        }
    };
    let title = if doc.title.trim().is_empty() { file_title.unwrap_or_default() } else { doc.title.clone() };
    let mut out = String::with_capacity(body.len() + STYLE.len() + 1024);
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str(&format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">\n",
        escape_all(&content_security_policy(mode))
    ));
    out.push_str("<meta name=\"color-scheme\" content=\"light only\">\n");
    out.push_str("<meta name=\"referrer\" content=\"no-referrer\">\n");
    out.push_str(&format!("<title>{}</title>\n", escape_all(&title)));
    out.push_str("<style>\n");
    out.push_str(STYLE);
    out.push_str("</style>\n</head>\n<body>\n<main class=\"page\">\n");
    if doc.heading || !doc.details.is_empty() || !doc.labels.is_empty() {
        out.push_str("<header class=\"doc-header\">\n");
        if doc.heading && !title.trim().is_empty() {
            out.push_str(&format!("<h1 class=\"doc-title\">{}</h1>\n", escape_all(&title)));
        }
        let details: Vec<&str> = doc.details.iter().map(|d| d.trim()).filter(|d| !d.is_empty()).collect();
        if !details.is_empty() {
            let line: Vec<String> = details.iter().map(|d| escape_all(d)).collect();
            out.push_str(&format!("<p class=\"details\">{}</p>\n", line.join(" \u{b7} ")));
        }
        if !doc.labels.is_empty() {
            out.push_str("<p class=\"labels\">");
            for label in &doc.labels {
                out.push_str(&format!("<span class=\"label\">{}</span> ", escape_all(label)));
            }
            out.push_str("</p>\n");
        }
        out.push_str("</header>\n");
    }
    let class = if matches!(doc.body, Body::Html(_)) { "body html-file" } else { "body" };
    out.push_str(&format!("<article class=\"{class}\">\n"));
    out.push_str(&body);
    out.push_str("\n</article>\n");
    for section in &doc.sections {
        out.push_str("<section class=\"extra\">\n");
        out.push_str(&format!("<h2>{}</h2>\n", escape_all(&section.heading)));
        for entry in &section.entries {
            out.push_str("<div class=\"entry\">\n");
            if !entry.byline.trim().is_empty() {
                out.push_str(&format!("<p class=\"byline\">{}</p>\n", escape_all(&entry.byline)));
            }
            out.push_str(&sanitize(&markdown::to_html(&entry.markdown), Flavor::Fragment, images).html);
            out.push_str("</div>\n");
        }
        out.push_str("</section>\n");
    }
    out.push_str("</main>\n");
    if let Mode::Browser { nonce } = mode {
        out.push_str(&format!(
            "<script nonce=\"{}\">window.addEventListener('load',function(){{setTimeout(function(){{window.print();}},200);}});</script>\n",
            escape_all(nonce)
        ));
    }
    out.push_str("</body>\n</html>\n");
    out
}

/// The page's policy: nothing loads but what's in it, and no script but
/// the browser page's own.
pub fn content_security_policy(mode: &Mode) -> String {
    let script = match mode {
        Mode::Native => "'none'".to_string(),
        Mode::Browser { nonce } => format!("'nonce-{nonce}'"),
    };
    format!(
        "default-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'; script-src {script}; \
         connect-src 'none'; media-src 'none'; object-src 'none'; frame-src 'none'; child-src 'none'; \
         worker-src 'none'; form-action 'none'; base-uri 'none'"
    )
}

/// The print stylesheet. Colors are fixed for paper: the app's theme never
/// reaches the page.
pub const STYLE: &str = r#":root { color-scheme: light only; }
@page { margin: 16mm 15mm 18mm; }
html, body { background: #fff; color: #000; }
body {
  margin: 0;
  font: 11pt/1.5 -apple-system, BlinkMacSystemFont, "Helvetica Neue", "Segoe UI", Roboto, "Noto Sans", Arial, sans-serif;
  -webkit-print-color-adjust: exact; print-color-adjust: exact;
  overflow-wrap: break-word;
}
main.page { max-width: 46em; margin: 0 auto; }
@media screen {
  html { background: #e8e8e8; }
  main.page { background: #fff; padding: 3em 3.5em; margin: 2em auto; box-shadow: 0 1px 4px rgba(0,0,0,.2); }
}
h1, h2, h3, h4, h5, h6 {
  color: #000; line-height: 1.25; margin: 1.4em 0 .5em;
  break-after: avoid; page-break-after: avoid; break-inside: avoid; page-break-inside: avoid;
}
h1 { font-size: 1.9em; } h2 { font-size: 1.45em; border-bottom: 1px solid #bbb; padding-bottom: .15em; }
h3 { font-size: 1.2em; } h4 { font-size: 1.05em; } h5 { font-size: 1em; } h6 { font-size: .95em; color: #333; }
article > :first-child, .entry > :first-child { margin-top: 0; }
p, li, blockquote { orphans: 3; widows: 3; }
p { margin: 0 0 .8em; }
a { color: #000; text-decoration: underline; }
header.doc-header { border-bottom: 1.5px solid #000; padding-bottom: .6em; margin-bottom: 1.6em; }
header.doc-header h1.doc-title { margin: 0 0 .3em; }
header.doc-header p { margin: .2em 0 0; }
p.details { color: #333; }
span.label { display: inline-block; border: 1px solid #777; border-radius: 1em; padding: 0 .55em; font-size: .85em; margin-right: .2em; }
ul, ol { padding-left: 1.6em; margin: 0 0 .8em; }
li > p { margin: 0 0 .3em; }
ul.tasks, ol.tasks { padding-left: 1.6em; }
li.task { list-style: none; }
li.task > .task-box:first-child, li.task > p:first-child > .task-box:first-child { margin-left: -1.35em; display: inline-block; width: 1.35em; }
.task-box { font-size: 1.05em; }
blockquote { margin: 0 0 .9em; padding: .1em 1em; border-left: 3px solid #999; color: #222; }
blockquote.alert { border-left-width: 4px; }
.alert-title { font-weight: 600; margin-bottom: .2em; }
code, kbd, samp, pre { font-family: ui-monospace, "SF Mono", SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace; }
code { font-size: .88em; background: #f2f2f2; border-radius: 3px; padding: .08em .3em; }
kbd { font-size: .85em; border: 1px solid #999; border-radius: 3px; padding: 0 .3em; }
pre {
  font-size: 8.8pt; line-height: 1.45; background: #f6f6f6; border: 1px solid #ccc; border-radius: 4px;
  padding: .6em .8em; margin: 0 0 .9em;
  white-space: pre-wrap; overflow-wrap: anywhere; word-break: break-word; overflow: visible;
}
pre code { font-size: inherit; background: none; padding: 0; border-radius: 0; }
pre.short, figure, img, tr, .missing-image { break-inside: avoid; page-break-inside: avoid; }
table { border-collapse: collapse; margin: 0 0 1em; max-width: 100%; }
thead { display: table-header-group; }
tfoot { display: table-footer-group; }
th, td { border: 1px solid #aaa; padding: .3em .6em; vertical-align: top; text-align: left; }
th { background: #eee; font-weight: 600; }
th.center, td.center { text-align: center; } th.right, td.right { text-align: right; }
img { max-width: 100%; height: auto; }
.missing-image { display: inline-block; border: 1px dashed #888; border-radius: 3px; padding: .1em .5em; color: #444; font-style: italic; }
hr { border: 0; border-top: 1px solid #aaa; margin: 1.4em 0; }
sup.footnote-ref { font-size: .75em; }
.footnote { font-size: .9em; color: #222; margin: .3em 0; display: flex; gap: .4em; align-items: baseline; }
.footnote > p { margin: 0; }
details > summary { font-weight: 600; }
section.extra { margin-top: 2em; border-top: 1px solid #000; padding-top: .4em; }
section.extra .entry { margin: 0 0 1.2em; break-inside: avoid-page; }
p.byline { color: #444; font-size: .9em; margin-bottom: .3em; }
.hl-comment { color: #6a737d; font-style: italic; }
.hl-string { color: #0a6b2d; }
.hl-number, .hl-constant { color: #0550ae; }
.hl-keyword { color: #a01263; font-weight: 600; }
.hl-operator, .hl-punctuation { color: #333; }
.hl-function { color: #6639ba; }
.hl-type { color: #8a4600; }
.hl-variable { color: #1a1a1a; }
.hl-tag { color: #116329; }
.hl-attribute { color: #0550ae; }
.hl-heading { color: #000; font-weight: 600; }
"#;
