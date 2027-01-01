//! Markdown as the print page's HTML: GitHub-flavored (tables, task
//! lists, strikethrough, footnotes, alerts), YAML frontmatter left out, as
//! the app's views leave it out.
//!
//! The output is a fragment for [`super::sanitize`], which every page body
//! goes through: raw HTML in the Markdown is passed along here and cleaned
//! there with the rest, so an issue's `<kbd>` or `<details>` prints
//! rendered while its `<script>` never reaches the page. Code blocks are
//! highlighted with the grammars the diff view and the editor use
//! ([`crate::diff::highlight::highlight_code`]), in classes the page's
//! stylesheet colors for paper. An image is written with its link as the
//! caller gave it; the sanitizer puts the fetched picture in its place.

use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::diff::highlight::{highlight_code, SyntaxClass};

/// A code block this many lines or fewer is kept on one page (the
/// stylesheet's `pre.short`); a longer one may break across pages.
pub const SHORT_CODE_LINES: usize = 24;

/// The parser's options: what GitHub renders, plus frontmatter to skip.
fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
}

/// Every image link in `markdown` (`![alt](src)` and an `<img src>` in its
/// HTML, one tag over several lines too), in order, each once: what the
/// caller fetches before building the page. Read from the HTML the page is
/// built from, by the sanitizer's own reading, so each is the key it looks
/// up.
pub fn image_links(markdown: &str) -> Vec<String> {
    super::sanitize::image_sources(&render(markdown, false), super::sanitize::Flavor::Fragment)
}

/// The `src` of each `<img>` an HTML file shows, entities decoded, as the
/// sanitizer reads it (an unquoted `src=assets/a.png` whole, a tag over
/// several lines, none in a comment or a script).
pub fn html_image_links(html: &str) -> Vec<String> {
    super::sanitize::image_sources(html, super::sanitize::Flavor::Document)
}

/// Whether `markdown`'s first block is a level-one heading (a document that
/// names itself, so the page adds no title over it).
pub fn starts_with_title(markdown: &str) -> bool {
    let mut in_meta = false;
    for event in Parser::new_ext(markdown, options()) {
        match event {
            Event::Start(Tag::MetadataBlock(_)) => in_meta = true,
            Event::End(TagEnd::MetadataBlock(_)) => in_meta = false,
            _ if in_meta => {}
            Event::Start(Tag::Heading { level, .. }) => return level == HeadingLevel::H1,
            _ => return false,
        }
    }
    false
}

/// `markdown` as HTML, for the sanitizer.
pub fn to_html(markdown: &str) -> String {
    render(markdown, true)
}

/// `markdown` as HTML, its code highlighted when `highlight` (not when only
/// its image links are wanted).
fn render(markdown: &str, highlight: bool) -> String {
    let mut r = Renderer { highlight, ..Renderer::default() };
    let mut in_meta = false;
    for event in Parser::new_ext(markdown, options()) {
        if in_meta {
            in_meta = !matches!(event, Event::End(TagEnd::MetadataBlock(_)));
            continue;
        }
        match event {
            Event::Start(Tag::MetadataBlock(_)) => in_meta = true,
            Event::Start(tag) => r.start(tag),
            Event::End(tag) => r.end(tag),
            Event::Text(text) => r.text(&text),
            Event::Code(code) => {
                r.out.push_str("<code>");
                escape_into(&mut r.out, &code);
                r.out.push_str("</code>");
            }
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                r.out.push_str("<code>");
                escape_into(&mut r.out, &math);
                r.out.push_str("</code>");
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                if r.image.is_some() || r.code.is_some() {
                    r.text(&html);
                } else {
                    r.out.push_str(&html);
                }
            }
            Event::FootnoteReference(label) => {
                let n = r.footnote_number(&label);
                r.out.push_str(&format!("<sup class=\"footnote-ref\"><a href=\"#fn-{n}\">{n}</a></sup>"));
            }
            Event::SoftBreak => r.text("\n"),
            Event::HardBreak => {
                if r.image.is_some() {
                    r.text(" ");
                } else {
                    r.out.push_str("<br>\n");
                }
            }
            Event::Rule => r.out.push_str("<hr>\n"),
            Event::TaskListMarker(done) => r.task(done),
        }
    }
    r.out
}

#[derive(Default)]
struct Renderer {
    out: String,
    /// The alt text of the image being read, with its link and title.
    image: Option<(String, String, String)>,
    /// The code block being read: its language and text.
    code: Option<(String, String)>,
    /// Each open list's start in `out`, where a task list's class goes, and
    /// the open items' (innermost last).
    lists: Vec<usize>,
    items: Vec<usize>,
    /// The table's column alignments, whether the head is open, and the
    /// cell about to open.
    aligns: Vec<Alignment>,
    in_head: bool,
    cell: usize,
    /// Footnote labels, numbered by first use.
    footnotes: Vec<String>,
    /// Whether code blocks are highlighted.
    highlight: bool,
}

impl Renderer {
    fn footnote_number(&mut self, label: &str) -> usize {
        match self.footnotes.iter().position(|l| l == label) {
            Some(i) => i + 1,
            None => {
                self.footnotes.push(label.to_string());
                self.footnotes.len()
            }
        }
    }

    fn text(&mut self, text: &str) {
        if let Some((alt, _, _)) = self.image.as_mut() {
            alt.push_str(text);
        } else if let Some((_, code)) = self.code.as_mut() {
            code.push_str(text);
        } else {
            escape_into(&mut self.out, text);
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        if self.image.is_some() {
            return;
        }
        match tag {
            Tag::Paragraph => self.out.push_str("<p>"),
            Tag::Heading { level, .. } => self.out.push_str(&format!("<{}>", heading(level))),
            Tag::BlockQuote(kind) => match kind {
                Some(kind) => {
                    let (class, label) = alert(kind);
                    self.out.push_str(&format!(
                        "<blockquote class=\"alert alert-{class}\"><p class=\"alert-title\">{label}</p>\n"
                    ));
                }
                None => self.out.push_str("<blockquote>\n"),
            },
            Tag::CodeBlock(kind) => {
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info.split([' ', ',', '{']).next().unwrap_or("").to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::HtmlBlock => {}
            Tag::List(start) => {
                self.lists.push(self.out.len());
                match start {
                    Some(1) => self.out.push_str("<ol>\n"),
                    Some(n) => self.out.push_str(&format!("<ol start=\"{n}\">\n")),
                    None => self.out.push_str("<ul>\n"),
                }
            }
            Tag::Item => {
                self.items.push(self.out.len());
                self.out.push_str("<li>");
            }
            Tag::FootnoteDefinition(label) => {
                let n = self.footnote_number(&label);
                self.out.push_str(&format!("<div class=\"footnote\" id=\"fn-{n}\"><sup>{n}</sup> "));
            }
            Tag::DefinitionList => self.out.push_str("<dl>\n"),
            Tag::DefinitionListTitle => self.out.push_str("<dt>"),
            Tag::DefinitionListDefinition => self.out.push_str("<dd>"),
            Tag::Table(aligns) => {
                self.aligns = aligns;
                self.out.push_str("<table>\n");
            }
            Tag::TableHead => {
                self.in_head = true;
                self.cell = 0;
                self.out.push_str("<thead><tr>");
            }
            Tag::TableRow => {
                self.cell = 0;
                self.out.push_str("<tr>");
            }
            Tag::TableCell => {
                let cell = if self.in_head { "th" } else { "td" };
                let align = match self.aligns.get(self.cell) {
                    Some(Alignment::Left) => " class=\"left\"",
                    Some(Alignment::Center) => " class=\"center\"",
                    Some(Alignment::Right) => " class=\"right\"",
                    _ => "",
                };
                self.out.push_str(&format!("<{cell}{align}>"));
            }
            Tag::Emphasis => self.out.push_str("<em>"),
            Tag::Strong => self.out.push_str("<strong>"),
            Tag::Strikethrough => self.out.push_str("<del>"),
            Tag::Superscript => self.out.push_str("<sup>"),
            Tag::Subscript => self.out.push_str("<sub>"),
            Tag::Link { dest_url, title, .. } => {
                self.out.push_str("<a href=\"");
                escape_into(&mut self.out, &dest_url);
                self.out.push('"');
                if !title.is_empty() {
                    self.out.push_str(" title=\"");
                    escape_into(&mut self.out, &title);
                    self.out.push('"');
                }
                self.out.push('>');
            }
            Tag::Image { dest_url, title, .. } => {
                self.image = Some((String::new(), dest_url.to_string(), title.to_string()));
            }
            Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        if let Some((alt, link, title)) = self.image.take() {
            if tag != TagEnd::Image {
                self.image = Some((alt, link, title));
                return;
            }
            self.out.push_str("<img src=\"");
            escape_into(&mut self.out, &link);
            self.out.push_str("\" alt=\"");
            escape_into(&mut self.out, alt.trim());
            self.out.push('"');
            if !title.is_empty() {
                self.out.push_str(" title=\"");
                escape_into(&mut self.out, &title);
                self.out.push('"');
            }
            self.out.push('>');
            return;
        }
        match tag {
            TagEnd::Paragraph => self.out.push_str("</p>\n"),
            TagEnd::Heading(level) => self.out.push_str(&format!("</{}>\n", heading(level))),
            TagEnd::BlockQuote(_) => self.out.push_str("</blockquote>\n"),
            TagEnd::CodeBlock => {
                let (lang, code) = self.code.take().unwrap_or_default();
                code_block_into(&mut self.out, if self.highlight { &lang } else { "" }, &code);
            }
            TagEnd::HtmlBlock => self.out.push('\n'),
            TagEnd::List(ordered) => {
                self.lists.pop();
                self.out.push_str(if ordered { "</ol>\n" } else { "</ul>\n" });
            }
            TagEnd::Item => {
                self.items.pop();
                self.out.push_str("</li>\n");
            }
            TagEnd::FootnoteDefinition => self.out.push_str("</div>\n"),
            TagEnd::DefinitionList => self.out.push_str("</dl>\n"),
            TagEnd::DefinitionListTitle => self.out.push_str("</dt>\n"),
            TagEnd::DefinitionListDefinition => self.out.push_str("</dd>\n"),
            TagEnd::Table => self.out.push_str("</tbody></table>\n"),
            TagEnd::TableHead => {
                self.in_head = false;
                self.out.push_str("</tr></thead>\n<tbody>\n");
            }
            TagEnd::TableRow => self.out.push_str("</tr>\n"),
            TagEnd::TableCell => {
                self.out.push_str(if self.in_head { "</th>" } else { "</td>" });
                self.cell += 1;
            }
            TagEnd::Emphasis => self.out.push_str("</em>"),
            TagEnd::Strong => self.out.push_str("</strong>"),
            TagEnd::Strikethrough => self.out.push_str("</del>"),
            TagEnd::Superscript => self.out.push_str("</sup>"),
            TagEnd::Subscript => self.out.push_str("</sub>"),
            TagEnd::Link => self.out.push_str("</a>"),
            TagEnd::Image | TagEnd::MetadataBlock(_) => {}
        }
    }

    /// A task list item's box: the item and its list get their classes
    /// (the stylesheet hangs the box where the bullet was).
    fn task(&mut self, done: bool) {
        if let Some(&item) = self.items.last() {
            if self.out[item..].starts_with("<li>") {
                self.out.insert_str(item + 3, " class=\"task\"");
            }
        }
        if let Some(&list) = self.lists.last() {
            let open = &self.out[list..];
            if open.starts_with("<ul>") || (open.starts_with("<ol") && !open.starts_with("<ol class")) {
                self.out.insert_str(list + 3, " class=\"tasks\"");
            }
        }
        let (class, mark) = if done { ("task-box done", "\u{2611}") } else { ("task-box", "\u{2610}") };
        self.out.push_str(&format!("<span class=\"{class}\">{mark}</span> "));
    }
}

fn heading(level: HeadingLevel) -> &'static str {
    match level {
        HeadingLevel::H1 => "h1",
        HeadingLevel::H2 => "h2",
        HeadingLevel::H3 => "h3",
        HeadingLevel::H4 => "h4",
        HeadingLevel::H5 => "h5",
        HeadingLevel::H6 => "h6",
    }
}

/// A GitHub alert's class and its title.
fn alert(kind: BlockQuoteKind) -> (&'static str, &'static str) {
    match kind {
        BlockQuoteKind::Note => ("note", "Note"),
        BlockQuoteKind::Tip => ("tip", "Tip"),
        BlockQuoteKind::Important => ("important", "Important"),
        BlockQuoteKind::Warning => ("warning", "Warning"),
        BlockQuoteKind::Caution => ("caution", "Caution"),
    }
}

/// A fenced or indented block: highlighted when a grammar knows `lang`,
/// kept whole on a page when short ([`SHORT_CODE_LINES`]).
fn code_block_into(out: &mut String, lang: &str, code: &str) {
    let code = code.strip_suffix('\n').unwrap_or(code);
    let lines: Vec<&str> = code.split('\n').collect();
    let short = lines.len() <= SHORT_CODE_LINES;
    out.push_str(if short { "<pre class=\"code short\"><code>" } else { "<pre class=\"code\"><code>" });
    let spans = if lang.is_empty() { None } else { highlight_code(lang, lines.iter().copied()) };
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let line_spans = spans.as_ref().and_then(|s| s.get(i)).map_or(&[][..], Vec::as_slice);
        let mut at = 0usize;
        for span in line_spans {
            let (from, to) = (span.range.start as usize, span.range.end as usize);
            if from < at || to > line.len() || !line.is_char_boundary(from) || !line.is_char_boundary(to) {
                continue;
            }
            escape_into(out, &line[at..from]);
            out.push_str(&format!("<span class=\"hl-{}\">", class_name(span.class)));
            escape_into(out, &line[from..to]);
            out.push_str("</span>");
            at = to;
        }
        escape_into(out, &line[at..]);
    }
    out.push_str("</code></pre>\n");
}

/// The stylesheet's name for a highlight class (`.hl-keyword`).
pub fn class_name(class: SyntaxClass) -> &'static str {
    match class {
        SyntaxClass::Comment => "comment",
        SyntaxClass::String => "string",
        SyntaxClass::Number => "number",
        SyntaxClass::Constant => "constant",
        SyntaxClass::Keyword => "keyword",
        SyntaxClass::Operator => "operator",
        SyntaxClass::Function => "function",
        SyntaxClass::Type => "type",
        SyntaxClass::Variable => "variable",
        SyntaxClass::Tag => "tag",
        SyntaxClass::Attribute => "attribute",
        SyntaxClass::Heading => "heading",
        SyntaxClass::Punctuation => "punctuation",
    }
}

/// Text escaped for HTML: `&`, `<`, `>` and `"`.
pub(crate) fn escape_into(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}
