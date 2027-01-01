//! The print page's one gate for markup: every byte of a page's body goes
//! through [`sanitize`], whoever wrote it (an issue body from a tracker, an
//! `.html` attachment, the Markdown renderer's own output).
//!
//! It is an allowlist. A tag is kept only when it is in [`KEPT`], with only
//! the attributes [`attribute_allowed`] names, each value re-escaped, so the
//! page the browser parses holds no markup this module didn't write:
//!
//! - **No script.** `script`, `noscript`, `template`, event handlers
//!   (`on…`), `javascript:` and every other scheme but `http(s)`, `mailto`
//!   and in-page `#` links are dropped. `svg` and `math` go whole: they can
//!   carry scripts and links of their own.
//! - **No frames, objects or forms.** `iframe`, `frame`, `object`, `embed`,
//!   `applet` go with their content; a `form` and its `button`s keep only
//!   their text; `input`, `select` and `textarea` go.
//! - **No loads.** An `img` keeps only a `data:` picture, either its own or
//!   the one [`Images`] holds for its `src` (what the caller fetched, as the
//!   app would draw it); any other image prints as its alt text. `srcset`,
//!   `background`, `poster`, `link`, `base`, `meta`, media and `picture`'s
//!   sources are dropped, and CSS loses `@import` and every `url()` that
//!   isn't `data:` ([`clean_css`]). The page's Content-Security-Policy
//!   ([`super::page`]) refuses any load the markup could still ask for.
//!
//! Comments, the doctype and processing instructions are dropped, and every
//! element the content opened is closed where the content ends, so nothing
//! it holds can reach past it into the page around it.
//!
//! In Markdown ([`Flavor::Fragment`]) a dropped element that is never closed
//! (`Handle the <select> element`, written without backticks) prints as the
//! text it is, and what follows prints too: a browser would read it to the
//! end of the page, which loses the rest of the issue. A `details` always
//! prints open: paper can't be clicked.
//!
//! Every pass is linear in the input, so a large HTML file never stalls the
//! page's build.

use std::collections::HashMap;

/// A picture to put in the page in place of a link: its media type and
/// bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Embedded {
    /// `image/png`, `image/svg+xml`, ...
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl Embedded {
    /// The picture as a `data:` URL.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, crate::base64::encode(&self.bytes))
    }
}

/// The pictures a page's images show, by the link each is written with.
pub type Images = HashMap<String, Embedded>;

/// What kind of content is being cleaned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    /// Markdown's output and the HTML in it: `style` elements go too.
    Fragment,
    /// An HTML file: its `style` elements stay (cleaned), so it prints as
    /// its author styled it.
    Document,
}

/// What [`sanitize`] found besides the markup: an HTML file's `<title>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub html: String,
    pub title: Option<String>,
}

/// Elements kept, with their allowed attributes ([`attribute_allowed`]).
const KEPT: &[&str] = &[
    "a", "abbr", "address", "article", "aside", "b", "bdi", "bdo", "blockquote", "br", "caption", "center",
    "cite", "code", "col", "colgroup", "dd", "del", "details", "dfn", "div", "dl", "dt", "em", "figcaption",
    "figure", "font", "footer", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hgroup", "hr", "i", "img", "ins",
    "kbd", "label", "li", "main", "mark", "nav", "ol", "p", "pre", "q", "rp", "rt", "ruby", "s", "samp",
    "section", "small", "span", "strike", "strong", "sub", "summary", "sup", "table", "tbody", "td", "tfoot",
    "th", "thead", "time", "tr", "tt", "u", "ul", "var", "wbr",
];

/// Elements dropped with everything in them. Every element a browser reads
/// as raw text is here (or, for `style` in a [`Flavor::Document`], handled
/// on its own), so no raw text reaches the page unescaped.
pub(crate) const DROPPED_WHOLE: &[&str] = &[
    "applet", "audio", "canvas", "frameset", "iframe", "math", "noembed", "noframes", "noscript", "object",
    "plaintext", "portal", "script", "select", "style", "svg", "template", "textarea", "title", "video", "xmp",
];

/// Void elements: no end tag, never on the open stack.
const VOID: &[&str] = &["br", "col", "hr", "img", "wbr"];

/// Clean `html` for the print page. Pictures for `img` come from `images`
/// by their `src`, else a `data:` image of their own; anything else prints
/// the alt text.
pub fn sanitize(html: &str, flavor: Flavor, images: &Images) -> Cleaned {
    let mut cleaner = Cleaner::new(html.len(), flavor, images);
    cleaner.run(html);
    let Cleaner { mut out, open, title, .. } = cleaner;
    for name in open.iter().rev() {
        out.push_str("</");
        out.push_str(name);
        out.push('>');
    }
    Cleaned { html: out, title }
}

/// The `src` of every `img` the page for `html` would show, as [`sanitize`]
/// reads it (so each is the key it looks up in [`Images`]), each once. A
/// `data:` picture carries itself and isn't listed.
pub fn image_sources(html: &str, flavor: Flavor) -> Vec<String> {
    let images = Images::new();
    let mut cleaner = Cleaner::new(0, flavor, &images);
    cleaner.sources = Some(Vec::new());
    cleaner.run(html);
    cleaner.sources.unwrap_or_default()
}

/// Where an end tag starts, and where the text after it begins.
type EndTag = (usize, usize);

struct Cleaner<'a> {
    out: String,
    /// The elements the content opened and hasn't closed, innermost last.
    open: Vec<&'static str>,
    /// How many of each are in [`Self::open`], so an end tag for one that
    /// isn't open costs nothing however deep the stack.
    open_count: HashMap<&'static str, usize>,
    title: Option<String>,
    images: &'a Images,
    flavor: Flavor,
    /// Each raw-text element's next end tag, as last searched for: where the
    /// search started and what it found (`None`: there is none after it).
    /// Later searches from inside that stretch reuse it, so a thousand
    /// unclosed `<video>`s cost one scan, not a thousand.
    closes: HashMap<&'static str, (usize, Option<EndTag>)>,
    /// [`image_sources`]: the pictures' links, gathered instead of drawn.
    sources: Option<Vec<String>>,
}

impl<'a> Cleaner<'a> {
    fn new(capacity: usize, flavor: Flavor, images: &'a Images) -> Self {
        Cleaner {
            out: String::with_capacity(capacity),
            open: Vec::new(),
            open_count: HashMap::new(),
            title: None,
            images,
            flavor,
            closes: HashMap::new(),
            sources: None,
        }
    }

    fn run(&mut self, html: &str) {
        let bytes = html.as_bytes();
        let mut at = 0;
        while at < html.len() {
            let Some(lt) = html[at..].find('<').map(|i| at + i) else {
                self.text(&html[at..]);
                break;
            };
            self.text(&html[at..lt]);
            let rest = &html[lt..];
            if let Some(comment) = rest.strip_prefix("<!--") {
                at = comment.find("-->").map_or(html.len(), |i| lt + 4 + i + 3);
            } else if rest.starts_with("<![CDATA[") {
                at = rest.find("]]>").map_or(html.len(), |i| lt + i + 3);
            } else if rest.starts_with("<!") || rest.starts_with("<?") {
                at = rest.find('>').map_or(html.len(), |i| lt + i + 1);
            } else if rest.starts_with("</") && bytes.get(lt + 2).is_some_and(u8::is_ascii_alphabetic) {
                let (name, end) = tag_name(html, lt + 2);
                at = html[end..].find('>').map_or(html.len(), |i| end + i + 1);
                self.end_tag(&name);
            } else if bytes.get(lt + 1).is_some_and(u8::is_ascii_alphabetic) {
                let (tag, end) = parse_start_tag(html, lt + 1);
                at = self.start_tag(tag, html, lt, end);
            } else {
                self.out.push_str("&lt;");
                at = lt + 1;
            }
        }
    }

    /// Text between tags: `<` and `>` escaped, a `&` kept only where it
    /// starts a character reference.
    fn text(&mut self, text: &str) {
        escape_text_into(&mut self.out, text);
    }

    /// A start tag has been read from `lt` up to `at`: keep, unwrap or drop
    /// it, and say where reading goes on.
    fn start_tag(&mut self, tag: StartTag, html: &str, lt: usize, at: usize) -> usize {
        let name = tag.name.as_str();
        if let Some(raw) = raw_text_name(name, self.flavor) {
            // A browser reads these to their end tag whatever the start
            // tag says (`<script/>` included), so they're dropped the same.
            let Some((inner_end, next)) = self.raw_text_end(html, at, raw) else {
                if self.flavor == Flavor::Fragment {
                    // Never closed: in Markdown that is prose naming a tag.
                    // It prints as written, and so does what follows.
                    escape_all_into(&mut self.out, &html[lt..at]);
                    return at;
                }
                return html.len();
            };
            let inner = &html[at..inner_end];
            match raw {
                "title" if self.title.is_none() => {
                    let title = decode_entities(inner).split_whitespace().collect::<Vec<_>>().join(" ");
                    self.title = Some(title).filter(|t| !t.is_empty());
                }
                "style" if self.flavor == Flavor::Document => {
                    self.out.push_str("<style>");
                    self.out.push_str(&clean_css(inner).replace('<', "\\3C "));
                    self.out.push_str("</style>");
                }
                _ => {}
            }
            return next;
        }
        if name == "img" {
            self.image(&tag);
            return at;
        }
        let Some(name) = KEPT.iter().copied().find(|k| *k == name) else {
            // Unwrapped: the tag goes, what it holds stays (html, head, body,
            // form, button, unknown elements).
            return at;
        };
        self.out.push('<');
        self.out.push_str(name);
        for (attr, value) in &tag.attrs {
            // A `details` prints open whatever it says (below).
            if name == "details" && attr == "open" {
                continue;
            }
            let Some(value) = clean_attribute(name, attr, value.as_deref()) else {
                continue;
            };
            self.out.push(' ');
            self.out.push_str(attr);
            if let Some(value) = value {
                self.out.push_str("=\"");
                escape_attr_into(&mut self.out, &value);
                self.out.push('"');
            }
        }
        match name {
            "a" => self.out.push_str(" rel=\"noopener noreferrer\""),
            // Closed, a browser prints only its summary.
            "details" => self.out.push_str(" open"),
            _ => {}
        }
        self.out.push('>');
        if !VOID.contains(&name) {
            self.open.push(name);
            *self.open_count.entry(name).or_default() += 1;
        }
        at
    }

    /// Where the raw text of `name` that starts at `at` ends, and where the
    /// text after its end tag begins; `None` when it is never closed.
    fn raw_text_end(&mut self, html: &str, at: usize, name: &'static str) -> Option<(usize, usize)> {
        if let Some(&(from, found)) = self.closes.get(name) {
            if from <= at && found.is_none_or(|(start, _)| start >= at) {
                return found;
            }
        }
        let found = find_end_tag(html, at, name);
        self.closes.insert(name, (at, found));
        found
    }

    /// An end tag: closes the innermost open element of that name and those
    /// inside it; one the content never opened is dropped.
    fn end_tag(&mut self, name: &str) {
        if self.open_count.get(name).is_none_or(|n| *n == 0) {
            return;
        }
        let Some(at) = self.open.iter().rposition(|n| *n == name) else {
            return;
        };
        for name in self.open.drain(at..).rev() {
            self.out.push_str("</");
            self.out.push_str(name);
            self.out.push('>');
            if let Some(n) = self.open_count.get_mut(name) {
                *n -= 1;
            }
        }
    }

    /// An `img`: its picture from [`Images`] or its own `data:` link, else
    /// its alt text in the missing image's box.
    fn image(&mut self, tag: &StartTag) {
        let attr = |name: &str| tag.attrs.iter().find(|(n, _)| n == name).and_then(|(_, v)| v.clone());
        let alt = attr("alt").map(|a| decode_entities(&a)).unwrap_or_default();
        let src = attr("src").map(|s| decode_entities(&s));
        if let Some(sources) = self.sources.as_mut() {
            if let Some(src) = src.as_deref().map(str::trim).filter(|s| !s.is_empty() && !is_data_image(s)) {
                if !sources.iter().any(|s| s == src) {
                    sources.push(src.to_string());
                }
            }
            return;
        }
        let picture = src.as_deref().and_then(|src| match self.images.get(src.trim()) {
            Some(embedded) => Some(embedded.data_url()),
            None => is_data_image(src).then(|| src.trim().to_string()),
        });
        let Some(picture) = picture else {
            missing_image_into(&mut self.out, &alt);
            return;
        };
        self.out.push_str("<img src=\"");
        escape_attr_into(&mut self.out, &picture);
        self.out.push_str("\" alt=\"");
        escape_attr_into(&mut self.out, &alt);
        self.out.push('"');
        for name in ["title", "width", "height", "class", "align"] {
            if let Some(value) = attr(name).and_then(|v| clean_attribute("img", name, Some(&v)).flatten()) {
                self.out.push(' ');
                self.out.push_str(name);
                self.out.push_str("=\"");
                escape_attr_into(&mut self.out, &value);
                self.out.push('"');
            }
        }
        self.out.push('>');
    }
}

/// An image that couldn't be had: its alt text (or that it's an image) in a
/// dashed box, as the page's stylesheet draws `.missing-image`.
pub(crate) fn missing_image_into(out: &mut String, alt: &str) {
    let alt = alt.trim();
    out.push_str("<span class=\"missing-image\">");
    if alt.is_empty() {
        out.push_str("Image");
    } else {
        escape_attr_into(out, alt);
    }
    out.push_str("</span>");
}

/// Whether `src` is a `data:` link to a picture in a format a page draws.
fn is_data_image(src: &str) -> bool {
    starts_data_image(&src.trim().to_ascii_lowercase())
}

/// Whether `lower` (lowercased) starts as a `data:` picture does.
fn starts_data_image(lower: &str) -> bool {
    let Some(rest) = lower.strip_prefix("data:image/") else {
        return false;
    };
    ["png", "jpeg", "jpg", "gif", "webp", "svg+xml", "bmp"]
        .iter()
        .any(|kind| rest.strip_prefix(kind).is_some_and(|r| r.starts_with([';', ','])))
}

/// A start tag as read: its lowercased name and its attributes (names
/// lowercased, values raw, `None` for a bare attribute).
#[derive(Debug)]
struct StartTag {
    name: String,
    attrs: Vec<(String, Option<String>)>,
}

/// The tag name at `from`, lowercased, and where it ends.
fn tag_name(html: &str, from: usize) -> (String, usize) {
    let end = html[from..]
        .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        .map_or(html.len(), |i| from + i);
    (html[from..end].to_ascii_lowercase(), end)
}

/// A start tag whose name begins at `from` (just past `<`), and where the
/// text after it begins.
fn parse_start_tag(html: &str, from: usize) -> (StartTag, usize) {
    let (name, mut at) = tag_name(html, from);
    let bytes = html.as_bytes();
    let mut attrs = Vec::new();
    loop {
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b'/') {
            at += 1;
        }
        if at >= bytes.len() {
            break;
        }
        if bytes[at] == b'>' {
            at += 1;
            break;
        }
        let start = at;
        while at < bytes.len() && !bytes[at].is_ascii_whitespace() && !matches!(bytes[at], b'=' | b'>' | b'/') {
            at += 1;
        }
        // A `/` or `=` that starts a name is part of it (as a browser reads
        // `<a =x>`), so the loop always moves on.
        if at == start {
            at += 1;
        }
        let attr = html[start..at].to_ascii_lowercase();
        let mut p = at;
        while p < bytes.len() && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        let value = if bytes.get(p) == Some(&b'=') {
            p += 1;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            match bytes.get(p) {
                Some(&q @ (b'"' | b'\'')) => {
                    let end = html[p + 1..].find(q as char).map_or(html.len(), |i| p + 1 + i);
                    let value = html[p + 1..end].to_string();
                    at = (end + 1).min(html.len());
                    Some(value)
                }
                _ => {
                    let end = html[p..]
                        .find(|c: char| c.is_ascii_whitespace() || c == '>')
                        .map_or(html.len(), |i| p + i);
                    let value = html[p..end].to_string();
                    at = end;
                    Some(value)
                }
            }
        } else {
            None
        };
        if !attr.is_empty() && !attrs.iter().any(|(n, _): &(String, _)| *n == attr) {
            attrs.push((attr, value));
        }
    }
    (StartTag { name, attrs }, at)
}

/// Which raw-text element `name` is, in `flavor`: one [`sanitize`] reads
/// to its end tag and drops (or, `title` and a file's `style`, keeps apart).
fn raw_text_name(name: &str, flavor: Flavor) -> Option<&'static str> {
    if name == "title" {
        return Some("title");
    }
    if name == "style" && flavor == Flavor::Document {
        return Some("style");
    }
    DROPPED_WHOLE.iter().copied().find(|d| *d == name)
}

/// The end tag of element `name` at or after `at` (ASCII case ignored): where
/// it starts and where the text after it begins. One pass over the rest of
/// `html` at most.
fn find_end_tag(html: &str, at: usize, name: &str) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let close = format!("</{name}");
    let mut from = at;
    while let Some(start) = find_ignore_case(bytes, from, close.as_bytes()) {
        let end = start + close.len();
        if bytes.get(end).is_none_or(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/') {
            let after = html[end..].find('>').map_or(html.len(), |j| end + j + 1);
            return Some((start, after));
        }
        from = end;
    }
    None
}

/// The first `needle` (lowercase ASCII) in `hay` at or after `from`, ASCII
/// case ignored, without copying `hay`.
fn find_ignore_case(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let mut i = from;
    while i + needle.len() <= hay.len() {
        if hay[i].to_ascii_lowercase() == first
            && hay[i + 1..i + needle.len()].iter().zip(rest).all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The value `attr` of element `tag` keeps, re-cleaned: `None` drops the
/// attribute, `Some(None)` keeps it bare.
fn clean_attribute(tag: &str, attr: &str, value: Option<&str>) -> Option<Option<String>> {
    if !attribute_allowed(tag, attr) {
        return None;
    }
    let Some(value) = value else {
        return Some(None);
    };
    match attr {
        "href" => safe_href(&decode_entities(value)).map(Some),
        "style" => {
            let css = clean_css(&decode_entities(value));
            (!css.trim().is_empty()).then_some(Some(css))
        }
        _ => Some(Some(decode_entities(value))),
    }
}

/// Whether element `tag` keeps attribute `attr` (before its value is
/// looked at).
fn attribute_allowed(tag: &str, attr: &str) -> bool {
    const GLOBAL: &[&str] = &["class", "dir", "id", "lang", "style", "title"];
    const PRESENTATION: &[&str] = &[
        "align", "bgcolor", "border", "cellpadding", "cellspacing", "color", "face", "height", "nowrap", "size",
        "valign", "width",
    ];
    if GLOBAL.contains(&attr) || PRESENTATION.contains(&attr) {
        return true;
    }
    match tag {
        "a" => attr == "href",
        "ol" => matches!(attr, "start" | "reversed" | "type"),
        "ul" => attr == "type",
        "li" => attr == "value",
        "td" | "th" => matches!(attr, "colspan" | "rowspan" | "headers" | "scope" | "abbr"),
        "col" | "colgroup" => attr == "span",
        "details" => attr == "open",
        "time" | "del" | "ins" => attr == "datetime",
        "img" => matches!(attr, "alt" | "src"),
        _ => false,
    }
}

/// A link the page may hold: `http(s)`, `mailto` or an in-page `#`
/// fragment. Anything else (`javascript:`, `file:`, `data:`, a path that a
/// browser would read against the page's own location) is dropped.
fn safe_href(href: &str) -> Option<String> {
    let trimmed: String = href.chars().filter(|c| !c.is_control() && !c.is_whitespace()).collect();
    let lower = trimmed.to_ascii_lowercase();
    let ok = lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:") || lower.starts_with('#');
    ok.then(|| href.trim().to_string())
}

/// `css` with nothing that loads or runs. It is read in pieces, split at
/// each `;`, `{` and `}` that a browser reads as one (not in a string, a
/// comment, an escape or an unquoted `url(...)`), and a piece is dropped
/// whole when, read as a browser reads it (escapes decoded, comments and
/// spaces gone, case ignored), it holds `@import`, a `url()` that isn't a
/// `data:` picture or font, a function that loads a string (`image-set()`,
/// `image()`, `src()`) or an old script hook (`expression(`, `behavior:`,
/// `-moz-binding`, `javascript:`). The pieces around one keep the mark
/// between them, so no two ever join into a word that wasn't there:
/// cleaning again changes nothing. One pass, linear in `css`.
pub fn clean_css(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    for (piece, mark) in css_pieces(css) {
        if css_piece_is_safe(piece) {
            out.push_str(piece);
        }
        if let Some(mark) = mark {
            out.push(mark);
        }
    }
    out
}

/// `css` split after each `;`, `{` and `}` that is a token of its own
/// ([`css_token`]): each piece, and the mark that ended it (`None` for the
/// last).
fn css_pieces(css: &str) -> Vec<(&str, Option<char>)> {
    let bytes = css.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < bytes.len() {
        let (_, end) = css_token(css, i);
        if let mark @ (b';' | b'{' | b'}') = bytes[i] {
            out.push((&css[start..i], Some(mark as char)));
            start = end;
        }
        i = end;
    }
    if start < css.len() {
        out.push((&css[start..], None));
    }
    out
}

/// What [`css_token`] read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CssToken {
    Comment,
    /// Anything else, whole: a string, a name, an unquoted `url(...)`, or
    /// one character.
    Text,
}

/// The token of `css` that starts at byte `i`, and where it ends, cut where
/// a browser cuts it. Only what hides a `;`, a brace, a quote or a `/*` has
/// to be told apart: comments, strings, names (with their escapes) and the
/// unquoted `url(...)`, which is one token up to its `)`, with no strings or
/// comments in it. The rest goes a character at a time.
fn css_token(css: &str, i: usize) -> (CssToken, usize) {
    let bytes = css.as_bytes();
    let end = match bytes[i] {
        b'/' if bytes.get(i + 1) == Some(&b'*') => {
            let end = find_ignore_case(bytes, i + 2, b"*/").map_or(bytes.len(), |e| e + 2);
            return (CssToken::Comment, end);
        }
        q @ (b'"' | b'\'') => {
            let mut at = i + 1;
            loop {
                match bytes.get(at) {
                    None | Some(b'\n' | b'\r' | b'\x0c') => break at,
                    Some(b'\\') => at = css_escape_end(bytes, at),
                    Some(&c) if c == q => break at + 1,
                    Some(_) => at += 1,
                }
            }
        }
        // `<!--` is a token, so the `--` isn't the start of a name.
        b'<' if bytes[i..].starts_with(b"<!--") => i + 4,
        // `@url(` and `#url(` are a name and a parenthesis, never a URL.
        b'@' | b'#' => css_name_end(bytes, i + 1),
        _ => {
            let name = css_name_end(bytes, i);
            if name == i {
                i + 1
            } else if bytes.get(name) == Some(&b'(') && is_url_name(&css[i..name]) {
                let arg = name + 1 + bytes[name + 1..].iter().take_while(|b| is_css_space(**b)).count();
                match bytes.get(arg) {
                    // Quoted: a function, whose string is read as any other.
                    Some(b'"' | b'\'') => arg,
                    _ => css_url_end(bytes, arg),
                }
            } else {
                name
            }
        }
    };
    (CssToken::Text, end)
}

/// Where the name at `i` ends (`i` itself when none is there). A number with
/// its unit reads as one too: `1url(` isn't a URL to a browser either.
fn css_name_end(bytes: &[u8], mut i: usize) -> usize {
    while let Some(&b) = bytes.get(i) {
        match b {
            b'\\' if !matches!(bytes.get(i + 1), None | Some(b'\n' | b'\r' | b'\x0c')) => i = css_escape_end(bytes, i),
            // A NUL reads as U+FFFD, a letter like the rest past ASCII.
            b'-' | b'_' | 0 | 0x80.. => i += 1,
            b if b.is_ascii_alphanumeric() => i += 1,
            _ => break,
        }
    }
    i
}

/// Where an unquoted `url(`'s token ends, from its first character: past the
/// first `)` that isn't escaped (a browser skips a malformed one to there
/// too), or the end.
fn css_url_end(bytes: &[u8], mut i: usize) -> usize {
    while let Some(&b) = bytes.get(i) {
        match b {
            b')' => return i + 1,
            b'\\' => i = css_escape_end(bytes, i),
            _ => i += 1,
        }
    }
    i
}

/// Where the escape whose `\` is at `i` ends: up to six hex digits and one
/// white space after them, or the one character.
fn css_escape_end(bytes: &[u8], i: usize) -> usize {
    let start = i + 1;
    let digits = bytes[start..].iter().take(6).take_while(|b| b.is_ascii_hexdigit()).count();
    let end = start + digits;
    match bytes.get(end) {
        // A line break in two characters is one.
        Some(b'\r') if bytes.get(end + 1) == Some(&b'\n') => end + 2,
        Some(b) if digits == 0 || is_css_space(*b) => end + 1,
        _ => end,
    }
}

fn is_css_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// Whether a name, its escapes decoded, is `url`.
fn is_url_name(name: &str) -> bool {
    let mut decoded = String::new();
    css_decode_into(&mut decoded, name);
    decoded == "url"
}

/// A piece of CSS as a browser's tokens spell it, for [`css_piece_is_safe`]:
/// escapes decoded, comments and white space gone, ASCII lowercased.
fn css_normal(piece: &str) -> String {
    let mut out = String::with_capacity(piece.len());
    let mut i = 0;
    while i < piece.len() {
        // A token ends at an ASCII character or at the end; the one-character
        // kind is ASCII itself (the rest are names).
        let (token, end) = css_token(piece, i);
        if token != CssToken::Comment {
            css_decode_into(&mut out, &piece[i..end]);
        }
        i = end;
    }
    out
}

/// `text`, a token ([`css_token`]), into `out`: escapes decoded, white space
/// gone, ASCII lowercased.
fn css_decode_into(out: &mut String, text: &str) {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut hex = String::new();
                while hex.len() < 6 && chars.peek().is_some_and(char::is_ascii_hexdigit) {
                    hex.extend(chars.next());
                }
                if hex.is_empty() {
                    // `\` and a line break inside a string: nothing. Any
                    // other character: itself.
                    if let Some(next) = chars.next() {
                        if !matches!(next, '\n' | '\r' | '\x0c') {
                            out.push(next.to_ascii_lowercase());
                        }
                    }
                } else {
                    if chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                    let code = u32::from_str_radix(&hex, 16).unwrap_or(0);
                    let c = char::from_u32(code).filter(|c| *c != '\0').unwrap_or('\u{fffd}');
                    out.push(c.to_ascii_lowercase());
                }
            }
            c if c.is_whitespace() => {}
            c => out.push(c.to_ascii_lowercase()),
        }
    }
}

/// Whether a piece of CSS ([`css_pieces`]) loads or runs nothing.
fn css_piece_is_safe(piece: &str) -> bool {
    if !piece.contains(['@', '(', ':', '\\']) {
        return true;
    }
    let normal = css_normal(piece);
    const BLOCKED: &[&str] = &[
        "@import",
        "expression(",
        "behavior:",
        "-moz-binding",
        "javascript:",
        "vbscript:",
        "image-set(",
        "image(",
        "src(",
        "element(",
    ];
    if BLOCKED.iter().any(|b| normal.contains(b)) {
        return false;
    }
    // What each `url(` starts with says what it is, so nothing looks for its
    // `)`: a piece full of unclosed ones is still read once.
    normal.split("url(").skip(1).all(|arg| {
        let arg = arg.trim_start_matches(['"', '\'']);
        let font = ["data:font/", "data:application/font", "data:application/x-font"].iter().any(|p| arg.starts_with(p));
        font || starts_data_image(arg)
    })
}

/// `text` with the character references a page commonly uses decoded
/// (`&amp;`, `&lt;`, `&#38;`, `&#x26;`, ...). One it doesn't know stays as
/// written.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after.find(';').filter(|&e| e <= 32);
        let decoded = end.and_then(|e| {
            let name = &after[..e];
            let c = if let Some(num) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                u32::from_str_radix(num, 16).ok().and_then(char::from_u32)
            } else if let Some(num) = name.strip_prefix('#') {
                num.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{a0}'),
                    "colon" => Some(':'),
                    "tab" => Some('\t'),
                    "newline" => Some('\n'),
                    _ => None,
                }
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether `text` starts with a character reference (`amp;`, `#38;`,
/// `#x26;`), just past its `&`.
fn starts_reference(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    if bytes.first() == Some(&b'#') {
        i = 1;
        let hex = matches!(bytes.get(1), Some(b'x' | b'X'));
        if hex {
            i = 2;
        }
        let start = i;
        while i < bytes.len() && (if hex { bytes[i].is_ascii_hexdigit() } else { bytes[i].is_ascii_digit() }) {
            i += 1;
        }
        return i > start && bytes.get(i) == Some(&b';');
    }
    while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
        i += 1;
    }
    i > 0 && bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(i) == Some(&b';')
}

/// Text as page text: `<` and `>` escaped, and a `&` that doesn't start a
/// character reference.
fn escape_text_into(out: &mut String, text: &str) {
    for (i, c) in text.char_indices() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' if !starts_reference(&text[i + 1..]) => out.push_str("&amp;"),
            c => out.push(c),
        }
    }
}

/// An attribute value (already decoded) escaped for a double-quoted
/// attribute.
fn escape_attr_into(out: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

/// Plain text escaped for a page: every `&`, `<`, `>` and quote.
pub fn escape_all(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_attr_into(&mut out, text);
    out
}

/// [`escape_all`] into `out`.
fn escape_all_into(out: &mut String, text: &str) {
    escape_attr_into(out, text);
}
