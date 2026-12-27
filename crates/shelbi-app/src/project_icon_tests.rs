use std::fs;

use super::*;

/// A PNG header of this size, with its last chunk. Not a picture: nothing
/// here decodes one.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    out.extend(width.to_be_bytes());
    out.extend(height.to_be_bytes());
    out.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    out.extend(b"\0\0\0\0IEND\xae\x42\x60\x82");
    out
}

/// An ICO of these pictures: `(width, height, bits, as PNG)`.
fn ico(pictures: &[(u32, u32, u16, bool)]) -> Vec<u8> {
    let mut out = vec![0, 0, 1, 0];
    out.extend((pictures.len() as u16).to_le_bytes());
    let mut data = Vec::new();
    for (width, height, bits, as_png) in pictures {
        let picture = if *as_png {
            png(*width, *height)
        } else {
            let mut head = 40u32.to_le_bytes().to_vec();
            head.extend(width.to_le_bytes());
            head.extend((height * 2).to_le_bytes());
            head.resize(40, 0);
            head
        };
        out.extend([*width as u8, *height as u8, 0, 0, 1, 0]);
        out.extend(bits.to_le_bytes());
        out.extend((picture.len() as u32).to_le_bytes());
        out.extend((6 + pictures.len() * 16 + data.len()).to_le_bytes()[..4].iter());
        data.extend(picture);
    }
    out.extend(data);
    out
}

const SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1 1'/>";

/// A project's folder, beside a file that isn't in it.
fn project() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    fs::create_dir_all(root.join("public")).unwrap();
    fs::write(root.join("public/icon.png"), png(64, 64)).unwrap();
    fs::write(tmp.path().join("secret.png"), png(64, 64)).unwrap();
    (tmp, root)
}

#[test]
fn each_format_is_told_by_its_bytes() {
    let jpeg = b"\xff\xd8\xff\xc0\0\x11\x08\0\x20\0\x20\x03";
    assert_eq!(inspect(&png(64, 32)), Ok(IconFormat::Png));
    assert_eq!(inspect(jpeg), Ok(IconFormat::Jpeg));
    assert_eq!(inspect(&ico(&[(16, 16, 32, false)])), Ok(IconFormat::Ico));
    for svg in [
        SVG,
        b"\xef\xbb\xbf<?xml version='1.0'?>\n<!-- a > b -->\n<!DOCTYPE svg PUBLIC 'x' 'y'>\n<svg>",
        b"<!DOCTYPE svg [ <!ENTITY a 'b'> ]><svg:svg/>",
    ] {
        assert_eq!(inspect(svg), Ok(IconFormat::Svg));
    }
    for other in [&b"GIF89a\x10\0\x10\0"[..], b"<html><svg/></html>", b"hello", b"", b"<!-- never ends", b"BM"] {
        assert_eq!(inspect(other), Err(IconProblem::NotAnImage), "{other:?}");
    }
    assert_eq!(inspect(b"version https://git-lfs.github.com/spec/v1\n"), Err(IconProblem::LfsPointer));
}

#[test]
fn a_damaged_or_an_oversized_picture_is_refused() {
    let whole = png(64, 64);
    assert_eq!(inspect(&whole[..whole.len() - 12]), Err(IconProblem::Damaged(IconFormat::Png)));
    assert_eq!(inspect(&png(0, 64)), Err(IconProblem::Damaged(IconFormat::Png)));
    assert_eq!(inspect(b"\xff\xd8\xff\xd9"), Err(IconProblem::Damaged(IconFormat::Jpeg)));
    assert_eq!(inspect(&ico(&[])), Err(IconProblem::Damaged(IconFormat::Ico)));
    let wide = MAX_SIDE + 1;
    assert_eq!(inspect(&png(wide, 1)), Err(IconProblem::TooManyPixels { width: wide, height: 1 }));

    let (_tmp, root) = project();
    let size = MAX_BYTES + 1;
    fs::File::create(root.join("big.svg")).unwrap().set_len(size).unwrap();
    assert_eq!(check(&root, "big.svg"), Err(IconProblem::TooLarge { size }));
    assert_eq!(IconProblem::TooLarge { size }.to_string(), "The file is too large (5.0 MB, over 5 MB).");
}

#[test]
fn a_file_outside_the_project_is_refused_however_its_named() {
    let (tmp, root) = project();
    let secret = tmp.path().join("secret.png");
    for path in ["../secret.png", "public/../../secret.png", secret.to_str().unwrap(), "../not-there.png"] {
        assert_eq!(check(&root, path), Err(IconProblem::Outside), "{path}");
        assert_eq!(relative(&root, Path::new(path)), Err(IconProblem::Outside), "{path}");
    }
    assert_eq!(check(&root, "public/gone.png"), Err(IconProblem::Missing));
    assert_eq!(check(&root, "public"), Err(IconProblem::Missing), "a folder isn't a file");
    // `..` that stays inside is fine.
    assert_eq!(check(&root, "public/../public/icon.png"), Ok(IconFormat::Png));
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_project_is_refused_and_one_within_it_is_followed() {
    use std::os::unix::fs::symlink;
    let (tmp, root) = project();
    symlink(tmp.path().join("secret.png"), root.join("out.png")).unwrap();
    symlink(tmp.path(), root.join("up")).unwrap();
    symlink("public/icon.png", root.join("in.png")).unwrap();
    for path in ["out.png", "up/secret.png"] {
        assert_eq!(check(&root, path), Err(IconProblem::Outside), "{path}");
        assert_eq!(choose(&root, Path::new(path)), Err(IconProblem::Outside), "{path}");
    }
    assert_eq!(choose(&root, Path::new("in.png")).as_deref(), Ok("in.png"));
    // The project's folder reached by a link of its own.
    symlink(&root, tmp.path().join("alias")).unwrap();
    let chosen = tmp.path().join("alias/public/icon.png");
    assert_eq!(choose(&root, &chosen).as_deref(), Ok("public/icon.png"));
}

#[test]
fn a_chosen_file_is_written_from_the_projects_folder() {
    let (_tmp, root) = project();
    for chosen in ["public/icon.png", "./public/icon.png", "public/../public/icon.png"] {
        assert_eq!(choose(&root, Path::new(chosen)).as_deref(), Ok("public/icon.png"), "{chosen}");
    }
    assert_eq!(choose(&root, &root.join("public/icon.png")).as_deref(), Ok("public/icon.png"));
    fs::write(root.join("none"), SVG).unwrap();
    assert_eq!(choose(&root, Path::new("none")).as_deref(), Ok("./none"), "`none` means there's no icon");
    fs::write(root.join("notes.png"), "hello").unwrap();
    assert_eq!(choose(&root, Path::new("notes.png")), Err(IconProblem::NotAnImage));
}

#[test]
fn an_icos_best_picture_is_the_smallest_that_covers_the_space() {
    let file = ico(&[(16, 16, 4, false), (32, 32, 8, false), (32, 32, 32, false), (48, 48, 32, false), (256, 256, 32, true)]);
    let side = |want: u32| {
        let one = best_ico(&file, want).unwrap();
        assert_eq!(one[..6], [0, 0, 1, 0, 1, 0]);
        // Read back as its own file, whose one picture is the one picked.
        assert_eq!(best_ico(&one, want).unwrap(), one);
        (one[6], one[12])
    };
    assert_eq!(side(16), (16, 4));
    assert_eq!(side(20), (32, 32), "the one with more colors of two");
    assert_eq!(side(48), (48, 32));
    assert_eq!(side(64), (0, 32), "256 is written as 0, and it's a PNG");
    assert_eq!(side(512), (0, 32), "nothing covers it: the largest");
    // A row that points past the file's end is left out.
    let mut cut = ico(&[(16, 16, 32, false), (32, 32, 32, false)]);
    cut.truncate(cut.len() - 1);
    assert_eq!(best_ico(&cut, 32).unwrap()[6], 16);
}

#[test]
fn the_likeliest_icons_are_listed_first_and_ignored_files_not_at_all() {
    let (_tmp, root) = project();
    for path in ["a/photo.jpg", "docs/logo.PNG", "favicon.ico", "node_modules/x/icon.png", "notes.txt", "build/icon.png"] {
        fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
        fs::write(root.join(path), "x").unwrap();
    }
    // No Git: only the folders of installed files are left out.
    assert_eq!(
        candidates(&root),
        ["favicon.ico", "build/icon.png", "public/icon.png", "docs/logo.PNG", "a/photo.jpg"]
    );
    fs::write(root.join(".gitignore"), "build/\nnode_modules/\n").unwrap();
    let init = std::process::Command::new("git").arg("-C").arg(&root).args(["init", "-q"]).status().unwrap();
    assert!(init.success());
    assert_eq!(candidates(&root), ["favicon.ico", "public/icon.png", "docs/logo.PNG", "a/photo.jpg"]);
}

#[test]
fn a_projects_icon_is_looked_at_again_only_when_something_changed() {
    use crate::settings::agents::fixture::Home;
    let lock = crate::test_env::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = Home::new("icon-look", "p", lock);
    let root = home.root.join("checkout");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.svg"), SVG).unwrap();
    let yaml = shelbi_state::projects_dir().unwrap().join("p.yaml");
    let settings = fs::read_to_string(&yaml).unwrap().replace("work_dir: /tmp", &format!("work_dir: '{}'", root.display()));
    let set = |icon: &str| fs::write(&yaml, format!("{settings}{icon}")).unwrap();
    set("");

    let (seen, found) = look("p", None).unwrap();
    assert_eq!(found, Found::default());
    assert_eq!(look("p", Some(&seen)), None, "nothing changed");

    set("icon:\n  light: a.svg\n  dark: b.svg\n");
    let (seen, found) = look("p", Some(&seen)).unwrap();
    let light = found.light.unwrap().unwrap();
    assert_eq!(light.0, canonicalize(root.join("a.svg")).unwrap());
    assert_eq!(found.dark, Some(Err(IconProblem::Missing)));
    assert_eq!(look("p", Some(&seen)), None);

    // The missing file comes, and then the other one is edited.
    fs::write(root.join("b.svg"), SVG).unwrap();
    let (seen, found) = look("p", Some(&seen)).unwrap();
    assert!(matches!(found.dark, Some(Ok(_))));
    fs::write(root.join("a.svg"), [SVG, b"\n"].concat()).unwrap();
    let (_, found) = look("p", Some(&seen)).unwrap();
    assert_ne!(found.light.unwrap().unwrap().1, light.1);
}
