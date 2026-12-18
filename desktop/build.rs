//! Two jobs: embed `macos/Info.plist` in the binary's `__TEXT,__info_plist`
//! section, and generate Acknowledgements' crate list ([`licenses`]). About's
//! copyright year is `shelbi-app`'s (its build script sets it), shared with
//! the TUI.
//!
//! macOS names an unbundled executable's app menu (the bold name in the menu
//! bar) from the main bundle's `CFBundleName`, and for a bare binary the
//! main bundle's Info.plist is this embedded section. Without it `cargo run`
//! shows "shelbi-desktop" in the menu bar. `scripts/bundle.sh` builds the
//! real `.app` with its own Info.plist (`macos/Shelbi.app.plist`), which
//! wins inside the bundle; this one only covers running unbundled.

#[path = "../crates/shelbi-app/build_support/licenses.rs"]
mod licenses;

/// The app's list: the crates `shelbi_app::licenses::shared_entries` shows
/// (`SHARED_FEATURED` / `SHARED_FILES`) and the app's own featured crates
/// (`src/licenses.rs`): option-ext (MPL 2.0, inside the dirs crate gpui's font
/// loading uses; the `shelbi` binary no longer links it), GPUI and gpui-kit.
/// gpui-kit's package ships no license file, so its entry shows gpui-base's
/// (the same repository's Apache License); Lucide's icons ship inside
/// gpui-kit-assets.
const LICENSES: licenses::Config = licenses::Config {
    long_tail_skip: &[
        "alacritty_terminal",
        "nucleo-matcher",
        "option-ext",
        "portable-pty",
        "gpui-pre",
        "gpui-kit",
    ],
    featured_files: &[
        ("alacritty_terminal", "LICENSE-APACHE"),
        ("nucleo-matcher", "LICENSE"),
        ("option-ext", "LICENSE.txt"),
        ("portable-pty", "LICENSE.md"),
        ("gpui-pre", "LICENSE-APACHE"),
        ("gpui-base", "LICENSE-APACHE"),
        ("gpui-kit-assets", "LICENSE-LUCIDE"),
    ],
    ..WINDOWS_LICENSES
};

/// The same on Windows, where option-ext doesn't ship (it comes in through
/// the dirs crate, which GPUI's font loading links on macOS and Linux only).
const WINDOWS_LICENSES: licenses::Config = licenses::Config {
    root: None,
    subject: "the app",
    long_tail_skip: &[
        "alacritty_terminal",
        "nucleo-matcher",
        "portable-pty",
        "gpui-pre",
        "gpui-kit",
    ],
    featured_files: &[
        ("alacritty_terminal", "LICENSE-APACHE"),
        ("nucleo-matcher", "LICENSE"),
        ("portable-pty", "LICENSE.md"),
        ("gpui-pre", "LICENSE-APACHE"),
        ("gpui-base", "LICENSE-APACHE"),
        ("gpui-kit-assets", "LICENSE-LUCIDE"),
    ],
    rerun_if_changed: &["Cargo.lock", "Cargo.toml", "../crates/shelbi-app/build_support/licenses.rs"],
};

fn main() {
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    licenses::generate(if windows { &WINDOWS_LICENSES } else { &LICENSES });
    if windows {
        windows_icon::embed();
    }
    println!("cargo:rerun-if-changed=macos/Info.plist");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let plist = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("macos/Info.plist");
        println!(
            "cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}",
            plist.display()
        );
    }
}

/// Windows: `packaging/windows/Shelbi.ico` becomes the executable's icon,
/// group icon resource 1. That one resource is what Explorer, the Start menu
/// and a shortcut show for the `.exe`, and what gpui loads
/// (`LoadImageW(module, 1, IMAGE_ICON, ...)`) as its window class's icon, so
/// the taskbar, Alt+Tab and the title bar show it too. Without it they all
/// show Windows' generic program icon.
///
/// The resource file is written here rather than compiled from an `.rc`, so
/// the build needs neither the SDK's `rc.exe` nor a crate to find it: a
/// `.res` is a short list of headed records (the `RESOURCEHEADER` layout in
/// Win32's "Resource File Formats"), and MSVC's `link.exe` takes one as an
/// input file. Each frame of the `.ico` becomes an `RT_ICON` record, and an
/// `RT_GROUP_ICON` record lists them by size, so Windows picks the frame
/// drawn for the size it needs instead of scaling another.
mod windows_icon {
    use std::path::Path;

    const ICO: &str = "packaging/windows/Shelbi.ico";
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    /// The group's name: `MAKEINTRESOURCE(1)`, the id gpui loads.
    const GROUP_ID: u16 = 1;
    /// `LANG_NEUTRAL`, which `FindResource` matches whatever the UI language.
    const LANGUAGE: u16 = 0;

    pub fn embed() {
        println!("cargo:rerun-if-changed={ICO}");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
            println!("cargo:warning=the Windows icon is only embedded with the MSVC linker");
            return;
        }
        let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let ico = std::fs::read(Path::new(&manifest).join(ICO)).expect("read packaging/windows/Shelbi.ico");
        let res = Path::new(&std::env::var("OUT_DIR").unwrap()).join("shelbi-icon.res");
        std::fs::write(&res, resource_file(&ico)).expect("write the icon resource");
        println!("cargo:rustc-link-arg-bins={}", res.display());
    }

    /// The `.res` holding `ico`'s frames and their group.
    fn resource_file(ico: &[u8]) -> Vec<u8> {
        let u16_at = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap());
        assert!(ico.len() >= 6 && u16_at(0) == 0 && u16_at(2) == 1, "{ICO} isn't an icon file");
        let count = u16_at(4);
        // A .res opens with an empty record that marks the 32-bit format.
        let mut res = Vec::new();
        record(&mut res, 0, 0, 0, &[]);
        let mut group = Vec::new();
        group.extend_from_slice(&[0, 0, 1, 0]);
        group.extend_from_slice(&count.to_le_bytes());
        for i in 0..count {
            // ICONDIRENTRY: width, height, colors, reserved, planes, bit
            // count, then the image's size and offset in the file.
            let entry = 6 + 16 * i as usize;
            let size = u32_at(entry + 8) as usize;
            let offset = u32_at(entry + 12) as usize;
            let image = ico.get(offset..offset + size).expect("an icon frame runs past the end of the file");
            let id = i + 1;
            record(&mut res, RT_ICON, id, 0x1010, image);
            // GRPICONDIRENTRY: the same first twelve bytes, then the frame's
            // RT_ICON id in place of its offset.
            group.extend_from_slice(&ico[entry..entry + 12]);
            group.extend_from_slice(&id.to_le_bytes());
        }
        record(&mut res, RT_GROUP_ICON, GROUP_ID, 0x1030, &group);
        res
    }

    /// One `RESOURCEHEADER` with a numeric type and name, then `data`, padded
    /// to a four-byte boundary.
    fn record(res: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
        res.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
        res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
        res.extend_from_slice(&[0xFF, 0xFF]);
        res.extend_from_slice(&kind.to_le_bytes()); // TYPE
        res.extend_from_slice(&[0xFF, 0xFF]);
        res.extend_from_slice(&name.to_le_bytes()); // NAME
        res.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
        res.extend_from_slice(&flags.to_le_bytes()); // MemoryFlags
        res.extend_from_slice(&LANGUAGE.to_le_bytes()); // LanguageId
        res.extend_from_slice(&0u32.to_le_bytes()); // Version
        res.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
        res.extend_from_slice(data);
        res.resize(res.len().next_multiple_of(4), 0);
    }
}
