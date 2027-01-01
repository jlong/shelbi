//! The print page: what it holds for each kind of content, that nothing
//! untrusted gets through, and what prints for each view.

use super::sanitize::{clean_css, sanitize, Flavor, DROPPED_WHOLE};
use super::*;

fn page(doc: &PrintDoc) -> String {
    build(doc, &Images::new(), &Mode::Native)
}

/// The page's body, between `<main class="page">` and `</main>`.
fn body(page: &str) -> &str {
    let start = page.find("<main class=\"page\">").expect("main") + "<main class=\"page\">".len();
    let end = page.rfind("</main>").expect("end of main");
    &page[start..end]
}

fn clean(html: &str) -> String {
    sanitize(html, Flavor::Fragment, &Images::new()).html
}

fn png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&[0, 0, 0, 13]);
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&[0; 17]);
    bytes
}

// ---- the page builder ---------------------------------------------------------

#[test]
fn a_document_prints_every_block_as_it_renders() {
    let md = "# Plan\n\nSome *em* and **strong** and `code` and ~~gone~~.\n\n## Lists\n\n- one\n- two\n  1. nested\n\n3. three\n4. four\n\n- [x] done\n- [ ] todo\n\n> quoted\n\n| a | b |\n|:--|--:|\n| 1 | 2 |\n\n[link](https://example.com)\n\n---\n\nA note[^n].\n\n[^n]: The note.\n";
    let out = page(&PrintDoc::markdown("Plan", md));
    let b = body(&out);
    for want in [
        "<h1>Plan</h1>",
        "<h2>Lists</h2>",
        "<em>em</em>",
        "<strong>strong</strong>",
        "<code>code</code>",
        "<del>gone</del>",
        "<ul>",
        "<ol>",
        "<ol start=\"3\">",
        "<ul class=\"tasks\">",
        "<li class=\"task\"><span class=\"task-box done\">\u{2611}</span> done",
        "<span class=\"task-box\">\u{2610}</span> todo",
        "<blockquote>",
        "<table>",
        "<thead><tr><th class=\"left\">a</th><th class=\"right\">b</th></tr></thead>",
        "<td class=\"right\">2</td>",
        "<a href=\"https://example.com\" rel=\"noopener noreferrer\">link</a>",
        "<hr>",
        "<sup class=\"footnote-ref\"><a href=\"#fn-1\" rel=\"noopener noreferrer\">1</a></sup>",
        "<div class=\"footnote\" id=\"fn-1\">",
    ] {
        assert!(b.contains(want), "missing {want:?} in\n{b}");
    }
    // The document names itself: no second title over it.
    assert!(!b.contains("doc-title"), "{b}");
}

#[test]
fn a_document_without_its_own_heading_gets_the_title() {
    let out = page(&PrintDoc::markdown("Notes", "Just text."));
    assert!(body(&out).contains("<h1 class=\"doc-title\">Notes</h1>"));
    assert!(out.contains("<title>Notes</title>"));
    // Frontmatter isn't printed, and doesn't hide a heading after it.
    let with_meta = PrintDoc::markdown("T", "---\ntitle: x\n---\n# Real\n\nBody");
    assert!(!with_meta.heading);
    assert!(!body(&page(&with_meta)).contains("title: x"));
}

#[test]
fn the_whole_document_prints_however_long() {
    let md: String = (0..3000).map(|i| format!("Paragraph number {i}.\n\n")).collect();
    let out = page(&PrintDoc::markdown("Long", md));
    assert!(out.contains("Paragraph number 0."));
    assert!(out.contains("Paragraph number 2999."));
}

#[test]
fn an_issue_prints_its_title_and_details_over_the_body() {
    let mut doc = PrintDoc::issue(
        "Board columns scroll smoothly",
        vec!["#3190".into(), "In review".into(), "Jan 1, 2027".into()],
        vec!["bug".into(), "desktop".into()],
        "## Current Behavior\n\nIt stutters.",
    );
    doc.sections.push(Section {
        heading: "Comments".into(),
        entries: vec![SectionEntry { byline: "ana · Jan 2, 2027".into(), markdown: "Seen it **too**.".into() }],
    });
    let out = page(&doc);
    let b = body(&out);
    let title = b.find("<h1 class=\"doc-title\">Board columns scroll smoothly</h1>").expect("title");
    let details = b.find("<p class=\"details\">#3190 \u{b7} In review \u{b7} Jan 1, 2027</p>").expect("details");
    let labels = b.find("<span class=\"label\">bug</span>").expect("labels");
    let heading = b.find("<h2>Current Behavior</h2>").expect("body");
    let comments = b.find("<h2>Comments</h2>").expect("comments");
    assert!(title < details && details < labels && labels < heading && heading < comments);
    assert!(b.contains("<p class=\"byline\">ana \u{b7} Jan 2, 2027</p>"));
    assert!(b.contains("<strong>too</strong>"));
}

#[test]
fn code_is_highlighted_for_paper_and_wraps() {
    let out = page(&PrintDoc::markdown("C", "```rust\nfn main() { let s = \"hi\"; }\n```\n"));
    assert!(out.contains("<pre class=\"code short\"><code>"), "{out}");
    assert!(out.contains("<span class=\"hl-keyword\">fn</span>"), "{out}");
    assert!(out.contains("hl-string"), "{out}");
    assert!(out.contains("white-space: pre-wrap"), "long lines wrap");
    // A long block may break across pages; a short one may not.
    let long: String = (0..60).map(|i| format!("line {i}\n")).collect();
    let out = page(&PrintDoc::markdown("C", format!("```\n{long}```\n")));
    assert!(out.contains("<pre class=\"code\"><code>"));
    assert!(STYLE_HAS.iter().all(|rule| out.contains(rule)), "page-break rules");
}

/// The stylesheet's page-break rules (the acceptance's list).
const STYLE_HAS: &[&str] = &[
    "break-after: avoid",
    "pre.short, figure, img, tr, .missing-image { break-inside: avoid",
    "thead { display: table-header-group; }",
];

#[test]
fn the_page_is_black_on_white_whatever_the_theme() {
    let out = page(&PrintDoc::markdown("T", "x"));
    assert!(out.contains("color-scheme: light only"));
    assert!(out.contains("<meta name=\"color-scheme\" content=\"light only\">"));
    assert!(out.contains("html, body { background: #fff; color: #000; }"));
    assert!(!out.contains("prefers-color-scheme: dark"));
}

#[test]
fn images_are_inlined_and_a_missing_one_prints_its_alt_text() {
    let doc = PrintDoc::markdown("I", "![The board](assets/board.png)\n\n![Gone](assets/gone.png)\n\n<img src=\"shot.png\" alt=\"Shot\">");
    assert_eq!(image_links(&doc), ["assets/board.png", "assets/gone.png", "shot.png"]);
    let mut images = Images::new();
    images.insert("assets/board.png".into(), embedded(png()).expect("a png"));
    images.insert("shot.png".into(), embedded(png()).unwrap());
    let out = build(&doc, &images, &Mode::Native);
    assert!(out.contains("<img src=\"data:image/png;base64,iVBORw0KGgo"), "{out}");
    assert!(out.contains("alt=\"The board\""));
    assert!(out.contains("<span class=\"missing-image\">Gone</span>"), "{out}");
    assert!(!out.contains("assets/gone.png"), "the link itself never reaches the page");
    assert_eq!(out.matches("<img ").count(), 2);
}

#[test]
fn every_html_image_link_is_read_as_the_page_reads_it() {
    // Unquoted, with a folder in it; over several lines; after an
    // attribute holding `src=`; none in a comment or a script.
    let html = "<p><img src=assets/a.png alt=A></p>\n<img\n  class=\"wide\"\n  src=\"shots/b.png\"\n  alt=\"B\"\n>\n<img data-src=x.png src='c.png'>\n<!-- <img src=d.png> --><script>var s = '<img src=e.png>';</script>\n<img src=a.png/>";
    let doc = PrintDoc::html("f.html", html);
    assert_eq!(image_links(&doc), ["assets/a.png", "shots/b.png", "c.png", "a.png/"]);
    // The same in Markdown: an HTML block's `<img>` over several lines.
    let md = "Text.\n\n<img\n  src=\"shots/b.png\"\n  alt=\"B\">\n\n<p><img src=assets/a.png alt=A></p>\n\n![C](c.png)\n";
    let doc = PrintDoc::markdown("M", md);
    assert_eq!(image_links(&doc), ["shots/b.png", "assets/a.png", "c.png"]);
    // Each link is the key the page looks its picture up by.
    let mut images = Images::new();
    for link in image_links(&doc) {
        images.insert(link, embedded(png()).unwrap());
    }
    let out = build(&doc, &images, &Mode::Native);
    assert_eq!(out.matches("<img src=\"data:image/png;base64,").count(), 3, "{out}");
    assert!(!body(&out).contains("missing-image"), "{out}");
}

#[test]
fn html_in_markdown_prints_rendered() {
    let out = page(&PrintDoc::markdown("H", "Press <kbd>⌘P</kbd>.\n\n<details><summary>More</summary>\n\nHidden *text*\n\n</details>\n"));
    let b = body(&out);
    assert!(b.contains("<kbd>⌘P</kbd>"), "{b}");
    assert!(b.contains("<details open><summary>More</summary>"), "{b}");
    assert!(b.contains("<em>text</em>"), "{b}");
}

/// The text a browser shows for `html` (a sanitized body: every element
/// closed, every attribute quoted), in order, one space between runs: what
/// isn't in a closed `details` past its summary, nor in `hidden`. Entities
/// stay as written.
fn visible_text(html: &str) -> String {
    // Each open element: its name, whether what it holds is hidden, and
    // (a closed `details`) whether its summary has been seen.
    struct Open {
        name: String,
        hidden: bool,
        closed_details: bool,
    }
    let mut stack: Vec<Open> = Vec::new();
    let mut out = String::new();
    let mut rest = html;
    while !rest.is_empty() {
        let lt = rest.find('<').unwrap_or(rest.len());
        let text = &rest[..lt];
        if !stack.last().is_some_and(|o| o.hidden) {
            out.push_str(text);
        }
        rest = &rest[lt..];
        if rest.is_empty() {
            break;
        }
        let gt = rest.find('>').expect("a closed tag");
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        // A block's edge is a break between words; an inline tag's isn't.
        let bare = tag.trim_start_matches('/').split([' ', '/']).next().unwrap_or("");
        if !["a", "b", "code", "del", "em", "i", "kbd", "mark", "s", "span", "strong", "sub", "sup", "u"].contains(&bare) {
            out.push(' ');
        }
        if let Some(name) = tag.strip_prefix('/') {
            if let Some(at) = stack.iter().rposition(|o| o.name == name) {
                stack.truncate(at);
            }
            continue;
        }
        let name = tag.split([' ', '/']).next().unwrap_or("").to_ascii_lowercase();
        if ["br", "col", "hr", "img", "wbr"].contains(&name.as_str()) {
            continue;
        }
        let parent = stack.last();
        let parent_hidden = parent.is_some_and(|o| o.hidden);
        // In a closed `details`, only its summary shows.
        let in_closed = parent.is_some_and(|o| o.closed_details);
        let hidden = parent_hidden || (in_closed && name != "summary") || tag.split(' ').any(|a| a == "hidden");
        let attrs: Vec<&str> = tag.split(' ').skip(1).collect();
        let closed_details = name == "details" && !attrs.iter().any(|a| *a == "open" || a.starts_with("open="));
        stack.push(Open { name, hidden, closed_details });
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn visible_text_hides_a_closed_details_past_its_summary() {
    let shown = visible_text("<p>a</p><details><summary>S</summary><p>B</p></details><p>c</p>");
    assert_eq!(shown, "a S c");
    assert_eq!(visible_text("<details open><summary>S</summary><p>B</p></details>"), "S B");
}

#[test]
fn a_collapsed_details_prints_open() {
    // In Markdown, as an issue writes it.
    let md = "Intro.\n\n<details>\n<summary>Logs</summary>\n\nThe whole *stack trace*.\n\n</details>\n\nAfter.";
    let shown = visible_text(body(&page(&PrintDoc::markdown("T", md))));
    assert!(shown.contains("Logs") && shown.contains("The whole stack trace."), "{shown}");
    assert!(shown.contains("After."), "{shown}");
    // In an HTML file, one that said `open` and one that didn't, nested.
    let html = "<details><summary>Outer</summary><p>Outer body</p><details open=\"open\"><summary>Inner</summary><p>Inner body</p></details></details>";
    let out = page(&PrintDoc::html("d.html", html));
    let shown = visible_text(body(&out));
    for want in ["Outer", "Outer body", "Inner", "Inner body"] {
        assert!(shown.contains(want), "{want} doesn't show: {shown}");
    }
    assert!(!body(&out).contains("open=\"open\""), "one open, said once: {out}");
}

#[test]
fn a_tag_named_in_prose_prints_and_so_does_what_follows() {
    // Every element the sanitizer drops whole, named without backticks and
    // never closed: the name prints as written, and nothing after it is lost.
    let names: Vec<&str> = DROPPED_WHOLE.iter().copied().chain(["title", "style", "Select", "VIDEO"]).collect();
    for name in names {
        let md = format!("Handle the <{name}> element in forms.\n\n## Next\n\nThe rest of the issue <{name} class=x>.\n");
        let out = page(&PrintDoc::issue("Support it", vec![], vec![], md));
        let b = body(&out);
        let shown = visible_text(b);
        assert!(shown.contains(&format!("Handle the &lt;{name}&gt; element in forms.")), "{name}: {b}");
        assert!(b.contains("<h2>Next</h2>"), "{name}: {b}");
        assert!(shown.contains(&format!("The rest of the issue &lt;{name} class=x&gt;.")), "{name}: {b}");
        let lower = b.to_ascii_lowercase();
        assert!(!lower.contains(&format!("<{}", name.to_ascii_lowercase())), "{name} reached the page as markup: {b}");
    }
    // At the very end of an issue too.
    let out = page(&PrintDoc::issue("T", vec![], vec![], "Support <video>"));
    assert!(body(&out).contains("Support &lt;video&gt;"), "{out}");
    // A closed one is still dropped with what it holds.
    let out = page(&PrintDoc::markdown("T", "Before <script>alert(1)</script> after.\n\n<style>p{color:red}</style>\n\nEnd."));
    let b = body(&out);
    assert!(!b.contains("alert(1)") && !b.contains("color:red"), "{b}");
    assert!(b.contains("after.") && b.contains("End."), "{b}");
    // An unclosed script in Markdown is text: it never runs.
    for md in ["<script>alert(1)", "Run <script src=https://evil.example/x.js> now", "<SCRIPT>\nalert(1)\n"] {
        let out = page(&PrintDoc::markdown("T", md));
        assert!(!body(&out).to_ascii_lowercase().contains("<script"), "{md}: {out}");
    }
    // An HTML file reads it as a browser does: to its end.
    let out = page(&PrintDoc::html("t.html", "<p>a</p><script>alert(1)<p>b</p>"));
    assert!(!body(&out).contains("alert(1)") && !body(&out).contains("<p>b"), "{out}");
}

#[test]
fn a_large_html_file_builds_in_linear_time() {
    // Several MB with thousands of dropped elements, styles and images: the
    // old reading lowercased the rest of the file for each one.
    let mut html = String::from("<html><head><title>Big</title></head><body>");
    let filler = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(20);
    for i in 0..4000 {
        html.push_str(&format!(
            "<h2>Section {i}</h2><p>{filler}</p><script>var x = {i};</script><svg><circle r=\"{i}\"/></svg><style>p.s{i} {{ color: red; background: url(https://e.example/{i}.png) }}</style><noscript>n</noscript><img src=assets/{i}.png alt=\"pic {i}\"><p style=\"color: blue; background: url(x{i}.png)\">styled</p>"
        ));
    }
    html.push_str("</body></html>");
    assert!(html.len() > 4_000_000, "{}", html.len());
    let started = std::time::Instant::now();
    let doc = PrintDoc::html("big.html", html);
    let links = image_links(&doc);
    let out = page(&doc);
    let took = started.elapsed();
    assert_eq!(links.len(), 4000);
    assert!(out.contains("Section 3999") && !out.contains("var x"), "the whole file, cleaned");
    assert!(took < std::time::Duration::from_secs(20), "took {took:?}");

    // Markdown naming thousands of unclosed tags: one scan, not one each.
    let md: String = (0..4000).map(|i| format!("Item {i} handles <select> and <video>. {filler}\n\n")).collect();
    assert!(md.len() > 4_000_000);
    let started = std::time::Instant::now();
    let out = page(&PrintDoc::markdown("M", md));
    let took = started.elapsed();
    assert!(out.contains("Item 3999 handles &lt;select&gt;"), "nothing is lost");
    assert!(took < std::time::Duration::from_secs(20), "took {took:?}");

    // CSS with thousands of loads in one style sheet.
    let css: String = (0..50_000).map(|i| format!("p.a{i} {{ color: red; background: url(https://e.example/{i}.png); }}\n")).collect();
    let started = std::time::Instant::now();
    let cleaned = clean_css(&css);
    assert!(!cleaned.contains("e.example") && cleaned.contains("p.a49999"));
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "took {:?}", started.elapsed());

    // One declaration with thousands of `url(`, none closed.
    for open in ["url(data:image/png;base64,AA ", "url(\"data:image/png;base64,AA\" "] {
        let css = format!("a {{ background: {}", open.repeat(150_000));
        let started = std::time::Instant::now();
        assert_eq!(clean_css(&css), css);
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "took {:?}", started.elapsed());
    }
}

#[test]
fn an_html_file_prints_rendered_with_its_own_styles() {
    let html = "<!DOCTYPE html><html><head><title>Report &amp; notes</title><meta http-equiv=\"refresh\" content=\"0;url=https://evil.example\"><link rel=stylesheet href=\"https://cdn.example/x.css\"><style>h1 { color: navy; background: url(https://evil.example/t.png); } @import url(\"https://evil.example/a.css\");</style></head><body><h1>Q4</h1><p class=\"lead\">Numbers</p><table><tr><td>1</td></tr></table></body></html>";
    let doc = PrintDoc::html("report.html", html);
    assert_eq!(doc.title, "Report & notes");
    let out = page(&doc);
    assert!(out.contains("<title>Report &amp; notes</title>"));
    let b = body(&out);
    assert!(b.contains("<h1>Q4</h1>"), "{b}");
    assert!(b.contains("<p class=\"lead\">Numbers</p>"), "{b}");
    assert!(b.contains("h1 { color: navy;"), "its styles stay: {b}");
    assert!(!out.contains("evil.example"), "{out}");
    assert!(!out.contains("cdn.example"), "{out}");
    assert!(!b.contains("refresh"), "{b}");
    // No title is drawn over it.
    assert!(!b.contains("doc-title"));
    // A file with no title is named for the file.
    assert_eq!(PrintDoc::html("a.html", "<p>x</p>").title, "a.html");
}

// ---- untrusted content ----------------------------------------------------------

#[test]
fn scripts_never_reach_the_page() {
    let evil = [
        "<script>alert(1)</script>",
        "<SCRIPT SRC=https://evil.example/x.js></SCRIPT>",
        "<script/src=x>alert(1)</script>",
        "<img src=x onerror=alert(1)>",
        "<a href=\"javascript:alert(1)\">x</a>",
        "<a href=\"  JaVaScRiPt:alert(1)\">x</a>",
        "<a href=\"java&#115;cript:alert(1)\">x</a>",
        "<a href=\"java&Tab;script:alert(1)\">x</a>",
        "<a href=\"data:text/html,<script>alert(1)</script>\">x</a>",
        "<div onclick=\"alert(1)\" onmouseover=alert(1)>x</div>",
        "<svg onload=alert(1)><script>alert(1)</script></svg>",
        "<math><mtext><script>alert(1)</script></mtext></math>",
        "<iframe src=\"https://evil.example\"></iframe>",
        "<iframe srcdoc=\"<script>alert(1)</script>\"></iframe>",
        "<object data=\"x.swf\"></object><embed src=\"x.swf\">",
        "<form action=\"https://evil.example\"><input name=q><button formaction=\"javascript:alert(1)\">Go</button></form>",
        "<meta http-equiv=\"refresh\" content=\"0;url=javascript:alert(1)\">",
        "<base href=\"https://evil.example/\">",
        "<p style=\"background:url(javascript:alert(1))\">x</p>",
        "<p style=\"width: expression(alert(1))\">x</p>",
        "<template><script>alert(1)</script></template>",
        "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\"></noscript>",
        "<!--<script>alert(1)</script>-->",
        "<scr<script>ipt>alert(1)</script>",
        "<textarea><script>alert(1)</script></textarea>",
        "<style>body{background:url(https://evil.example)}</style>",
        "<a href=x onfocus=alert(1) autofocus>x</a>",
        "<details open ontoggle=alert(1)>x</details>",
        "<video><source onerror=alert(1)></video>",
        "<p>unclosed <b>bold <i>italic",
    ];
    for html in evil {
        for out in [clean(html), page(&PrintDoc::markdown("T", html)), page(&PrintDoc::html("t.html", html))] {
            let lower = out.to_ascii_lowercase();
            let body = lower.split("</style>").last().unwrap_or(&lower);
            for bad in ["<script", "javascript:", "onerror", "onclick", "onload", "onmouseover", "onfocus", "ontoggle", "<iframe", "<object", "<embed", "<form", "<input", "<button", "<meta http-equiv=\"refresh", "<base", "expression(", "<svg", "<math", "<textarea", "srcdoc", "formaction", "evil.example"] {
                assert!(!body.contains(bad), "{bad} survived {html:?}:\n{out}");
            }
        }
    }
}

#[test]
fn only_pictures_in_the_page_load() {
    // Every image that isn't inlined prints its alt text.
    for html in [
        "<img src=\"https://tracker.example/pixel.gif\" alt=\"px\">",
        "<img src=\"/etc/passwd\" alt=\"px\">",
        "<img src=\"file:///Users/me/secret.png\" alt=\"px\">",
        "<img srcset=\"https://tracker.example/a.png 2x\" alt=\"px\">",
        "<picture><source srcset=\"https://tracker.example/a.png\"><img alt=\"px\"></picture>",
        "<table background=\"https://tracker.example/bg.png\"><tr><td>px</td></tr></table>",
        "<video poster=\"https://tracker.example/p.png\"></video>px",
        "<link rel=\"stylesheet\" href=\"https://tracker.example/s.css\">px",
        "<p style=\"background-image: url('https://tracker.example/a.png')\">px</p>",
    ] {
        let out = page(&PrintDoc::html("t.html", html));
        assert!(!out.contains("tracker.example"), "{html}:\n{out}");
        assert!(!out.contains("/etc/passwd") && !out.contains("file:///"), "{html}");
    }
    // A data: picture of its own stays.
    let inline = "<img src=\"data:image/png;base64,iVBORw0KGgo=\" alt=\"ok\">";
    assert!(clean(inline).contains("src=\"data:image/png;base64,iVBORw0KGgo=\""));
    // But not a data: page.
    assert!(!clean("<img src=\"data:text/html;base64,PHNjcmlwdD4=\" alt=\"x\">").contains("data:text"));
}

#[test]
fn the_policy_refuses_every_load_and_script() {
    let native = page(&PrintDoc::markdown("T", "x"));
    let csp = page::content_security_policy(&Mode::Native);
    assert!(native.contains("http-equiv=\"Content-Security-Policy\""));
    for rule in ["default-src 'none'", "img-src data:", "script-src 'none'", "connect-src 'none'", "frame-src 'none'", "form-action 'none'", "base-uri 'none'"] {
        assert!(csp.contains(rule), "{rule}");
    }
    assert!(!native.contains("<script"), "the native page has no script");
    // The browser's page has its one script, under its nonce.
    let browser = build(&PrintDoc::markdown("T", "x"), &Images::new(), &Mode::Browser { nonce: "abc123".into() });
    assert!(browser.contains("script-src 'nonce-abc123'"));
    assert!(browser.contains("<script nonce=\"abc123\">"));
    assert_eq!(browser.matches("<script").count(), 1);
    assert!(browser.contains("window.print()"));
}

#[test]
fn nothing_the_content_opens_reaches_past_it() {
    let out = clean("<div><table><tr><td>cell</div></main></body><p>after");
    assert_eq!(out.matches("<div>").count(), out.matches("</div>").count());
    assert!(!out.contains("</main>") && !out.contains("</body>"), "{out}");
    assert!(out.ends_with("</p>") || out.ends_with("</div>"), "{out}");
    // A stray `<` is text.
    assert_eq!(clean("a < b && c > d"), "a &lt; b &amp;&amp; c &gt; d");
    // Entities the content wrote stay what they say.
    assert_eq!(clean("&lt;script&gt; &amp; &nbsp;"), "&lt;script&gt; &amp; &nbsp;");
}

#[test]
fn attributes_are_requoted_and_kept_only_when_allowed() {
    let out = clean("<p title='say \"hi\"' data-x=1 class=lead>x</p><td colspan=2>y</td><a href=https://e.com/a?b=1&amp;c=2>z</a>");
    assert!(out.contains("<p title=\"say &quot;hi&quot;\" class=\"lead\">"), "{out}");
    assert!(!out.contains("data-x"));
    assert!(out.contains("<a href=\"https://e.com/a?b=1&amp;c=2\""), "{out}");
}

#[test]
fn css_loses_what_loads_or_runs() {
    let css = "@import 'x.css'; a { background: url(http://e/x.png) } b { background: url(\"data:image/png;base64,AA\") } c { width: expression(1); behavior: url(x.htc); -moz-binding: url(x) }";
    let out = clean_css(css);
    assert!(!out.contains("@import") && !out.contains("http://e"), "{out}");
    assert!(out.contains("url(\"data:image/png;base64,AA\")"), "{out}");
    assert!(!out.contains("expression(") && !out.contains("behavior") && !out.contains("-moz-binding"), "{out}");
    // What loads nothing stays as written.
    let plain = "h1 { color: navy; font: 12pt/1.4 serif } p::after { content: \"\\2014  x; y\" } @media print { a { color: #000 } }";
    assert_eq!(clean_css(plain), plain);
}

#[test]
fn css_cant_be_tricked_into_a_load() {
    let tricks = [
        // A removal that would join two halves into `@import`.
        "@im@import;port 'http://x.example/a.css';",
        "@im@import url(y);port url(http://x.example/a.css);",
        // Escapes a browser decodes.
        "@\\69mport url(http://x.example/a.css);",
        "@\\000069 mport 'http://x.example/a.css';",
        "a { background: u\\72l(http://x.example/a.png) }",
        "a { background: \\75 rl(http://x.example/a.png) }",
        "a { background: URL( 'http://x.example/a.png' ) }",
        // Comments where a browser reads none, and where it does.
        "a { background: url(/**/http://x.example/a.png) }",
        "a { content: \"/*\"; background: url(http://x.example/a.png); content: \"*/\" }",
        "a { behavior/**/: url(x.example.htc) }",
        // Loads that take a string.
        "a { background: image-set(\"http://x.example/a.png\" 1x) }",
        "a { background: -webkit-image-set('http://x.example/a.png' 2x) }",
        "a { background: image-set(\"data:image/png;base64,AA\" 1x, \"http://x.example/a.png\" 2x) }",
        "@font-face { font-family: f; src: src(\"http://x.example/f.woff\") }",
        "a { background-image: image('http://x.example/a.png') }",
        // A data: URL's `;` doesn't end the declaration.
        "a { background: url(\"data:image/png;base64,AA\"), url(http://x.example/a.png) }",
        "a { width: expr\\65ssion(alert(1)) }",
        "a { background: url(javascript:alert(1)) }",
    ];
    for css in tricks {
        let once = clean_css(css);
        let twice = clean_css(&once);
        assert_eq!(once, twice, "cleaning again changes nothing: {css:?}");
        let lower = once.to_ascii_lowercase();
        for bad in ["url(", "@import", "expression", "javascript", "behavior", "image-set", "image(", "src("] {
            assert!(!lower.contains(bad), "{bad} survived {css:?}: {once:?}");
        }
        // Whatever is left of a link is a string in a declaration that
        // means nothing, never in anything that loads.
        assert!(!once.contains('\\'), "no escape is left to decode: {css:?}: {once:?}");
    }
}

#[test]
fn an_unquoted_url_is_one_token() {
    // The `;` of a data: picture is the URL's, quoted or not, escaped or not.
    for css in [
        "a { background: url(data:image/png;base64,AA) no-repeat; color: red }",
        "a { background: url( data:image/png;base64,AA ); color: red }",
        "a { background: URL(data:image/svg+xml;utf8,%3Csvg/%3E) }",
        "a { background: u\\72l(data:image/png;base64,AA) }",
        "a { background: url(data:image/png;base64,A\\)A;}B) }",
        "@font-face { font-family: f; src: url(data:font/woff2;base64,AA) format(\"woff2\") }",
    ] {
        assert_eq!(clean_css(css), css);
    }
    // No comment or string starts in one, so none hides what follows; and a
    // name that only ends in `url`, or a `url` that isn't a function's name,
    // isn't one, so what hides is found too.
    for css in [
        "a{background:url(data:font/x/*);} b{background:url(http://example.com/a.png)} /**/",
        "a{background:url(data:font/x/*), url(http://example.com/a.png?*/)}",
        "a{background:url(data:font/x\");} b{background:url(http://example.com/a.png)} c{content:\"\"}",
        "a{background:url(data:font/x\\);/*);} b{background:url(http://example.com/a.png)} /**/",
        "a{background:<!--url(data:font/x/*);} b{background:url(http://example.com/a.png)} /**/",
        "a{background:1url(/*);} b{x:y} /**/;background:url(http://example.com/a.png)}",
        "@url(/*);} b{x:y} /**/;a{background:url(http://example.com/a.png)}",
        "a{content:\"\\41\n;/*\";background:url(http://example.com/a.png);content:\"*/\"}",
        "a{content:\"\\\r\n/*\";background:url(http://example.com/a.png);content:\"*/\"}",
        "a{background:url(http://example.com/a.png",
    ] {
        let once = clean_css(css);
        assert!(!once.contains("example.com"), "{css:?}: {once:?}");
        assert_eq!(clean_css(&once), once, "cleaning again changes nothing: {css:?}");
    }
    // The rules around the outside URL stay, the first one's own URL too.
    let out = clean_css("a{background:url(data:font/x/*);} b{background:url(http://example.com/a.png)} /**/");
    assert_eq!(out, "a{background:url(data:font/x/*);} b{} /**/");
    // Letters past ASCII, everywhere a token can end.
    for css in ["é { content: \"é\\é\"; é\\é: é } é", "a { background: url(é\\é", "\\", "a\\"] {
        clean_css(css);
    }
}

// ---- what prints ----------------------------------------------------------------

#[test]
fn what_prints_for_each_view_and_pane() {
    let doc = target(&Shown::Docs(Some("Plan".into()))).unwrap();
    assert_eq!((doc.kind, doc.name.as_str()), (PrintKind::Document, "Plan"));
    assert_eq!(doc.kind.command_title(), "Print Document\u{2026}");
    assert_eq!(target(&Shown::Docs(None)), None, "no document open");
    let issue = target(&Shown::Issue { id: "T-9".into(), title: "Fix it".into() }).unwrap();
    assert_eq!((issue.kind, issue.name.as_str()), (PrintKind::Issue, "Fix it"));
    assert_eq!(issue.kind.command_title(), "Print Issue\u{2026}");
    assert_eq!(target(&Shown::Issue { id: "T-9".into(), title: " ".into() }).unwrap().name, "T-9");
    assert_eq!(target(&Shown::Result { id: "T-1".into(), title: "Deploy".into() }).unwrap().kind, PrintKind::Result);
    assert_eq!(target(&Shown::Changelog(Some("v1".into()))).unwrap().kind, PrintKind::Entry);
    assert_eq!(target(&Shown::Changelog(None)), None);
    // A terminal pane, the board and the rest, nothing at all.
    for shown in [Shown::Pane, Shown::Nothing, Shown::Other] {
        assert_eq!(target(&shown), None, "{shown:?}");
    }
    assert!(doc.subtitle().contains("\u{201c}Plan\u{201d}"));
}

#[test]
fn html_files_are_told_by_name() {
    for name in ["a.html", "B.HTM", "c.xhtml", " d.html "] {
        assert!(is_html_name(name), "{name}");
    }
    for name in ["a.md", "html", "a.html.zip", "a.htmlx"] {
        assert!(!is_html_name(name), "{name}");
    }
}

#[test]
fn pictures_are_told_by_their_bytes() {
    assert_eq!(image_mime(&png()), Some("image/png"));
    assert_eq!(image_mime(b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>"), Some("image/svg+xml"));
    assert_eq!(image_mime(b"<html>not a picture</html>"), None);
    assert!(embedded(b"plain text".to_vec()).is_none());
}

// ---- the browser's file -----------------------------------------------------------

#[test]
fn the_browsers_page_is_private_and_swept() {
    let dir = tempfile::tempdir().unwrap();
    let spool = dir.path().join("spool");
    let first = spool::write_in(&spool, "<p>one</p>").unwrap();
    let second = spool::write_in(&spool, "<p>two</p>").unwrap();
    assert_ne!(first, second, "each page has a name of its own");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "<p>two</p>");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&spool).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&second).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // Fresh pages stay; a sweep at zero takes them, and leaves other files.
    std::fs::write(spool.join("other.txt"), "x").unwrap();
    spool::sweep_in(&spool, spool::KEEP_FOR);
    assert!(first.exists() && second.exists(), "a page a browser may still be opening stays (the quit's sweep)");
    spool::sweep_in(&spool, std::time::Duration::ZERO);
    assert!(!first.exists() && !second.exists());
    assert!(spool.join("other.txt").exists());
    assert_ne!(spool::random_token(), spool::random_token());
    assert_eq!(spool::random_token().len(), 32);
}

// ---- each view's page ---------------------------------------------------------------

fn detail() -> crate::view::TaskDetailModel {
    crate::view::TaskDetailModel {
        id: "3190".into(),
        title: "Stored title".into(),
        status_id: "review".into(),
        status_label: "IN REVIEW".into(),
        status_name: "In review".into(),
        category: shelbi_core::StatusCategory::Handoff,
        priority: 1,
        assignee: Some("alpha-1".into()),
        tracker_owner: None,
        branch: None,
        workflow_name: "default".into(),
        depends_on: Vec::new(),
        blocked: false,
        pr: None,
        estimate: None,
        agent_session: None,
        created: "2026-12-30 10:00 UTC".into(),
        updated: "2027-01-01 09:30 UTC".into(),
        body: "stored body".into(),
        board_reason: None,
    }
}

#[test]
fn an_issues_page_has_its_number_status_owner_and_date_and_the_pane_text() {
    let doc = issue_doc(&detail(), "Board columns scroll smoothly", "Typed *body*");
    assert_eq!(doc.title, "Board columns scroll smoothly");
    assert_eq!(doc.details, ["#3190", "In review", "Assigned to alpha-1", "Jan 1, 2027"]);
    assert_eq!(doc.body, Body::Markdown("Typed *body*".into()), "the pane's text, unsaved edits too");
    let mut on_tracker = detail();
    on_tracker.id = "ENG-12".into();
    on_tracker.tracker_owner = Some(shelbi_state::TrackerOwner::Other(vec!["ana".into()]));
    let doc = issue_doc(&on_tracker, "", "");
    assert_eq!(doc.title, "Stored title");
    assert_eq!(doc.details[0], "ENG-12");
    assert_eq!(doc.details[2], "Assigned to ana");
    assert_eq!(day_label("not a date"), "not a date");
}

#[test]
fn a_results_page_has_its_latest_round_then_the_earlier_ones() {
    use crate::source::answers::ResultRound;
    let round = |n: u32, body: &str| ResultRound {
        round: n,
        outcome: shelbi_core::ResultOutcome::Succeeded,
        links: vec!["https://example.com/deploys/41".into()],
        body: body.into(),
        workspace: None,
        saved_at: chrono::DateTime::parse_from_rfc3339("2027-01-01T10:00:00Z").unwrap().into(),
    };
    let info = crate::review::result::ResultInfo {
        task_id: "t-9".into(),
        title: "Deploy v1.8.2".into(),
        rounds: vec![round(1, "First try."), round(2, "Deployed.")],
        ..Default::default()
    };
    let doc = result_doc(&info);
    assert_eq!(doc.title, "Deploy v1.8.2");
    assert_eq!(doc.details, ["t-9", "Succeeded", "Jan 1, 2027"]);
    let Body::Markdown(body) = &doc.body else { panic!() };
    assert!(body.starts_with("Deployed.") && body.contains("- https://example.com/deploys/41"), "{body}");
    assert_eq!(doc.sections.len(), 1);
    assert!(doc.sections[0].entries[0].markdown.contains("First try."));
}

#[test]
fn an_entrys_page_has_its_date_author_description_and_links() {
    let entry = crate::changelog::ChangelogEntryView {
        title: "Print from the desktop".into(),
        date: chrono::DateTime::parse_from_rfc3339("2027-01-01T10:00:00+00:00").unwrap(),
        author: "orchestrator".into(),
        description: "You can print now.".into(),
        ..Default::default()
    };
    let doc = entry_doc(&entry);
    assert_eq!(doc.title, "Print from the desktop");
    assert_eq!(doc.details, ["Jan 1, 2027", "orchestrator"]);
    assert!(doc.heading);
    assert_eq!(doc.body, Body::Markdown("You can print now.".into()));
}

#[test]
fn an_html_files_pictures_come_only_from_its_own_folder() {
    use crate::changelog::ImageSource;
    let root = std::env::temp_dir().join(format!("shelbi-print-file-image-{}", std::process::id()));
    let folder = root.join("assets/e1");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("shot.png"), b"png").unwrap();
    std::fs::write(root.join("secret.png"), b"png").unwrap();
    assert!(matches!(file_image(&folder, "shot.png"), ImageSource::File(_)));
    assert_eq!(file_image(&folder, "https://example.com/a.png"), ImageSource::Unavailable, "never fetched");
    assert_eq!(file_image(&folder, "../../secret.png"), ImageSource::Outside);
    let absolute = root.join("secret.png").display().to_string();
    assert_eq!(file_image(&folder, &absolute), ImageSource::Outside);
    assert!(matches!(file_image(&folder, "gone.png"), ImageSource::Missing(_)));
    let _ = std::fs::remove_dir_all(&root);
}

/// Not a check: writes the pages a review looks at (`print-documents`).
/// Every `*.md` and `*.html` in `$SHELBI_PRINT_SAMPLES/in` becomes a page in
/// `$SHELBI_PRINT_SAMPLES/out`, its pictures read from beside it, plus an
/// issue's page (`issue.md` there is its body). Print them to PDF with any
/// browser: `cargo test -p shelbi-app write_sample_pages -- --ignored`.
#[test]
#[ignore]
fn write_sample_pages() {
    let Some(root) = std::env::var_os("SHELBI_PRINT_SAMPLES").map(std::path::PathBuf::from) else {
        return;
    };
    let (input, out) = (root.join("in"), root.join("out"));
    std::fs::create_dir_all(&out).unwrap();
    let images_of = |doc: &PrintDoc| -> Images {
        image_links(doc)
            .into_iter()
            .filter_map(|link| {
                let bytes = std::fs::read(input.join(&link)).ok()?;
                embedded(bytes).map(|e| (link, e))
            })
            .collect()
    };
    for entry in std::fs::read_dir(&input).unwrap().flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let doc = if is_html_name(&name) {
            PrintDoc::html(name.clone(), text)
        } else if name == "issue.md" {
            let mut d = detail();
            d.id = "3190".into();
            d.status_name = "In progress".into();
            d.assignee = Some("alpha-1".into());
            d.pr = None;
            issue_doc(&d, "Board columns scroll smoothly on large boards", &text)
        } else if name.ends_with(".md") {
            PrintDoc::markdown(path.file_stem().unwrap().to_string_lossy(), text)
        } else {
            continue;
        };
        let page = build(&doc, &images_of(&doc), &Mode::Native);
        std::fs::write(out.join(format!("{}.html", path.file_stem().unwrap().to_string_lossy())), page).unwrap();
    }
}
