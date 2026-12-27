//! Changed images, shown: the before and after versions of a picture, side by
//! side or as an onion skin (the new one over the old at half strength).
//!
//! - **What's shown.** A changed file whose name says it's a picture
//!   ([`previewable`]) and that has no text diff worth reading: a binary one,
//!   or one Git LFS keeps a pointer for. An SVG is text, and keeps its lines.
//! - **Where the bytes come from.** Each side is read on its own
//!   ([`ImageSpec`]) at the revision the changeset compares: the old blob, and
//!   the new one or the worktree's file, on a session worker
//!   ([`super::session`]).
//! - **What's known of them.** [`DiffImage::read`] takes the format and size
//!   from the header and refuses what would cost too much to decode. Decoding
//!   is the client's.
//! - **Where they go.** A preview is rows like any others
//!   ([`super::rows::Row::Image`]): the mode's button, a label for each
//!   version, then the picture. [`ImageLayout`] says where in them each
//!   version goes, in the pixels the client draws with ([`ImageSetup`]).
//!   Both are scaled alike and lined up at the top left, so a change in size
//!   shows as one.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::model::{Changeset, CommitScope, FileDiff, FileStatus, Fnv, Side};
use super::TargetKind;

/// The largest file a preview reads, per version. As base64 it still fits a
/// far daemon's answer.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// The most pixels a preview decodes, per version: 160 MB once decoded.
pub const MAX_IMAGE_PIXELS: u64 = 40_000_000;
/// The tallest a preview gets, in rows.
pub const MAX_IMAGE_ROWS: usize = 30;
/// The rows above a preview's picture: the button, and the labels.
pub const IMAGE_HEAD_ROWS: u16 = 2;
/// How strongly the new version shows over the old in an onion skin.
pub const ONION_OPACITY: f32 = 0.5;

/// The first line of a Git LFS pointer, which stands in for a file.
pub(crate) const LFS_POINTER: &str = "version https://git-lfs.github.com/spec/";

/// How a changed image shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageMode {
    #[default]
    SideBySide,
    /// The new version over the old, see-through.
    OnionSkin,
}

impl ImageMode {
    /// The other one, which is what the button switches to.
    pub fn other(self) -> Self {
        match self {
            ImageMode::SideBySide => ImageMode::OnionSkin,
            ImageMode::OnionSkin => ImageMode::SideBySide,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ImageMode::SideBySide => "Side by Side",
            ImageMode::OnionSkin => "Onion Skin",
        }
    }
}

/// A picture's file format, from its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            ImageFormat::Png => "PNG",
            ImageFormat::Jpeg => "JPEG",
            ImageFormat::Gif => "GIF",
            ImageFormat::Webp => "WebP",
            ImageFormat::Bmp => "BMP",
        }
    }

    pub(crate) fn sniff(bytes: &[u8]) -> Option<ImageFormat> {
        match bytes {
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some(ImageFormat::Png),
            [0xff, 0xd8, 0xff, ..] => Some(ImageFormat::Jpeg),
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some(ImageFormat::Gif),
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(ImageFormat::Webp),
            [b'B', b'M', ..] => Some(ImageFormat::Bmp),
            _ => None,
        }
    }
}

/// Whether `path` names a picture a preview can show.
fn image_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, extension)) = name.rsplit_once('.') else { return false };
    let known = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];
    !stem.is_empty() && known.iter().any(|e| extension.eq_ignore_ascii_case(e))
}

/// Whether `file`'s change is to a picture, with nothing better to show for it.
/// A rename or a mode change alone has the same picture on both sides.
pub fn previewable(file: &FileDiff) -> bool {
    if file.omitted.is_some() || !image_path(&file.path) {
        return false;
    }
    let lfs = || file.hunks.iter().flat_map(|h| &h.lines).any(|l| l.text.starts_with(LFS_POINTER));
    file.binary || lfs()
}

/// One version of an image, to read: a blob, or the worktree's file (`rev:
/// None`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageSpec {
    pub path: String,
    pub rev: Option<String>,
}

/// The versions of a file a preview needs. `None` is a side the change doesn't
/// have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRequest {
    pub path: String,
    /// The change's, which its answer has to match.
    pub fingerprint: u64,
    pub old: Option<ImageSpec>,
    pub new: Option<ImageSpec>,
}

impl ImageRequest {
    /// `file`'s versions, at the revisions `changeset` compares on a `kind`
    /// target ([`super::git::collect`]).
    pub fn of(changeset: &Changeset, kind: TargetKind, file: &FileDiff) -> ImageRequest {
        let new_rev = match (&changeset.scope, kind) {
            (CommitScope::Commit(sha), _) => Some(sha.clone()),
            (CommitScope::All, TargetKind::Review) => Some(changeset.head.clone()),
            (CommitScope::All, TargetKind::Workspace) | (CommitScope::Uncommitted, _) => None,
        };
        ImageRequest {
            path: file.path.clone(),
            fingerprint: file.fingerprint,
            old: (file.status != FileStatus::Added).then(|| ImageSpec {
                path: file.old_path.clone().unwrap_or_else(|| file.path.clone()),
                rev: Some(changeset.base.clone()),
            }),
            new: (file.status != FileStatus::Deleted).then(|| ImageSpec { path: file.path.clone(), rev: new_rev }),
        }
    }
}

/// A file's bytes, as base64 on the wire.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageBytes(pub Vec<u8>);

impl fmt::Debug for ImageBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ImageBytes({} bytes)", self.0.len())
    }
}

impl Serialize for ImageBytes {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&crate::base64::encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for ImageBytes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        crate::base64::decode(&text).map(ImageBytes).ok_or_else(|| serde::de::Error::custom("not base64"))
    }
}

/// `n` bytes, as a label has it.
pub(crate) fn file_size(n: usize) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// One version of a picture, not decoded: what its header says, and its bytes
/// while they're held.
#[derive(Clone, PartialEq, Eq)]
pub struct DiffImage {
    /// A hash of the bytes: the same picture has the same one.
    pub id: u64,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    /// The file's size.
    pub size: usize,
    /// Let go of when the picture is far from view and there are many.
    bytes: Option<Arc<Vec<u8>>>,
}

impl fmt::Debug for DiffImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DiffImage({:x} {})", self.id, self.summary())
    }
}

impl DiffImage {
    /// Read a file's header, or say why it can't be shown.
    pub fn read(bytes: Vec<u8>) -> Result<DiffImage, String> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(too_large(bytes.len()));
        }
        if bytes.starts_with(LFS_POINTER.as_bytes()) {
            return Err("Git LFS hasn't downloaded it".to_string());
        }
        let format = ImageFormat::sniff(&bytes).ok_or("it isn't a picture Shelbi can read")?;
        let (width, height) = dimensions(format, &bytes)
            .filter(|(w, h)| *w > 0 && *h > 0)
            .ok_or_else(|| format!("its {} header is damaged", format.label()))?;
        if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
            return Err(format!("it's too large to show ({width} × {height})"));
        }
        let mut hash = Fnv::new();
        hash.write(&bytes);
        Ok(DiffImage { id: hash.finish(), format, width, height, size: bytes.len(), bytes: Some(Arc::new(bytes)) })
    }

    /// The file, while it's held.
    pub fn bytes(&self) -> Option<&Arc<Vec<u8>>> {
        self.bytes.as_ref()
    }

    /// Let go of the bytes. What's known of the picture stays, and so does its
    /// place in the rows.
    pub(super) fn release(&mut self) {
        self.bytes = None;
    }

    /// `640 × 480 · 12.3 KB`.
    pub fn summary(&self) -> String {
        format!("{} × {} · {}", self.width, self.height, file_size(self.size))
    }
}

/// Why a file of `size` bytes isn't read.
pub(super) fn too_large(size: usize) -> String {
    format!("it's too large to show ({}, over {} MB)", file_size(size), MAX_IMAGE_BYTES / (1024 * 1024))
}

/// A picture's size in pixels, from its header.
pub(crate) fn dimensions(format: ImageFormat, b: &[u8]) -> Option<(u32, u32)> {
    let be16 = |at: usize| Some(u32::from(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?)));
    let le16 = |at: usize| Some(u32::from(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?)));
    let be32 = |at: usize| Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let le32 = |at: usize| Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?));
    let le24 = |at: usize| Some(le16(at)? | (u32::from(*b.get(at + 2)?) << 16));
    match format {
        ImageFormat::Png if b.get(12..16)? != b"IHDR" => None,
        ImageFormat::Png => Some((be32(16)?, be32(20)?)),
        ImageFormat::Gif => Some((le16(6)?, le16(8)?)),
        // The height is negative for a picture stored top down.
        ImageFormat::Bmp => Some((le32(18)?, (le32(22)? as i32).unsigned_abs())),
        ImageFormat::Webp => match b.get(12..16)? {
            b"VP8 " => Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff)),
            b"VP8L" => {
                let bits = le32(21)?;
                Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
            }
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            _ => None,
        },
        ImageFormat::Jpeg => {
            let mut at = 2;
            let mut turned = false;
            loop {
                // Any number of 0xff may pad a marker.
                if *b.get(at)? != 0xff {
                    return None;
                }
                let marker = *b.get(at + 1)?;
                match marker {
                    0xff => at += 1,
                    // Markers with nothing after them.
                    0x01 | 0xd0..=0xd8 => at += 2,
                    // Start of frame, all but the tables that share its range.
                    0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                        let (width, height) = (be16(at + 7)?, be16(at + 5)?);
                        return Some(if turned { (height, width) } else { (width, height) });
                    }
                    // The picture's data, or its end, before any frame.
                    0xd9 | 0xda => return None,
                    _ => {
                        let end = at + 2 + be16(at + 2)? as usize;
                        if marker == 0xe1 {
                            turned |= b.get(at + 4..end).is_some_and(exif_turns);
                        }
                        at = end;
                    }
                }
            }
        }
    }
}

/// Whether a JPEG's Exif block says to show the picture turned on its side, as
/// a phone held upright leaves it. The decoders turn it, so its size is too.
fn exif_turns(block: &[u8]) -> bool {
    let orientation = || {
        let tiff = block.strip_prefix(b"Exif\0\0")?;
        let little = match tiff.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let short = |at: usize| {
            let two = tiff.get(at..at + 2)?.try_into().ok()?;
            Some(if little { u16::from_le_bytes(two) } else { u16::from_be_bytes(two) })
        };
        let long = |at: usize| {
            let four = tiff.get(at..at + 4)?.try_into().ok()?;
            Some(if little { u32::from_le_bytes(four) } else { u32::from_be_bytes(four) })
        };
        let directory = long(4)? as usize;
        let entry = (0..usize::from(short(directory)?))
            .map(|i| directory + 2 + i * 12)
            .find(|at| short(*at) == Some(0x0112))?;
        short(entry + 8)
    };
    matches!(orientation(), Some(5..=8))
}

/// A GIF cut after its first frame, so decoding an animation costs one
/// picture. Any other format, and a GIF this can't follow, is as it was.
pub fn first_frame(format: ImageFormat, bytes: &[u8]) -> Vec<u8> {
    let cut = (format == ImageFormat::Gif).then(|| first_gif_frame(bytes)).flatten();
    match cut {
        Some(end) => {
            let mut out = bytes[..end].to_vec();
            out.push(0x3b);
            out
        }
        None => bytes.to_vec(),
    }
}

/// Where the first frame of a GIF ends.
fn first_gif_frame(b: &[u8]) -> Option<usize> {
    let table = |flags: u8| if flags & 0x80 != 0 { 3usize << ((flags & 7) + 1) } else { 0 };
    // Data comes in blocks, each led by its length, until an empty one.
    let blocks = |mut at: usize| -> Option<usize> {
        loop {
            let len = usize::from(*b.get(at)?);
            at += 1 + len;
            if len == 0 {
                return Some(at);
            }
        }
    };
    let mut at = 13 + table(*b.get(10)?);
    loop {
        match *b.get(at)? {
            0x21 => at = blocks(at + 2)?,
            0x2c => {
                let data = at + 10 + table(*b.get(at + 9)?) + 1;
                return blocks(data);
            }
            _ => return None,
        }
    }
}

/// One side of a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageVersion {
    Image(DiffImage),
    /// The change has no such version: the image was added or deleted.
    Missing,
    /// There is one, and why it can't be shown.
    Failed(String),
}

impl ImageVersion {
    pub fn image(&self) -> Option<&DiffImage> {
        match self {
            ImageVersion::Image(image) => Some(image),
            _ => None,
        }
    }
}

/// How a client draws previews.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageSetup {
    /// The room for pictures across, and a row's height, in the pixels it
    /// draws with.
    pub width: f32,
    pub row: f32,
    /// The space between two pictures side by side.
    pub gap: f32,
    /// The longest side it can draw, in the picture's pixels.
    pub max_side: u32,
    pub formats: &'static [ImageFormat],
}

impl ImageSetup {
    /// Whether this client can draw `image`, or why not.
    pub fn check(&self, image: &DiffImage) -> Result<(), String> {
        if !self.formats.contains(&image.format) {
            return Err(format!("{} pictures can't be shown here", image.format.label()));
        }
        if image.width.max(image.height) > self.max_side {
            return Err(format!("it's too large to show ({} × {})", image.width, image.height));
        }
        Ok(())
    }
}

/// Where a version's picture goes, in pixels from the corner of the picture's
/// rows.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ImageRect {
    pub x: f32,
    pub width: f32,
    pub height: f32,
}

/// Where a preview's pictures go. Each starts at the top.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageLayout {
    /// The rows the pictures take, after [`IMAGE_HEAD_ROWS`].
    pub rows: u16,
    /// Where the second label starts, and the new version's picture when
    /// they're side by side.
    pub second: f32,
    pub old: Option<ImageRect>,
    pub new: Option<ImageRect>,
}

/// Lay out the versions `old` and `new` (each in pixels) for `setup`, at most
/// `max_rows` tall. They're scaled alike, and never up.
pub fn lay_out(
    old: Option<(u32, u32)>,
    new: Option<(u32, u32)>,
    mode: ImageMode,
    setup: &ImageSetup,
    max_rows: usize,
) -> ImageLayout {
    let second = ((setup.width + setup.gap) / 2.0).max(0.0);
    let onion = mode == ImageMode::OnionSkin && old.is_some() && new.is_some();
    let room = if onion { setup.width } else { (setup.width - setup.gap) / 2.0 }.max(1.0);
    let largest = |side: fn((u32, u32)) -> u32| old.into_iter().chain(new).map(side).max().unwrap_or(1).max(1) as f32;
    let (widest, tallest) = (largest(|s| s.0), largest(|s| s.1));
    let row = setup.row.max(1.0);
    let scale = 1f32.min(room / widest).min(max_rows.max(1) as f32 * row / tallest);
    let rect = |x: f32| {
        move |(w, h): (u32, u32)| ImageRect {
            x,
            width: (w as f32 * scale).max(1.0),
            height: (h as f32 * scale).max(1.0),
        }
    };
    ImageLayout {
        // A hair under a whole row is that row, not one more.
        rows: ((tallest * scale / row - 0.01).ceil().max(1.0) as usize).min(max_rows.max(1)) as u16,
        second,
        old: old.map(rect(0.0)),
        new: new.map(rect(if onion { 0.0 } else { second })),
    }
}

/// A file's preview, as a client draws it.
#[derive(Debug, Clone, Copy)]
pub struct ImagePreview<'a> {
    pub old: &'a ImageVersion,
    pub new: &'a ImageVersion,
    /// How it shows: side by side when there's only one version to show.
    pub mode: ImageMode,
    /// What the button switches to. `None` when there's one version, and so
    /// nothing to switch.
    pub button: Option<ImageMode>,
    pub layout: ImageLayout,
}

impl ImagePreview<'_> {
    pub fn version(&self, side: Side) -> &ImageVersion {
        match side {
            Side::Old => self.old,
            Side::New => self.new,
        }
    }

    /// What the first row says, before the button.
    pub fn title(&self) -> &'static str {
        match (self.old, self.new) {
            (ImageVersion::Missing, _) => "Image added",
            (_, ImageVersion::Missing) => "Image deleted",
            _ => self.mode.label(),
        }
    }

    /// The words over a version, naming a side that isn't there.
    pub fn label(&self, side: Side) -> String {
        let name = match (side, self.mode) {
            (Side::Old, _) => "Before".to_string(),
            (Side::New, ImageMode::SideBySide) => "After".to_string(),
            (Side::New, ImageMode::OnionSkin) => format!("After, over it at {:.0}%", ONION_OPACITY * 100.0),
        };
        match (self.version(side), side) {
            (ImageVersion::Image(image), _) => format!("{name} · {}", image.summary()),
            (ImageVersion::Missing, Side::Old) => format!("{name} · not there yet"),
            (ImageVersion::Missing, Side::New) => format!("{name} · deleted"),
            (ImageVersion::Failed(why), _) => format!("{name} · can't be shown: {why}"),
        }
    }
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;
