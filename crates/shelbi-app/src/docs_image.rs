//! An image to add to a document ([`DocsRequest::Attach`]): reading and
//! checking its file, naming it in the docs, and the Markdown that shows it.
//!
//! What's in the file says what it is, not its name: a text file called
//! `shot.png` is refused, and a picture is stored under the extension its
//! format has, so every client can draw it.
//!
//! [`DocsRequest::Attach`]: crate::docs::DocsRequest::Attach

use std::io::Read;
use std::path::Path;

use shelbi_state::changelog::attachments::{escape_alt, format_size, has_image_extension, safe_name};

use crate::diff::image::{ImageBytes, ImageFormat, MAX_IMAGE_BYTES};
use crate::docs::{DocsFailure, FailureKind};

/// The largest image a document takes: what a client reads to show one, and
/// what fits in one request to the hub.
pub const MAX_BYTES: usize = MAX_IMAGE_BYTES;

/// The formats a document takes, as a refusal lists them.
const FORMATS: &str = "PNG, JPEG, GIF, WebP or SVG";

/// An image read from a file, ready to send to the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewImage {
    pub name: String,
    pub alt: String,
    pub image: ImageBytes,
}

/// Read the image at `file`, on this machine. Its alt text is `alt`, else the
/// file's name without its extension.
pub fn read(file: &Path, alt: Option<&str>) -> Result<NewImage, DocsFailure> {
    let shown = file.display();
    let fail = |kind, message| DocsFailure { kind, message, setup: None, moved_to: None };
    let unread = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => fail(FailureKind::NotFound, format!("there's no file at {shown}")),
        _ => fail(FailureKind::Failed, format!("reading {shown}: {e}")),
    };
    let meta = std::fs::metadata(file).map_err(unread)?;
    if !meta.is_file() {
        return Err(fail(FailureKind::Invalid, format!("{shown} isn't a file")));
    }
    if meta.len() > MAX_BYTES as u64 {
        return Err(fail(FailureKind::Invalid, format!("{shown} {}", too_big(meta.len()))));
    }
    let mut bytes = Vec::new();
    // One more than fits, for a file that's growing.
    std::fs::File::open(file).and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)).map_err(unread)?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = stored_name(&name, &bytes).map_err(|e| fail(FailureKind::Invalid, e))?;
    let alt = alt.map(one_line).filter(|a| !a.is_empty());
    let alt = alt.unwrap_or_else(|| one_line(&file.file_stem().unwrap_or_default().to_string_lossy()));
    Ok(NewImage { name, alt, image: ImageBytes(bytes) })
}

/// The name an image called `name` is stored under: safe in a path and a
/// link, with an extension its format has. Refused, with why, when `bytes`
/// aren't an image or are too many.
pub fn stored_name(name: &str, bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > MAX_BYTES {
        return Err(format!("{name} {}", too_big(bytes.len() as u64)));
    }
    let Some(extensions) = extensions(bytes) else {
        return Err(format!("{name} isn't an image the docs can show ({FORMATS})"));
    };
    let name = safe_name(name);
    let has = |e: &&str| name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(e));
    if extensions.iter().any(has) {
        return Ok(name);
    }
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) if has_image_extension(&name) => stem,
        _ => name.as_str(),
    };
    Ok(format!("{stem}.{}", extensions[0]))
}

/// The Markdown that shows the image at `link`.
pub fn markdown(alt: &str, link: &str) -> String {
    format!("![{}]({link})", escape_alt(&one_line(alt)))
}

fn too_big(size: u64) -> String {
    format!("is {}; an image in the docs can be at most {}", format_size(size), format_size(MAX_BYTES as u64))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The extensions of the format `bytes` are in, the usual one first; `None`
/// when it isn't one the docs take.
fn extensions(bytes: &[u8]) -> Option<&'static [&'static str]> {
    match ImageFormat::sniff(bytes) {
        Some(ImageFormat::Png) => Some(&["png"]),
        Some(ImageFormat::Jpeg) => Some(&["jpg", "jpeg"]),
        Some(ImageFormat::Gif) => Some(&["gif"]),
        Some(ImageFormat::Webp) => Some(&["webp"]),
        Some(ImageFormat::Bmp) => None,
        None => is_svg(bytes).then_some(&["svg"]),
    }
}

/// Whether `bytes` are an SVG document: its first element is `<svg>`.
fn is_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    // Past the XML declaration, comments and the doctype.
    loop {
        let end = match rest {
            r if r.starts_with("<?") => "?>",
            r if r.starts_with("<!--") => "-->",
            r if r.starts_with("<!DOCTYPE") && r.contains(".dtd\" [") => "]>",
            r if r.starts_with("<!DOCTYPE") => ">",
            _ => break,
        };
        let Some(at) = rest.find(end) else {
            return false;
        };
        rest = rest[at + end.len()..].trim_start();
    }
    rest.strip_prefix("<svg").is_some_and(|r| r.starts_with(|c: char| c.is_whitespace() || c == '>'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";

    #[test]
    fn a_name_is_made_safe_and_gets_its_formats_extension() {
        for (name, bytes, stored) in [
            ("needs-you.png", PNG, "needs-you.png"),
            ("Needs You (dark).PNG", PNG, "Needs-You-dark.PNG"),
            ("shot", PNG, "shot.png"),
            ("shot.v2", PNG, "shot.v2.png"),
            ("photo.jpeg", b"\xff\xd8\xff\xe0", "photo.jpeg"),
            ("photo.png", b"\xff\xd8\xff\xe0", "photo.jpg"),
            ("a.gif", b"GIF89a..", "a.gif"),
            ("a.webp", b"RIFF\0\0\0\0WEBP", "a.webp"),
        ] {
            assert_eq!(stored_name(name, bytes).unwrap(), stored);
        }
        // From a script of an agent's own, not from a file's name.
        let climbing = stored_name("../../x.png", PNG).unwrap();
        assert!(!climbing.contains('/') && !climbing.starts_with('.'), "{climbing}");
    }

    #[test]
    fn what_isnt_an_image_is_refused_whatever_its_called() {
        for bytes in [&b"hello"[..], b"", b"<html><svg></svg></html>", b"BM....", b"<svgx>", b"<!-- <svg>", b"%PDF-1.7"] {
            let said = stored_name("shot.png", bytes).unwrap_err();
            assert_eq!(said, "shot.png isn't an image the docs can show (PNG, JPEG, GIF, WebP or SVG)");
        }
        let mut big = PNG.to_vec();
        big.resize(MAX_BYTES + 1, 0);
        assert_eq!(stored_name("a.png", &big).unwrap_err(), "a.png is 10.0 MB; an image in the docs can be at most 10.0 MB");
    }

    #[test]
    fn an_svg_is_told_by_its_first_element() {
        for text in [
            "<svg xmlns=\"x\"/>",
            "\u{feff}<?xml version=\"1.0\"?>\n<!-- made by hand -->\n<!DOCTYPE svg PUBLIC \"x\" \"svg11.dtd\">\n<svg>",
            "<!DOCTYPE svg PUBLIC \"x\" \"svg11.dtd\" [\n<!ENTITY ns \"y\">\n]>\n<svg >",
        ] {
            assert_eq!(stored_name("a.svg", text.as_bytes()).unwrap(), "a.svg", "{text}");
        }
    }

    #[test]
    fn a_file_is_read_with_its_name_for_alt_text() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Needs You.png");
        std::fs::write(&file, PNG).unwrap();
        let read_as = |alt| read(&file, alt).unwrap();
        assert_eq!(
            read_as(None),
            NewImage { name: "Needs-You.png".into(), alt: "Needs You".into(), image: ImageBytes(PNG.to_vec()) }
        );
        assert_eq!(read_as(Some(" ")).alt, "Needs You");
        assert_eq!(markdown(&read_as(Some("Dark [v2]\n mode")).alt, "images/a.png"), "![Dark \\[v2\\] mode](images/a.png)");

        let kind = |path: &Path| read(path, None).unwrap_err().kind;
        assert_eq!(kind(&dir.path().join("gone.png")), FailureKind::NotFound);
        assert_eq!(kind(dir.path()), FailureKind::Invalid);
        let big = dir.path().join("big.png");
        std::fs::File::create(&big).unwrap().set_len(MAX_BYTES as u64 + 1).unwrap();
        assert_eq!(kind(&big), FailureKind::Invalid);
    }

    /// The largest image still fits in the one request it is sent in.
    #[test]
    fn the_largest_image_fits_a_request() {
        let encoded = MAX_BYTES.div_ceil(3) * 4;
        assert!(encoded + 64 * 1024 < shelbi_proto::control::MAX_CONTROL_FRAME_LEN);
    }
}
