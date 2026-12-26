//! The files a changelog entry brings, opened from its page: the rules both
//! clients follow, for a file here and for a copy of a remote project's.
//!
//! - **Inside the changelog.** Only a file in the changelog's own folder
//!   opens or draws, every link in its path followed ([`within`], which the
//!   far side of [`crate::far_files`] holds to too).
//! - **Named as it is.** A button shows the file's own name ([`shown_name`]),
//!   and one too long for its place is cut in the middle, so the extension
//!   always shows ([`short_name`]).
//! - **Opened, not run.** [`Opening`] says what a click does: a document, an
//!   image or a video goes to its app, and a program or a script is shown in
//!   the file manager instead.

use std::io::Read;
use std::path::{Path, PathBuf};

use shelbi_core::platform::canonicalize;
use shelbi_state::changelog::attachments::{IMAGE_EXTENSIONS, VIDEO_EXTENSIONS};

use crate::docs_document::normalized;
use crate::far_files::FileRefusal;

/// The real path of the file at `path`, when it's in `root` once every link
/// in it is followed.
pub fn within(root: &Path, path: &Path) -> Result<PathBuf, FileRefusal> {
    let real = match canonicalize(path) {
        Ok(real) => real,
        Err(_) if !normalized(path).starts_with(normalized(root)) => return Err(FileRefusal::Outside),
        Err(e) => return Err(unreadable(e)),
    };
    if !real.starts_with(canonicalize(root).map_err(unreadable)?) {
        return Err(FileRefusal::Outside);
    }
    if !std::fs::metadata(&real).map_err(unreadable)?.is_file() {
        return Err(FileRefusal::Missing);
    }
    Ok(real)
}

pub(crate) fn unreadable(e: std::io::Error) -> FileRefusal {
    match e.kind() {
        std::io::ErrorKind::NotFound => FileRefusal::Missing,
        _ => FileRefusal::Failed(e.to_string()),
    }
}

/// What a click on a file does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opening {
    /// Open it with the system opener.
    Open(PathBuf),
    /// Show it in the file manager: opening it would run it.
    Reveal(PathBuf),
}

impl Opening {
    /// For the attachment recorded as `path` in the changelog folder `dir`,
    /// or why it doesn't open. Reads the disk.
    pub fn in_changelog(dir: &Path, path: &str) -> Result<Opening, String> {
        match within(dir, &dir.join(path)) {
            Ok(real) => Ok(Opening::of(&real)),
            Err(FileRefusal::Outside) => Err("The file is outside the changelog\u{2019}s folder".into()),
            Err(FileRefusal::Failed(why)) => Err(format!("Couldn\u{2019}t open it: {why}")),
            Err(_) => Err("The file is missing".into()),
        }
    }

    /// For the file at `path`, by what it is once links are followed. Reads
    /// the disk.
    pub fn of(path: &Path) -> Opening {
        let real = canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if runs(&real) {
            Opening::Reveal(real)
        } else {
            Opening::Open(real)
        }
    }

    pub fn path(&self) -> &Path {
        match self {
            Opening::Open(path) | Opening::Reveal(path) => path,
        }
    }
}

/// Extensions of programs, scripts, installers and shortcuts, on any system:
/// a changelog is shared between them.
#[rustfmt::skip]
const PROGRAMS: &[&str] = &[
    // macOS
    "action", "app", "applescript", "bundle", "command", "configprofile", "dylib", "fileloc", "ftploc",
    "inetloc", "kext", "mobileconfig", "mpkg", "osax", "pkg", "plugin", "prefpane", "qlgenerator", "saver",
    "scpt", "scptd", "service", "shortcut", "terminal", "tool", "webloc", "wdgt", "workflow", "xpc",
    // Linux
    "appimage", "bin", "deb", "desktop", "elf", "flatpak", "flatpakref", "ko", "out", "rpm", "run", "snap", "so",
    // Windows
    "appinstaller", "application", "appref-ms", "appx", "appxbundle", "bat", "chm", "cmd", "com", "cpl",
    "diagcab", "dll", "exe", "gadget", "hlp", "hta", "inf", "jse", "library-ms", "lnk", "msc", "msi", "msix",
    "msixbundle", "msp", "mst", "ocx", "pif", "ps1", "ps1xml", "ps2", "ps2xml", "psc1", "psc2", "psd1", "psm1",
    "rdp", "reg", "scf", "scr", "sct", "search-ms", "searchconnector-ms", "settingcontent-ms", "sys", "theme",
    "themepack", "url", "vb", "vbe", "vbs", "website", "ws", "wsc", "wsf", "wsh", "xll",
    // Anywhere there's an interpreter
    "bash", "cjs", "class", "csh", "fish", "jar", "jnlp", "js", "ksh", "lua", "mjs", "nu", "php", "pl", "py",
    "pyc", "pyw", "pyz", "rb", "sh", "tcl", "tcsh", "zsh",
];

/// Extensions that always go to an app that shows them, whatever the file's
/// permissions say: some disks mark every file as a program.
#[rustfmt::skip]
const DOCUMENTS: &[&str] = &[
    "7z", "aac", "avi", "avif", "bmp", "bz2", "conf", "css", "csv", "diff", "doc", "docx", "flac", "gz", "har",
    "heic", "htm", "html", "ics", "ini", "json", "jsonl", "key", "log", "m4a", "markdown", "md", "mkv", "mp3",
    "numbers", "odp", "ods", "odt", "ogg", "pages", "patch", "pdf", "ppt", "pptx", "rtf", "tar", "tgz", "tif",
    "tiff", "toml", "tsv", "txt", "wav", "webm", "xls", "xlsx", "xml", "xz", "yaml", "yml", "zip", "zst",
];

/// Whether a file of this name is a program or a script by its extension.
pub fn is_program_name(name: &str) -> bool {
    // Windows drops trailing dots and spaces, so they hide nothing here.
    has_extension(name.trim_end_matches(['.', ' ']), &[PROGRAMS])
}

/// Whether opening the file at `path` would run it: by its extension, or,
/// when that names nothing known, by its permissions and first bytes.
fn runs(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if is_program_name(&name) {
        return true;
    }
    if has_extension(&name, &[DOCUMENTS, IMAGE_EXTENSIONS, VIDEO_EXTENSIONS]) {
        return false;
    }
    // Before it's opened: opening a pipe would wait for its writer.
    let Ok(meta) = std::fs::metadata(path) else {
        return true;
    };
    !meta.is_file() || is_marked_program(&meta) || starts_as_program(path)
}

fn has_extension(name: &str, lists: &[&[&str]]) -> bool {
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    lists.iter().any(|list| list.contains(&extension.as_str()))
}

#[cfg(unix)]
fn is_marked_program(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_marked_program(_: &std::fs::Metadata) -> bool {
    false
}

/// Whether the file begins as a script or a program does (`#!`, ELF, Windows,
/// Mach-O). One that can't be read counts.
fn starts_as_program(path: &Path) -> bool {
    let mut head = Vec::new();
    if std::fs::File::open(path).and_then(|file| file.take(4).read_to_end(&mut head)).is_err() {
        return true;
    }
    const STARTS: [&[u8]; 8] = [
        b"#!",
        b"MZ",
        b"\x7fELF",
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
    ];
    STARTS.iter().any(|start| head.starts_with(start))
}

/// `name` as text: a character that would draw nothing, or reorder the ones
/// around it, as `\u{fffd}`.
pub fn shown_name(name: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{feff}')
            || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}')
    };
    name.chars().map(|c| if hidden(c) { char::REPLACEMENT_CHARACTER } else { c }).collect()
}

/// `name` in at most `max` columns, each character `width` wide: one too long
/// loses its middle, and keeps its extension.
pub fn short_name(name: &str, max: usize, width: impl Fn(char) -> usize) -> String {
    let wide = |s: &str| s.chars().map(&width).sum::<usize>();
    if wide(name) <= max {
        return name.to_string();
    }
    let room = max.saturating_sub(1);
    let extension = name.rfind('.').map_or(0, |dot| wide(&name[dot..]));
    let mut tail_room = extension.max(room / 2).min(room);
    let mut head_room = room - tail_room;
    let mut tail = name.len();
    for (at, c) in name.char_indices().rev() {
        let Some(left) = tail_room.checked_sub(width(c)) else { break };
        tail_room = left;
        tail = at;
    }
    let mut head = 0;
    for (at, c) in name.char_indices() {
        let Some(left) = head_room.checked_sub(width(c)) else { break };
        head_room = left;
        head = at + c.len_utf8();
    }
    format!("{}\u{2026}{}", &name[..head], &name[tail..])
}

/// What the file manager is called here.
pub fn file_manager() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder"
    } else if cfg!(windows) {
        "File Explorer"
    } else {
        "its folder"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("changelog");
        std::fs::create_dir_all(dir.join("assets/e")).unwrap();
        (home, dir)
    }

    fn put(path: &Path, bytes: &[u8]) -> PathBuf {
        std::fs::write(path, bytes).unwrap();
        canonicalize(path).unwrap()
    }

    #[test]
    fn a_file_in_the_changelog_opens_and_one_outside_says_why_it_doesnt() {
        let (home, dir) = folder();
        let inside = put(&dir.join("assets/e/report.pdf"), b"%PDF");
        let outside = put(&home.path().join("report.pdf"), b"%PDF");
        assert_eq!(Opening::in_changelog(&dir, "assets/e/report.pdf"), Ok(Opening::Open(inside)));
        for path in ["../report.pdf", "assets/../../report.pdf", outside.to_str().unwrap(), "../gone.pdf"] {
            let why = Opening::in_changelog(&dir, path).unwrap_err();
            assert_eq!(why, "The file is outside the changelog\u{2019}s folder", "{path}");
        }
        for path in ["assets/e/gone.pdf", "assets/e", ""] {
            assert_eq!(Opening::in_changelog(&dir, path).unwrap_err(), "The file is missing", "{path:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_the_file_it_leads_to() {
        use std::os::unix::fs::symlink;
        let (home, dir) = folder();
        put(&home.path().join("other.pdf"), b"%PDF");
        symlink(home.path().join("other.pdf"), dir.join("assets/e/out.pdf")).unwrap();
        symlink(home.path(), dir.join("assets/up")).unwrap();
        for path in ["assets/e/out.pdf", "assets/up/other.pdf"] {
            assert!(Opening::in_changelog(&dir, path).unwrap_err().contains("outside"), "{path}");
        }
        let script = put(&dir.join("assets/e/setup.command"), b"echo hi");
        symlink("setup.command", dir.join("assets/e/report.pdf")).unwrap();
        assert_eq!(Opening::in_changelog(&dir, "assets/e/report.pdf"), Ok(Opening::Reveal(script)));
    }

    #[test]
    fn documents_open_and_programs_are_revealed() {
        let (_home, dir) = folder();
        let opens = |name: &str, bytes: &[u8]| {
            let path = put(&dir.join(name), bytes);
            let opening = Opening::of(&path);
            assert_eq!(opening.path(), path);
            matches!(opening, Opening::Open(_))
        };
        for name in ["a.pdf", "shot.PNG", "demo.mp4", "bench.csv", "ci.log", "page.html", "logs.zip", "NOTES", "x.sketch"] {
            assert!(opens(name, b"text"), "{name}");
        }
        for name in ["a.command", "a.TERMINAL", "a.sh", "a.pdf.exe", "a.desktop", "a.AppImage", "a.lnk", "a.py", "a.vbs"] {
            assert!(!opens(name, b"text"), "{name}");
        }
        // One with no extension that says, by what it starts with.
        for (name, bytes) in [("script", &b"#!/bin/sh\n"[..]), ("elf", b"\x7fELF\x02"), ("mach.v2", b"\xcf\xfa\xed\xfe\x07")] {
            assert!(!opens(name, bytes), "{name}");
        }
        assert!(opens("trace.log", b"#! not a script"));
        assert!(is_program_name("a.exe. ") && !is_program_name("exe") && !is_program_name("a.exe.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_marked_as_a_program_is_revealed_unless_its_a_document() {
        use std::os::unix::fs::PermissionsExt;
        let (_home, dir) = folder();
        for (name, opens) in [("notes", false), ("notes.v2", false), ("notes.txt", true), ("shot.png", true)] {
            let path = put(&dir.join(name), b"text");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(matches!(Opening::of(&path), Opening::Open(_)), opens, "{name}");
        }
        assert!(matches!(Opening::of(&dir.join("assets")), Opening::Reveal(_)), "a folder");
    }

    #[test]
    fn a_name_shows_all_its_characters_and_its_extension() {
        assert_eq!(shown_name("report\u{202e}fdp.command"), "report\u{fffd}fdp.command");
        assert_eq!(shown_name("a\n\u{200b}b \u{e9}\u{1f600}.png"), "a\u{fffd}\u{fffd}b \u{e9}\u{1f600}.png");

        let short = |name: &str, max| short_name(name, max, |c| if c.is_ascii() { 1 } else { 2 });
        assert_eq!(short("notes.txt", 9), "notes.txt");
        assert_eq!(short("a-long-report-name.pdf", 13), "a-long\u{2026}me.pdf");
        assert_eq!(short("report.pdf                    .command", 20), "report.pdf\u{2026} .command");
        assert_eq!(short("abc.command", 9), "\u{2026}.command");
        assert_eq!(short("abc.command", 4), "\u{2026}and");
        assert_eq!(short("\u{65e5}\u{65e5}\u{65e5}\u{65e5}.png", 9), "\u{65e5}\u{65e5}\u{2026}.png");
        assert_eq!(short("abc", 0), "\u{2026}");
    }
}
