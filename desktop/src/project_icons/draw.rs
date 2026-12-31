//! An icon's file drawn at the size a place shows it: `n` × `n` device pixels,
//! the center square of the image, its transparency kept.
//!
//! - A raster image is scaled down from the source by averaging and then a
//!   Lanczos filter, over premultiplied color so a transparent edge doesn't
//!   bleed the color under it. An ICO's best picture is picked for the size
//!   ([`best_ico`]).
//! - An SVG is drawn at the size itself, cropped by its `viewBox`, or by its
//!   width and height without one.
//!
//! The file may be from a repository that isn't the user's own. An SVG opens
//! nothing: an image it links to by a path or a URL is left out, and one inside
//! it has the same limits as a file. There are no scripts to run. One whose
//! references multiply past [`MAX_NODES`], or nest past [`MAX_DEPTH`], isn't
//! drawn.
//!
//! Blocking: run it off the UI thread.

use std::collections::hash_map::{Entry, HashMap};
use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use image::imageops::{self, FilterType};
use image::{DynamicImage, ImageBuffer, ImageDecoder, ImageFormat, ImageReader, Limits, Rgba, RgbaImage};
use resvg::usvg::{self, roxmltree};
use resvg::{tiny_skia, usvg::ImageKind};
use shelbi_app::project_icon::{best_ico, inspect, IconFormat, IconProblem, MAX_SIDE};

/// The most elements an SVG may come to, with everything it refers to counted
/// each time it does.
const MAX_NODES: u64 = 200_000;
/// The deepest an SVG's elements may nest, what they refer to included. The
/// renderer goes down them by recursion.
const MAX_DEPTH: u32 = 200;
/// The stack an SVG is drawn on: a background thread's own is small.
const SVG_STACK: usize = 32 * 1024 * 1024;
/// The most memory a decoder may take: a [`MAX_SIDE`] square of 16-bit color.
const MAX_DECODE: u64 = MAX_SIDE as u64 * MAX_SIDE as u64 * 8 + 1024 * 1024;

/// An app icon's corners on macOS, as a share of its side: Apple's grid has
/// 185.4 on an 824 square (as `crate::elements::controls`' app icons do).
const CORNER: f32 = 185.4 / 824.0;
/// How many times finer than the icon its outline is drawn, to smooth it.
const FINER: u32 = 8;

type Floats = ImageBuffer<Rgba<f32>, Vec<f32>>;

/// The icon in `bytes`, `side` pixels square, in straight (not premultiplied)
/// RGBA.
pub fn draw(bytes: &[u8], side: u32) -> Result<RgbaImage, IconProblem> {
    let format = inspect(bytes)?;
    let raster = |bytes: &[u8], as_format| decode(bytes, as_format).map(|image| fit(&image, side));
    match format {
        IconFormat::Png => raster(bytes, ImageFormat::Png),
        IconFormat::Jpeg => raster(bytes, ImageFormat::Jpeg),
        IconFormat::Ico => {
            let one = best_ico(bytes, side).ok_or(IconProblem::Damaged(format))?;
            // The ICO decoder takes only some PNGs; the PNG one takes them all.
            match one.get(22..).filter(|picture| picture.starts_with(b"\x89PNG")) {
                Some(png) => raster(png, ImageFormat::Png),
                None => raster(&one, ImageFormat::Ico),
            }
        }
        IconFormat::Svg => std::thread::scope(|scope| {
            let drawing = std::thread::Builder::new()
                .name("project-icon-svg".into())
                .stack_size(SVG_STACK)
                .spawn_scoped(scope, || svg(bytes, side))
                .map_err(|e| IconProblem::Unreadable(e.to_string()))?;
            // A panic in the renderer is a file it can't draw.
            drawing.join().unwrap_or(Err(IconProblem::Damaged(format)))
        }),
    }
    .map_err(|why| match why {
        // Named as the file, not as the picture inside it.
        IconProblem::Damaged(_) => IconProblem::Damaged(format),
        why => why,
    })
}

fn decode(bytes: &[u8], format: ImageFormat) -> Result<DynamicImage, IconProblem> {
    let damaged = |_| IconProblem::Damaged(IconFormat::Png);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(damaged)?;
    let turned = decoder.orientation().map_err(damaged)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(damaged)?;
    image.apply_orientation(turned);
    Ok(image)
}

/// The center square of `image`, scaled to `side`.
fn fit(image: &DynamicImage, side: u32) -> RgbaImage {
    let from = image.width().min(image.height());
    let square = image.crop_imm((image.width() - from) / 2, (image.height() - from) / 2, from, from).into_rgba8();
    if from == side {
        return square;
    }
    // Averaged in whole blocks to a few times the size first: a filter over
    // the whole of a large image is slow, and no sharper.
    let block = (from / (side * 4)).max(1);
    let small = from / block;
    let edge = (from - small * block) / 2;
    let area = (block * block) as f32 * 255.0;
    let averaged = Floats::from_fn(small, small, |x, y| {
        let mut sum = [0.0f32; 4];
        for dy in 0..block {
            for dx in 0..block {
                let Rgba([r, g, b, a]) = *square.get_pixel(edge + x * block + dx, edge + y * block + dy);
                let alpha = f32::from(a);
                for (sum, c) in sum.iter_mut().zip([r, g, b]) {
                    *sum += f32::from(c) * alpha / 255.0;
                }
                sum[3] += alpha;
            }
        }
        Rgba(sum.map(|c| c / area))
    });
    let filter = if small < side { FilterType::CatmullRom } else { FilterType::Lanczos3 };
    let scaled = imageops::resize(&averaged, side, side, filter);
    RgbaImage::from_fn(side, side, |x, y| {
        let Rgba([r, g, b, a]) = *scaled.get_pixel(x, y);
        let a = a.clamp(0.0, 1.0);
        let byte = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round() as u8;
        // A filter may overshoot: no color is brighter than its alpha.
        let straight = |c: f32| if a > 0.0 { byte(c / a) } else { 0 };
        Rgba([straight(r), straight(g), straight(b), byte(a)])
    })
}

/// `icon` in the shape of a macOS app icon, a squircle as big as its box. That
/// only takes away: an icon's own edge inside the shape stays as it is.
pub fn rounded(mut icon: RgbaImage) -> RgbaImage {
    let side = icon.width();
    let Some(shape) = tiny_skia::Mask::new(side * FINER, side * FINER).zip(squircle((side * FINER) as f32)) else {
        return icon;
    };
    let (mut mask, outline) = shape;
    mask.fill_path(&outline, tiny_skia::FillRule::Winding, true, tiny_skia::Transform::identity());
    let row = mask.width() as usize;
    for (x, y, pixel) in icon.enumerate_pixels_mut() {
        let (left, top) = ((x * FINER) as usize, (y * FINER) as usize);
        let fine = FINER as usize;
        let sum: u32 = (top..top + fine)
            .flat_map(|y| &mask.data()[y * row + left..][..fine])
            .map(|inside| u32::from(*inside))
            .sum();
        // The smaller, not their product: an icon already in this shape isn't
        // thinned at its edge.
        pixel[3] = pixel[3].min((sum / (FINER * FINER)) as u8);
    }
    icon
}

/// Apple's continuous corners on a square of `side`: each starts about half
/// again as far along the edge as a round one would, and eases into it.
fn squircle(side: f32) -> Option<tiny_skia::Path> {
    // A corner in shares of its radius: how far each point is back along the
    // edge it comes in on, and on along the one it goes out on. It eases in,
    // turns, and eases out as it came.
    const START: f32 = 1.528_665;
    const EASE: [(f32, f32); 3] = [(1.088_493, 0.0), (0.868_407, 0.0), (0.631_494, 0.074_911)];
    const ROUND: (f32, f32) = (0.372_824, 0.169_060);
    let r = side * CORNER;
    // Clockwise: where each corner is, the way back along the edge into it, and
    // the way on along the edge out of it.
    let corners = [
        ((side, 0.0), (-1.0, 0.0), (0.0, 1.0)),
        ((side, side), (0.0, -1.0), (-1.0, 0.0)),
        ((0.0, side), (1.0, 0.0), (0.0, -1.0)),
        ((0.0, 0.0), (0.0, 1.0), (1.0, 0.0)),
    ];
    let mut path = tiny_skia::PathBuilder::new();
    for (n, ((x, y), back, on)) in corners.into_iter().enumerate() {
        let at = |(back_by, on_by): (f32, f32)| {
            (x + r * (back.0 * back_by + on.0 * on_by), y + r * (back.1 * back_by + on.1 * on_by))
        };
        let turned = |(a, b): (f32, f32)| at((b, a));
        let start = at((START, 0.0));
        match n {
            0 => path.move_to(start.0, start.1),
            _ => path.line_to(start.0, start.1),
        }
        let mut curve = |a: (f32, f32), b: (f32, f32), to: (f32, f32)| path.cubic_to(a.0, a.1, b.0, b.1, to.0, to.1);
        curve(at(EASE[0]), at(EASE[1]), at(EASE[2]));
        curve(at(ROUND), turned(ROUND), turned(EASE[2]));
        curve(turned(EASE[1]), turned(EASE[0]), turned((START, 0.0)));
    }
    path.close();
    path.finish()
}

/// `icon` with room made in its bottom right corner for the dot that says its
/// project is working: the tab shows round the dot, whatever its background.
/// `center` and `radius` are the room's, as shares of the side.
pub fn notched(icon: &RgbaImage, center: f32, radius: f32) -> RgbaImage {
    let side = icon.width() as f32;
    let mut out = icon.clone();
    for (x, y, pixel) in out.enumerate_pixels_mut() {
        let away = |v: u32| v as f32 + 0.5 - center * side;
        let outside = (away(x).hypot(away(y)) - radius * side + 0.5).clamp(0.0, 1.0);
        pixel[3] = (f32::from(pixel[3]) * outside).round() as u8;
    }
    out
}

/// What [`notched`] took from `whole`: drawn over `notched` it gives `whole`
/// back, and drawn over it at some opacity, the room filled in by that much.
pub fn piece(whole: &RgbaImage, notched: &RgbaImage) -> RgbaImage {
    let mut out = whole.clone();
    for (pixel, left) in out.pixels_mut().zip(notched.pixels()) {
        let (all, left) = (f32::from(pixel[3]), f32::from(left[3]));
        pixel[3] = if all > left { (255.0 * (all - left) / (255.0 - left)).round() as u8 } else { 0 };
    }
    out
}

fn svg(bytes: &[u8], side: u32) -> Result<RgbaImage, IconProblem> {
    let damaged = || IconProblem::Damaged(IconFormat::Svg);
    let text = std::str::from_utf8(bytes).map_err(|_| damaged())?;
    let too_complex = || IconProblem::Unreadable("it\u{2019}s too complex to draw".into());
    if nests_too_deep(text) {
        return Err(too_complex());
    }
    let parse = |text| {
        let options = roxmltree::ParsingOptions { allow_dtd: true, nodes_limit: MAX_NODES as u32, ..Default::default() };
        roxmltree::Document::parse_with_options(text, options)
    };
    let doc = parse(text).map_err(|_| damaged())?;
    if too_much(&doc) {
        return Err(too_complex());
    }
    // With a viewBox the picture is all of it, whatever box the width and
    // height would fit it into.
    let bare = without_size(text, &doc);
    let doc = match &bare {
        Some(bare) => parse(bare).map_err(|_| damaged())?,
        None => doc,
    };
    let words = doc.descendants().any(|node| node.tag_name().name() == "text");
    let tree = usvg::Tree::from_xmltree(&doc, &options(words)).map_err(|_| damaged())?;

    let (width, height) = (tree.size().width(), tree.size().height());
    let scale = side as f32 / width.min(height);
    let center = |length: f32| (side as f32 - length * scale) / 2.0;
    let place = tiny_skia::Transform::from_row(scale, 0.0, 0.0, scale, center(width), center(height));
    let mut canvas = tiny_skia::Pixmap::new(side, side).ok_or_else(damaged)?;
    resvg::render(&tree, place, &mut canvas.as_mut());
    Ok(RgbaImage::from_fn(side, side, |x, y| {
        let c = canvas.pixel(x, y).map(|c| c.demultiply());
        Rgba(c.map_or([0; 4], |c| [c.red(), c.green(), c.blue(), c.alpha()]))
    }))
}

/// `text` without its `<svg>`'s width, height and `preserveAspectRatio`, when
/// it has a viewBox.
fn without_size(text: &str, doc: &roxmltree::Document<'_>) -> Option<String> {
    let root = doc.root_element();
    root.attribute("viewBox")?;
    let mut cut: Vec<_> = root
        .attributes()
        .filter(|a| a.namespace().is_none() && matches!(a.name(), "width" | "height" | "preserveAspectRatio"))
        .map(|a| a.range())
        .collect();
    cut.sort_by_key(|range| std::cmp::Reverse(range.start));
    let mut out = text.to_string();
    for range in cut {
        out.replace_range(range, "");
    }
    Some(out)
}

/// Whether `text`'s elements nest past [`MAX_DEPTH`], told before it's parsed:
/// the parser goes down them by recursion too. An entity that isn't plain text
/// counts as that deep, since it could hold any number.
fn nests_too_deep(text: &str) -> bool {
    let mut rest = text;
    let mut depth = 0u32;
    let past = |text: &'_ str, end: &str| text.find(end).map(|at| at + end.len());
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        let next = if rest.starts_with("<!--") {
            past(rest, "-->")
        } else if rest.starts_with("<![CDATA[") {
            past(rest, "]]>")
        } else if rest.starts_with("<?") {
            past(rest, "?>")
        } else if rest.starts_with("<!ENTITY") {
            let Some(open) = rest.find(['"', '\'']) else { return false };
            let quote = &rest[open..=open];
            let Some(len) = rest[open + 1..].find(quote) else { return false };
            if rest[open + 1..open + 1 + len].contains(['<', '&']) {
                return true;
            }
            Some(open + len + 2)
        } else if rest.starts_with("<!") {
            Some(2)
        } else if rest.starts_with("</") {
            depth = depth.saturating_sub(1);
            Some(2)
        } else {
            // To the tag's end, past any `>` in a quoted value.
            let mut quote = None;
            let end = rest.bytes().position(|b| match quote {
                Some(open) => {
                    if b == open {
                        quote = None;
                    }
                    false
                }
                None if b == b'"' || b == b'\'' => {
                    quote = Some(b);
                    false
                }
                None => b == b'>',
            });
            if end.is_some_and(|end| !rest[..end].ends_with('/')) {
                depth += 1;
                if depth > MAX_DEPTH {
                    return true;
                }
            }
            end.map(|end| end + 1)
        };
        let Some(next) = next else { return false };
        rest = &rest[next..];
    }
    false
}

/// Whether drawing `doc` would take more than [`MAX_NODES`] elements or go
/// deeper than [`MAX_DEPTH`], counting what each `<use>`, mask, pattern and the
/// like refers to each time, or a filter has an absurd number of steps.
fn too_much(doc: &roxmltree::Document<'_>) -> bool {
    let ids: HashMap<&str, roxmltree::Node<'_, '_>> =
        doc.descendants().filter_map(|node| Some((node.attribute("id")?, node))).collect();
    let mut known: HashMap<roxmltree::NodeId, Option<(u64, u32)>> = HashMap::new();
    // Deepest first, so what an element holds is known before it. What it
    // refers to is walked with a stack, not by recursion: a file could go
    // deeper than a thread's own.
    let mut todo = vec![(doc.root(), false)];
    while let Some((node, ready)) = todo.pop() {
        if ready {
            let parts = node.children().chain(refers_to(node, &ids));
            let (mut sum, mut depth) = (1u64, 0);
            for part in parts {
                // One still being counted is a loop, which isn't followed.
                let (inside, below) = known.get(&part.id()).copied().flatten().unwrap_or_default();
                sum = sum.saturating_add(inside);
                depth = depth.max(below + 1);
            }
            if sum > MAX_NODES || depth > MAX_DEPTH {
                return true;
            }
            known.insert(node.id(), Some((sum, depth)));
        } else if let Entry::Vacant(unknown) = known.entry(node.id()) {
            unknown.insert(None);
            todo.push((node, true));
            todo.extend(node.children().chain(refers_to(node, &ids)).map(|part| (part, false)));
        }
    }
    let steps = |node: roxmltree::Node<'_, '_>| node.attribute("numOctaves").and_then(|n| n.trim().parse::<f32>().ok());
    doc.descendants().filter_map(steps).any(|steps| steps > 16.0)
}

/// The elements `node`'s attributes refer to: `#id` in an href, `url(#id)`
/// anywhere.
fn refers_to<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    ids: &HashMap<&str, roxmltree::Node<'a, 'i>>,
) -> Vec<roxmltree::Node<'a, 'i>> {
    let mut out = Vec::new();
    for attribute in node.attributes() {
        let value = attribute.value().trim();
        if attribute.name() == "href" {
            out.extend(value.strip_prefix('#').and_then(|id| ids.get(id)));
        }
        for part in value.split("url(").skip(1) {
            let id = part.split(')').next().unwrap_or_default().trim().trim_matches(['"', '\'']);
            out.extend(id.strip_prefix('#').and_then(|id| ids.get(id)));
        }
    }
    out
}

/// How an icon's SVG is read: no file or URL is opened. The system's fonts are
/// read once, for the first icon with words in it.
fn options(words: bool) -> usvg::Options<'static> {
    static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    let mut options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, data, _| match inspect(&data) {
                Ok(IconFormat::Png) => Some(ImageKind::PNG(data)),
                Ok(IconFormat::Jpeg) => Some(ImageKind::JPEG(data)),
                _ => None,
            }),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    if words {
        options.fontdb = FONTS
            .get_or_init(|| {
                let mut fonts = usvg::fontdb::Database::new();
                fonts.load_system_fonts();
                Arc::new(fonts)
            })
            .clone();
    }
    options
}

#[cfg(test)]
#[path = "draw_tests.rs"]
mod tests;
