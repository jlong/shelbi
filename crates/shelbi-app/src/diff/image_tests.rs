use super::super::model::CommitInfo;
use super::super::parse::parse_patch;
use super::*;

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend(width.to_be_bytes());
    b.extend(height.to_be_bytes());
    b
}

/// A JPEG's markers up to its frame, with an Exif orientation when there's one.
fn jpeg(width: u16, height: u16, orientation: Option<(u16, bool)>) -> Vec<u8> {
    let mut b = vec![0xff, 0xd8];
    // An application block to step over.
    b.extend([0xff, 0xe0, 0x00, 0x04, 0xaa, 0xbb]);
    if let Some((orientation, little)) = orientation {
        let short = |n: u16| if little { n.to_le_bytes() } else { n.to_be_bytes() };
        let long = |n: u32| if little { n.to_le_bytes() } else { n.to_be_bytes() };
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend(if little { b"II" } else { b"MM" });
        exif.extend(short(42));
        exif.extend(long(8));
        exif.extend(short(1));
        exif.extend(short(0x0112));
        exif.extend(short(3));
        exif.extend(long(1));
        exif.extend(short(orientation));
        exif.extend([0, 0]);
        b.extend([0xff, 0xe1]);
        b.extend((exif.len() as u16 + 2).to_be_bytes());
        b.extend(exif);
    }
    // Padding before the frame's marker is allowed.
    b.extend([0xff, 0xff, 0xc2, 0x00, 0x11, 0x08]);
    b.extend(height.to_be_bytes());
    b.extend(width.to_be_bytes());
    b.extend([3, 0, 0]);
    b
}

fn gif(frames: usize) -> Vec<u8> {
    let mut b = b"GIF89a".to_vec();
    b.extend(20u16.to_le_bytes());
    b.extend(10u16.to_le_bytes());
    // A global table of two colors.
    b.extend([0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
    // A loop extension.
    b.extend([0x21, 0xff, 3, 1, 2, 3, 0]);
    for frame in 0..frames {
        b.extend([0x21, 0xf9, 4, 0, 0, 0, 0, 0]);
        b.extend([0x2c, 0, 0, 0, 0, 20, 0, 10, 0, 0, 2, 2, 0x4c, frame as u8, 0]);
    }
    b.push(0x3b);
    b
}

fn size_of(bytes: Vec<u8>) -> Result<(ImageFormat, u32, u32), String> {
    DiffImage::read(bytes).map(|i| (i.format, i.width, i.height))
}

#[test]
fn each_formats_header_says_its_size() {
    assert_eq!(size_of(png(640, 480)), Ok((ImageFormat::Png, 640, 480)));
    assert_eq!(size_of(jpeg(300, 200, None)), Ok((ImageFormat::Jpeg, 300, 200)));
    assert_eq!(size_of(gif(1)), Ok((ImageFormat::Gif, 20, 10)));

    let mut bmp = b"BM".to_vec();
    bmp.extend([0; 16]);
    bmp.extend(32i32.to_le_bytes());
    bmp.extend((-16i32).to_le_bytes());
    assert_eq!(size_of(bmp), Ok((ImageFormat::Bmp, 32, 16)), "stored top down");

    let webp = |kind: &[u8], rest: &[u8]| {
        let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
        b.extend(kind);
        b.extend([0; 4]);
        b.extend(rest);
        b
    };
    let lossy = [0, 0, 0, 0x9d, 1, 0x2a, 100, 0, 50, 0];
    assert_eq!(size_of(webp(b"VP8 ", &lossy)), Ok((ImageFormat::Webp, 100, 50)));
    let bits = (100u32 - 1) | ((50 - 1) << 14);
    let mut lossless = vec![0x2f];
    lossless.extend(bits.to_le_bytes());
    assert_eq!(size_of(webp(b"VP8L", &lossless)), Ok((ImageFormat::Webp, 100, 50)));
    let extended = [0, 0, 0, 0, 99, 0, 0, 49, 0, 0];
    assert_eq!(size_of(webp(b"VP8X", &extended)), Ok((ImageFormat::Webp, 100, 50)));
}

#[test]
fn a_photo_held_upright_is_measured_turned() {
    for little in [true, false] {
        assert_eq!(size_of(jpeg(300, 200, Some((6, little)))), Ok((ImageFormat::Jpeg, 200, 300)));
        assert_eq!(size_of(jpeg(300, 200, Some((3, little)))), Ok((ImageFormat::Jpeg, 300, 200)));
    }
}

#[test]
fn what_cant_be_shown_says_why() {
    let why = |bytes: Vec<u8>| DiffImage::read(bytes).unwrap_err();
    assert_eq!(why(b"plain text".to_vec()), "it isn't a picture Shelbi can read");
    assert_eq!(why(Vec::new()), "it isn't a picture Shelbi can read");
    assert_eq!(why(png(0, 10)), "its PNG header is damaged");
    assert_eq!(why(png(9_000, 9_000)), "it's too large to show (9000 × 9000)");
    assert_eq!(why(vec![0; MAX_IMAGE_BYTES + 1]), "it's too large to show (10.0 MB, over 10 MB)");
    assert_eq!(why(format!("{LFS_POINTER}\noid sha256:1\nsize 9\n").into_bytes()), "Git LFS hasn't downloaded it");
    // Cut off anywhere, a header is damaged and nothing worse.
    for whole in [png(640, 480), jpeg(300, 200, Some((6, true))), gif(2)] {
        for end in 0..whole.len() {
            let _ = DiffImage::read(whole[..end].to_vec());
            let _ = first_frame(ImageFormat::Gif, &whole[..end]);
        }
    }
}

#[test]
fn an_animation_is_cut_to_its_first_frame() {
    assert_eq!(first_frame(ImageFormat::Gif, &gif(5)), gif(1));
    assert_eq!(first_frame(ImageFormat::Gif, &gif(1)), gif(1));
    assert_eq!(first_frame(ImageFormat::Png, &png(4, 4)), png(4, 4));
    assert_eq!(first_frame(ImageFormat::Gif, b"GIF89a"), b"GIF89a", "one it can't follow is left alone");
}

fn files(patch: &str) -> Vec<FileDiff> {
    parse_patch(patch)
}

#[test]
fn only_a_picture_that_changed_has_a_preview() {
    let binary = |path: &str| {
        let patch = format!("diff --git a/{path} b/{path}\nBinary files a/{path} and b/{path} differ\n");
        previewable(&files(&patch)[0])
    };
    for path in ["a.png", "site/b.JPG", "c.jpeg", "d.gif", "e.webp", "f.bmp"] {
        assert!(binary(path), "{path}");
    }
    for path in ["a.zip", "png", ".png", "dir.png/file", "a.svg"] {
        assert!(!binary(path), "{path}");
    }
    let renamed = "diff --git a/a.png b/b.png\nsimilarity index 100%\nrename from a.png\nrename to b.png\n";
    assert!(!previewable(&files(renamed)[0]), "the same picture on both sides");
    let pointer = format!(
        "diff --git a/a.png b/a.png\n--- a/a.png\n+++ b/a.png\n@@ -1,3 +1,3 @@\n {LFS_POINTER}\n-oid sha256:1\n-size 1\n+oid sha256:2\n+size 2\n"
    );
    assert!(previewable(&files(&pointer)[0]), "a Git LFS picture changes as its pointer");
}

#[test]
fn a_preview_reads_the_revisions_the_diff_compares() {
    let patch = "diff --git a/new.png b/new.png
new file mode 100644
Binary files /dev/null and b/new.png differ
diff --git a/gone.png b/gone.png
deleted file mode 100644
Binary files a/gone.png and /dev/null differ
diff --git a/old.png b/moved.png
similarity index 60%
rename from old.png
rename to moved.png
Binary files a/old.png and b/moved.png differ
";
    let commit = |sha: &str| CommitInfo {
        sha: sha.into(),
        short: sha.into(),
        author: String::new(),
        time: 0,
        subject: String::new(),
    };
    let of = |scope: CommitScope, kind: TargetKind| {
        let changeset = Changeset {
            files: files(patch),
            scope,
            base: "aaa".into(),
            head: "bbb".into(),
            commits: vec![commit("ccc")],
            ..Changeset::default()
        };
        let sides = |i: usize| {
            let request = ImageRequest::of(&changeset, kind, &changeset.files[i]);
            let side = |s: Option<ImageSpec>| s.map(|s| (s.path, s.rev));
            (side(request.old), side(request.new))
        };
        (sides(0), sides(1), sides(2))
    };
    let at = |path: &str, rev: Option<&str>| Some((path.to_string(), rev.map(str::to_string)));
    for (scope, kind, new) in [
        (CommitScope::All, TargetKind::Review, Some("bbb")),
        (CommitScope::All, TargetKind::Workspace, None),
        (CommitScope::Uncommitted, TargetKind::Workspace, None),
        (CommitScope::Commit("ccc".into()), TargetKind::Workspace, Some("ccc")),
        (CommitScope::Commit("ccc".into()), TargetKind::Review, Some("ccc")),
    ] {
        let (added, deleted, moved) = of(scope, kind);
        assert_eq!(added, (None, at("new.png", new)));
        assert_eq!(deleted, (at("gone.png", Some("aaa")), None));
        assert_eq!(moved, (at("old.png", Some("aaa")), at("moved.png", new)));
    }
}

const SETUP: ImageSetup =
    ImageSetup { width: 410.0, row: 10.0, gap: 10.0, max_side: 1_000, formats: &[ImageFormat::Png] };

#[test]
fn side_by_side_keeps_one_scale_and_never_enlarges() {
    let small = lay_out(Some((50, 40)), Some((60, 20)), ImageMode::SideBySide, &SETUP, 30);
    assert_eq!(small.rows, 4);
    assert_eq!(small.second, 210.0);
    assert_eq!(small.old, Some(ImageRect { x: 0.0, width: 50.0, height: 40.0 }));
    assert_eq!(small.new, Some(ImageRect { x: 210.0, width: 60.0, height: 20.0 }));

    // The wider one fits half the room, and the other shrinks as much.
    let wide = lay_out(Some((400, 100)), Some((200, 100)), ImageMode::SideBySide, &SETUP, 30);
    assert_eq!(wide.old.unwrap().width, 200.0);
    assert_eq!(wide.new, Some(ImageRect { x: 210.0, width: 100.0, height: 50.0 }));
    assert_eq!(wide.rows, 5);

    // A tall one is held to the rows there are.
    let tall = lay_out(None, Some((100, 1_000)), ImageMode::SideBySide, &SETUP, 20);
    assert_eq!((tall.rows, tall.old), (20, None));
    assert_eq!(tall.new.unwrap().height, 200.0);
}

#[test]
fn an_onion_skin_lines_both_up_in_the_whole_width() {
    let both = lay_out(Some((400, 100)), Some((200, 50)), ImageMode::OnionSkin, &SETUP, 30);
    assert_eq!(both.old, Some(ImageRect { x: 0.0, width: 400.0, height: 100.0 }));
    assert_eq!(both.new, Some(ImageRect { x: 0.0, width: 200.0, height: 50.0 }));
    // With one version there's nothing to lay over it.
    let one = lay_out(None, Some((10, 10)), ImageMode::OnionSkin, &SETUP, 30);
    assert_eq!(one.new.unwrap().x, 210.0);
}

#[test]
fn no_room_at_all_still_lays_out() {
    let none = ImageSetup { width: 0.0, row: 0.0, ..SETUP };
    let layout = lay_out(Some((5_000, 5_000)), None, ImageMode::SideBySide, &none, 0);
    assert_eq!(layout.rows, 1);
    assert!(layout.old.unwrap().width >= 1.0);
}

#[test]
fn a_client_refuses_what_it_cant_draw() {
    let gif = DiffImage::read(gif(1)).unwrap();
    assert_eq!(SETUP.check(&gif).unwrap_err(), "GIF pictures can't be shown here");
    let long = DiffImage::read(png(2_000, 10)).unwrap();
    assert_eq!(SETUP.check(&long).unwrap_err(), "it's too large to show (2000 × 10)");
    assert_eq!(SETUP.check(&DiffImage::read(png(1_000, 10)).unwrap()), Ok(()));
}

#[test]
fn both_sides_are_labeled_and_a_missing_one_named() {
    let image = |w| ImageVersion::Image(DiffImage::read(png(w, 10)).unwrap());
    let (old, new, missing, failed) =
        (image(20), image(30), ImageVersion::Missing, ImageVersion::Failed("it's damaged".into()));
    let words = |old: &ImageVersion, new: &ImageVersion, mode| {
        let layout = lay_out(None, None, mode, &SETUP, 30);
        let preview = ImagePreview { old, new, mode, button: None, layout };
        (preview.title(), preview.label(Side::Old), preview.label(Side::New))
    };
    assert_eq!(
        words(&old, &new, ImageMode::SideBySide),
        ("Side by Side", "Before · 20 × 10 · 24 B".into(), "After · 30 × 10 · 24 B".into())
    );
    assert_eq!(
        words(&old, &new, ImageMode::OnionSkin),
        ("Onion Skin", "Before · 20 × 10 · 24 B".into(), "After, over it at 50% · 30 × 10 · 24 B".into())
    );
    let added = words(&missing, &new, ImageMode::SideBySide);
    assert_eq!((added.0, added.1.as_str()), ("Image added", "Before · not there yet"));
    let deleted = words(&old, &missing, ImageMode::SideBySide);
    assert_eq!((deleted.0, deleted.2.as_str()), ("Image deleted", "After · deleted"));
    assert_eq!(words(&old, &failed, ImageMode::SideBySide).2, "After · can't be shown: it's damaged");
}

#[test]
fn an_images_bytes_cross_the_wire_as_base64() {
    let sent = ImageBytes(vec![0, 255, 10, 13]);
    let wire = serde_json::to_string(&sent).unwrap();
    assert_eq!(wire, "\"AP8KDQ==\"");
    assert_eq!(serde_json::from_str::<ImageBytes>(&wire).unwrap(), sent);
    assert!(serde_json::from_str::<ImageBytes>("\"not base64!\"").is_err());
    assert_eq!(format!("{sent:?}"), "ImageBytes(4 bytes)");
}
