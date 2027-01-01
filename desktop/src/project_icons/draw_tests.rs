use super::*;
use crate::project_icons::{BADGE_CENTER, BADGE_ROOM};

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 128, 0, 255];
const CLEAR: [u8; 4] = [0; 4];

fn at(image: &RgbaImage, x: f32, y: f32) -> [u8; 4] {
    let n = image.width();
    let px = |v: f32| ((v * n as f32) as u32).min(n - 1);
    image.get_pixel(px(x), px(y)).0
}

/// An image whose center square is red with a transparent right half of its
/// top, and blue outside the square.
fn banner(width: u32, height: u32) -> RgbaImage {
    let side = width.min(height);
    let (left, top) = ((width - side) / 2, (height - side) / 2);
    RgbaImage::from_fn(width, height, |x, y| {
        let inside = (left..left + side).contains(&x) && (top..top + side).contains(&y);
        let hole = x >= left + side / 2 && y < top + side / 2;
        Rgba(if !inside { BLUE } else if hole { CLEAR } else { RED })
    })
}

fn encoded(image: &RgbaImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    match format {
        ImageFormat::Jpeg => DynamicImage::from(image.clone()).to_rgb8().write_to(&mut out, format).unwrap(),
        _ => image.write_to(&mut out, format).unwrap(),
    }
    out.into_inner()
}

#[test]
fn a_wide_and_a_tall_image_show_their_center_square_with_its_transparency() {
    for (width, height) in [(300, 100), (100, 300), (128, 128), (1000, 333)] {
        for side in [16, 32] {
            let icon = draw(&encoded(&banner(width, height), ImageFormat::Png), side).unwrap();
            assert_eq!(icon.dimensions(), (side, side));
            let tag = format!("{width}x{height} at {side}");
            for (x, y) in [(0.2, 0.2), (0.2, 0.8), (0.8, 0.8), (0.0, 0.0), (0.99, 0.99)] {
                assert_eq!(at(&icon, x, y), RED, "{tag}: {x},{y}");
            }
            assert_eq!(at(&icon, 0.8, 0.2)[3], 0, "{tag}: the tab shows through");
        }
    }
}

#[test]
fn a_transparent_edge_keeps_its_own_color() {
    // Red beside fully transparent white: scaled, the edge is a lighter red,
    // never pink.
    let image = RgbaImage::from_fn(96, 96, |x, _| Rgba(if x < 45 { RED } else { [255, 255, 255, 0] }));
    let icon = draw(&encoded(&image, ImageFormat::Png), 16).unwrap();
    let edge = icon.pixels().filter(|p| p[3] > 0 && p[3] < 255);
    assert!(edge.clone().count() > 0);
    for p in edge {
        assert!(p[0] > 250 && p[1] < 5 && p[2] < 5, "{p:?}");
    }
}

#[test]
fn a_jpeg_is_drawn_and_a_small_image_grows() {
    let jpeg = draw(&encoded(&RgbaImage::from_pixel(80, 40, Rgba(RED)), ImageFormat::Jpeg), 16).unwrap();
    let [r, g, b, a] = at(&jpeg, 0.5, 0.5);
    assert!(r > 245 && g < 10 && b < 10 && a == 255);
    let small = draw(&encoded(&RgbaImage::from_pixel(8, 8, Rgba(BLUE)), ImageFormat::Png), 32).unwrap();
    assert_eq!(small.dimensions(), (32, 32));
    assert_eq!(at(&small, 0.5, 0.5), BLUE);
}

/// An ICO of a red bitmap at 16 with its right half masked out, and a blue PNG
/// (with no alpha channel, which the ICO decoder won't take) at 64.
fn ico() -> Vec<u8> {
    let mut bitmap = Vec::new();
    for n in [40u32, 16, 32] {
        bitmap.extend(n.to_le_bytes());
    }
    bitmap.extend([1, 0, 24, 0]);
    bitmap.extend([0; 24]);
    for _ in 0..16 {
        bitmap.extend([0u8, 0, 255].repeat(16));
    }
    // One bit a pixel, set where the picture isn't, each row four bytes.
    bitmap.extend([0x00, 0xff, 0, 0].repeat(16));
    let mut png = Cursor::new(Vec::new());
    image::RgbImage::from_pixel(64, 64, image::Rgb([0, 0, 255])).write_to(&mut png, ImageFormat::Png).unwrap();
    let png = png.into_inner();
    let mut out = vec![0, 0, 1, 0, 2, 0];
    let mut at = 6 + 32;
    for (side, bits, data) in [(16u8, 24u16, &bitmap), (64, 24, &png)] {
        out.extend([side, side, 0, 0, 1, 0]);
        out.extend(bits.to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += data.len();
    }
    out.extend(bitmap);
    out.extend(png);
    out
}

#[test]
fn an_ico_draws_its_best_picture_bitmap_or_png() {
    let ico = ico();
    let one = draw(&ico, 16).unwrap();
    assert_eq!(at(&one, 0.2, 0.5), RED, "the bitmap");
    assert_eq!(at(&one, 0.8, 0.5)[3], 0, "its mask");
    let two = draw(&ico, 32).unwrap();
    assert_eq!(at(&two, 0.5, 0.5), BLUE, "the PNG covers 32");
}

fn svg_of(root: &str, inside: &str) -> Vec<u8> {
    format!(
        "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' {root}>{inside}</svg>"
    )
    .into_bytes()
}

#[test]
fn an_svg_is_cropped_by_its_viewbox_or_its_size() {
    // A wide drawing: a green square with a hole, in the middle of blue.
    let drawing = "<rect x='10' y='-5' width='300' height='100' fill='blue'/>\
                   <rect x='110' y='-5' width='100' height='100' fill='green'/>";
    for root in [
        "viewBox='10 -5 300 100'",
        // The box these would fit it into isn't the picture's.
        "viewBox='10 -5 300 100' width='40' height='90'",
        "viewBox='10 -5 300 100' width='100%' height='1em' preserveAspectRatio='none'",
        "viewBox='10 -5 300 100' width='64' height='64' preserveAspectRatio='xMinYMin slice'",
    ] {
        for side in [16, 32] {
            let icon = draw(&svg_of(root, drawing), side).unwrap();
            for (x, y) in [(0.01, 0.01), (0.99, 0.99), (0.5, 0.5), (0.01, 0.99)] {
                assert_eq!(at(&icon, x, y), GREEN, "{root} at {side}: {x},{y}");
            }
        }
    }
    let sized = "<rect width='300' height='100' fill='blue'/><circle cx='150' cy='50' r='50' fill='green'/>";
    let icon = draw(&svg_of("width='300' height='100'", sized), 32).unwrap();
    assert_eq!((at(&icon, 0.5, 0.5), at(&icon, 0.0, 0.0)), (GREEN, BLUE));
    let round = "<circle cx='5' cy='5' r='5' fill='green'/>";
    let icon = draw(&svg_of("viewBox='0 0 10 10'", round), 32).unwrap();
    assert_eq!((at(&icon, 0.5, 0.5), at(&icon, 0.0, 0.0)), (GREEN, CLEAR));
}

#[test]
fn an_svg_opens_no_other_file_and_shows_only_the_image_inside_it() {
    let dir = std::env::temp_dir().join(format!("shelbi-icon-svg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png = encoded(&RgbaImage::from_pixel(8, 8, Rgba(RED)), ImageFormat::Png);
    let file = dir.join("secret.png");
    std::fs::write(&file, &png).unwrap();
    let image = |href: &str| {
        let image = format!("<image width='10' height='10' xlink:href='{href}'/>");
        draw(&svg_of("viewBox='0 0 10 10'", &image), 16).unwrap()
    };
    let path = file.display().to_string();
    for href in [path.clone(), format!("file://{path}"), "http://127.0.0.1:9/x.png".into()] {
        assert_eq!(at(&image(&href), 0.5, 0.5), CLEAR, "{href}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
    // An SVG inside it could link out in its turn, so it's left out too.
    let nested = svg_of("viewBox='0 0 1 1'", "<rect width='1' height='1' fill='red'/>");
    let data = |kind: &str, bytes: &[u8]| {
        let hex: String = bytes.iter().map(|b| format!("%{b:02x}")).collect();
        format!("data:{kind},{hex}")
    };
    assert_eq!(at(&image(&data("image/svg+xml", &nested)), 0.5, 0.5), CLEAR);
    assert_eq!(at(&image(&data("image/png", &png)), 0.5, 0.5), RED, "its own PNG shows");
    let entity = b"<!DOCTYPE svg [<!ENTITY x SYSTEM 'file:///etc/passwd'>]>\
                   <svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1 1'><text>&x;</text></svg>";
    assert_eq!(draw(entity, 16), Err(IconProblem::Damaged(IconFormat::Svg)));
}

#[test]
fn an_svg_that_multiplies_is_refused_quickly() {
    let mut layers = "<rect id='a0' width='1' height='1'/>".to_string();
    for n in 1..30 {
        layers += &format!("<g id='a{n}'>{}</g>", format!("<use href='#a{}'/>", n - 1).repeat(10));
    }
    let bomb = svg_of("viewBox='0 0 1 1'", &format!("<defs>{layers}</defs><use href='#a29'/>"));
    let start = std::time::Instant::now();
    assert!(matches!(draw(&bomb, 16), Err(IconProblem::Unreadable(_))));
    assert!(start.elapsed().as_secs() < 5);
    // A loop is drawn without what loops.
    let looped = svg_of("viewBox='0 0 1 1'", "<g id='a'><rect width='1' height='1' fill='green'/><use href='#a'/></g>");
    assert_eq!(at(&draw(&looped, 16).unwrap(), 0.5, 0.5), GREEN);
}

#[test]
fn an_svg_nested_past_reason_is_refused_and_one_within_it_is_drawn() {
    let nested = |deep: usize| {
        let inside = "<rect width='1' height='1' fill='green'/>";
        svg_of("viewBox='0 0 1 1'", &format!("{}{inside}{}", "<g opacity='1'>".repeat(deep), "</g>".repeat(deep)))
    };
    let too_complex = |bytes: &[u8]| matches!(draw(bytes, 16), Err(IconProblem::Unreadable(_)));
    assert!(too_complex(&nested(600_000)));
    assert_eq!(at(&draw(&nested(190), 16).unwrap(), 0.5, 0.5), GREEN);
    // What isn't an element doesn't count, and an entity that could hold some
    // isn't taken.
    let words = format!("<!-- {0} --><style><![CDATA[ {0} ]]></style><g id='a>b'/>", "<g>".repeat(500));
    let drawn = draw(&svg_of("viewBox='0 0 1 1'", &format!("{words}<rect width='1' height='1' fill='green'/>")), 16);
    assert_eq!(at(&drawn.unwrap(), 0.5, 0.5), GREEN);
    let entity = |value: &str| {
        let svg = svg_of("viewBox='0 0 1 1'", "<rect width='1' height='1' fill='green'/>");
        [format!("<!DOCTYPE svg [<!ENTITY a \"{value}\">]>").into_bytes(), svg].concat()
    };
    assert!(too_complex(&entity(&"<g>".repeat(5))));
    assert_eq!(at(&draw(&entity("http://ns.adobe.com/x"), 16).unwrap(), 0.5, 0.5), GREEN);
}

#[test]
fn the_working_dots_room_is_cut_from_the_corner_alone() {
    let whole = RgbaImage::from_pixel(32, 32, Rgba(RED));
    let cut = notched(&whole, BADGE_CENTER, BADGE_ROOM);
    assert_eq!(at(&cut, BADGE_CENTER, BADGE_CENTER)[3], 0);
    // Out to the edges below and to the right of the dot's middle.
    assert_eq!(at(&cut, 0.99, BADGE_CENTER)[3], 0);
    assert_eq!(at(&cut, BADGE_CENTER, 0.99)[3], 0);
    for (x, y) in [(0.0, 0.0), (0.5, 0.5), (0.99, 0.0), (0.0, 0.99)] {
        assert_eq!(at(&cut, x, y), RED);
    }
}

/// `over` drawn on `under` at `opacity`, as gpui blends: each channel's color
/// times its alpha, then the alpha.
fn blended(under: [f32; 4], over: [u8; 4], opacity: f32) -> [f32; 4] {
    let a = f32::from(over[3]) / 255.0 * opacity;
    std::array::from_fn(|c| {
        let color = if c == 3 { 1.0 } else { f32::from(over[c]) / 255.0 };
        color * a + under[c] * (1.0 - a)
    })
}

#[test]
fn the_piece_fills_the_room_evenly_over_any_background() {
    // Opaque, half see-through, and with an edge of its own across the room.
    let solid = RgbaImage::from_pixel(40, 40, Rgba(RED));
    let faint = RgbaImage::from_pixel(40, 40, Rgba([0, 0, 255, 128]));
    let edged = RgbaImage::from_fn(40, 40, |x, y| Rgba([200, 90, 10, (320 - 4 * (x + y).min(80)) as u8]));
    for whole in [solid, faint, edged].map(rounded) {
        let cut = notched(&whole, BADGE_CENTER, BADGE_ROOM);
        let piece = piece(&whole, &cut);
        for ground in [[0.0, 0.0, 0.0, 0.0], [1.0; 4], [0.1, 0.4, 0.2, 1.0]] {
            for shown in [0.0, 0.25, 0.5, 1.0] {
                for ((whole, cut), piece) in whole.pixels().zip(cut.pixels()).zip(piece.pixels()) {
                    let got = blended(blended(ground, cut.0, 1.0), piece.0, shown);
                    let (all, none) = (blended(ground, whole.0, 1.0), blended(ground, cut.0, 1.0));
                    for c in 0..4 {
                        let want = all[c] * shown + none[c] * (1.0 - shown);
                        assert!((got[c] - want).abs() < 0.006, "{got:?} for {want} at {shown}: {whole:?} {cut:?}");
                    }
                }
            }
        }
        // A pixel's middle further than the room's radius and half a pixel.
        let (middle, room) = (BADGE_CENTER * 40.0, BADGE_ROOM * 40.0 + 0.75);
        let outside = |x: u32, y: u32| (x as f32 + 0.5 - middle).hypot(y as f32 + 0.5 - middle) > room;
        assert!(piece.enumerate_pixels().all(|(x, y, p)| !outside(x, y) || p[3] == 0), "nothing beyond the room");
    }
}

#[test]
fn a_square_image_gets_a_macos_icons_corners_at_every_size() {
    for side in [16, 20, 32, 40] {
        let icon = rounded(RgbaImage::from_pixel(side, side, Rgba(RED)));
        let alpha = |x: u32, y: u32| icon.get_pixel(x, y)[3];
        let last = side - 1;
        assert_eq!([alpha(0, 0), alpha(last, 0), alpha(0, last), alpha(last, last)], [0; 4], "{side}: clear corners");
        for n in 0..side {
            // Within a step of the outline's own rounding.
            let edges = [alpha(n, 0), alpha(0, n), alpha(last - n, last), alpha(last, last - n)];
            assert!(edges.iter().all(|a| a.abs_diff(edges[0]) <= 2), "{side}: every corner alike: {edges:?}");
        }
        // It fills its box: whole edges between the corners, 1.53 × 22.5% in.
        let corner = (side as f32 * 0.344).ceil() as u32;
        assert!((corner..=last - corner).all(|n| alpha(n, 0) == 255 && alpha(last, n) == 255), "{side}: no margin");
        // As much is gone as an 824 squircle with 185.4 corners has: a round
        // corner's (1 - π/4)r² each, and the little more its ease takes.
        let gone: f32 = icon.pixels().map(|p| 1.0 - f32::from(p[3]) / 255.0).sum();
        let round = 4.0 * (1.0 - std::f32::consts::FRAC_PI_4) * (side as f32 * 0.225).powi(2);
        assert!((1.0..1.12).contains(&(gone / round)), "{side}: {gone} of {round}");
        assert!(icon.pixels().any(|p| (1..255).contains(&p[3])), "{side}: smooth");
        assert!(icon.pixels().all(|p| p.0[..3] == RED[..3]), "{side}: only its alpha changed");
    }
}

#[test]
fn the_mask_leaves_an_icon_with_corners_of_its_own_as_it_is() {
    let disc = svg_of("viewBox='0 0 32 32'", "<circle cx='16' cy='16' r='16' fill='green'/>");
    let plus = svg_of("viewBox='0 0 32 32'", "<path d='M12 0h8v12h12v8H20v12h-8V20H0v-8h12z' fill='green'/>");
    for side in [20, 40] {
        for svg in [&disc, &plus] {
            let icon = draw(svg, side).unwrap();
            assert_eq!(rounded(icon.clone()), icon, "at {side}");
        }
        // One already in the shape isn't thinned at its edge.
        let squircle = rounded(RgbaImage::from_pixel(side, side, Rgba(BLUE)));
        assert_eq!(rounded(squircle.clone()), squircle, "at {side}");
    }
}

#[test]
fn a_damaged_image_is_named_as_the_file_is() {
    let mut png = encoded(&banner(64, 64), ImageFormat::Png);
    let middle = png.len() / 2;
    png[middle..middle + 8].fill(0xaa);
    assert_eq!(draw(&png, 16), Err(IconProblem::Damaged(IconFormat::Png)));
    assert_eq!(draw(&svg_of("viewBox='0 0 1 1'", "<g>"), 16), Err(IconProblem::Damaged(IconFormat::Svg)));
    assert_eq!(draw(b"hello", 16), Err(IconProblem::NotAnImage));
}
