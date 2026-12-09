//! The themes Shelbi ships: Roadster, its own, and 22 palettes adapted from
//! Omarchy's bundled themes.
//!
//! The palettes are Omarchy's `themes/<id>/colors.toml`
//! (https://github.com/omacom/omarchy, commit e828d50c, MIT), embedded from
//! `crates/shelbi-app/themes/`. Each keeps Omarchy's id and name and is
//! credited, with its scheme's author and license, in the repo's
//! `THIRD_PARTY_NOTICES.md`. Colors only: no wallpaper, preview or other
//! art ships with them.
//!
//! Omarchy's Ristretto isn't here and must never be: its colors are Monokai
//! Pro's, whose license forbids redistribution. Following a user's own
//! active Omarchy theme ([`super::omarchy`]) still reads whatever it is.

use super::{Appearance, TerminalColors, Theme, ThemeColors};

/// Where a palette's colors come from, with its license.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Credit {
    /// The color scheme, as `THIRD_PARTY_NOTICES.md` names it.
    pub scheme: &'static str,
    pub author: &'static str,
    pub url: &'static str,
    /// An SPDX-style license id (`MIT`, `CC0-1.0`, `MIT/X11`).
    pub license: &'static str,
}

/// The repository every palette file is copied from.
pub const OMARCHY: Credit = Credit {
    scheme: "Omarchy",
    author: "David Heinemeier Hansson",
    url: "https://github.com/omacom/omarchy",
    license: "MIT",
};

/// The Omarchy commit the palette files were copied at.
pub const OMARCHY_COMMIT: &str = "e828d50c";

/// One of the palettes adapted from Omarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteTheme {
    /// Omarchy's folder name (`tokyo-night`): the id a config names.
    pub id: &'static str,
    /// How Settings shows it (`Tokyo Night`).
    pub name: &'static str,
    /// The palette's one mode (its `mode =`).
    pub mode: Appearance,
    /// The schemes it is based on (besides [`OMARCHY`], every palette's
    /// source).
    pub credits: &'static [Credit],
    /// Its `colors.toml`.
    pub source: &'static str,
}

impl PaletteTheme {
    /// Its colors, parsed.
    pub fn colors(&self) -> ThemeColors {
        ThemeColors::parse(self.source).unwrap_or_else(|| panic!("{}: a shipped palette parses", self.id))
    }

    /// Its shared tokens, after the contrast pass ([`Theme::from_colors`]).
    pub fn theme(&self) -> Theme {
        Theme::from_colors(&self.colors())
    }

    /// Its terminal colors.
    pub fn terminal(&self) -> TerminalColors {
        TerminalColors::from_colors(&self.colors())
    }
}

/// An entry in the theme list: Roadster, which has a light and a dark
/// side, or a palette, which has one mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogEntry {
    Roadster,
    Palette(&'static PaletteTheme),
}

/// Roadster's id.
pub const ROADSTER_ID: &str = "roadster";

impl CatalogEntry {
    pub fn id(&self) -> &'static str {
        match self {
            Self::Roadster => ROADSTER_ID,
            Self::Palette(p) => p.id,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Roadster => "Roadster",
            Self::Palette(p) => p.name,
        }
    }

    /// The palette's one mode; `None` for Roadster, which has both.
    pub fn mode(&self) -> Option<Appearance> {
        match self {
            Self::Roadster => None,
            Self::Palette(p) => Some(p.mode),
        }
    }

    /// Whom its colors are credited to; none for Shelbi's own.
    pub fn credits(&self) -> &'static [Credit] {
        match self {
            Self::Roadster => &[],
            Self::Palette(p) => p.credits,
        }
    }

    /// Its shared tokens in `appearance` (which only Roadster takes; a
    /// palette is its own mode).
    pub fn theme(&self, appearance: Appearance) -> Theme {
        match self {
            Self::Roadster => roadster(appearance),
            Self::Palette(p) => p.theme(),
        }
    }
}

/// Roadster, Shelbi's own palette, in `appearance`.
pub fn roadster(appearance: Appearance) -> Theme {
    match appearance {
        Appearance::Dark => Theme::dark(),
        Appearance::Light => Theme::light(),
    }
}

/// Every theme, as Settings lists them: Roadster first, then the palettes.
pub fn entries() -> impl Iterator<Item = CatalogEntry> {
    std::iter::once(CatalogEntry::Roadster).chain(PALETTES.iter().map(CatalogEntry::Palette))
}

/// The theme with `id`, if Shelbi ships one.
pub fn find(id: &str) -> Option<CatalogEntry> {
    entries().find(|e| e.id() == id)
}

/// The palette with `id`, if Shelbi ships one.
pub fn palette(id: &str) -> Option<&'static PaletteTheme> {
    PALETTES.iter().find(|p| p.id == id)
}

const fn credit(scheme: &'static str, author: &'static str, url: &'static str, license: &'static str) -> Credit {
    Credit {
        scheme,
        author,
        url,
        license,
    }
}

const TOKYO_NIGHT: Credit = credit(
    "Tokyo Night",
    "enkia / tokyo-night org",
    "https://github.com/tokyo-night/tokyo-night-vscode-theme",
    "MIT",
);
const CATPPUCCIN: Credit = credit(
    "Catppuccin (Mocha, Latte)",
    "Catppuccin org",
    "https://github.com/catppuccin/catppuccin",
    "MIT",
);
const EVERFOREST: Credit = credit("Everforest", "sainnhe", "https://github.com/sainnhe/everforest", "MIT");
const GRUVBOX_MATERIAL: Credit =
    credit("Gruvbox Material", "sainnhe", "https://github.com/sainnhe/gruvbox-material", "MIT");
const GRUVBOX: Credit = credit(
    "Gruvbox",
    "Pavel Pertsev (morhetz)",
    "https://github.com/morhetz/gruvbox",
    "MIT/X11",
);
const KANAGAWA: Credit = credit("Kanagawa", "rebelot", "https://github.com/rebelot/kanagawa.nvim", "MIT");
const NORD: Credit = credit("Nord", "Sven Greb / nordtheme", "https://github.com/nordtheme/nord", "MIT");
const ROSE_PINE: Credit = credit(
    "Rosé Pine (Dawn)",
    "Rosé Pine org",
    "https://github.com/rose-pine/rose-pine-theme",
    "MIT",
);
const FLEXOKI: Credit = credit("Flexoki", "Steph Ango (kepano)", "https://github.com/kepano/flexoki", "MIT");
const MATTE_BLACK: Credit = credit("Matte Black", "tahayvr", "https://github.com/tahayvr/matteblack.nvim", "MIT");
const MIASMA: Credit = credit("Miasma", "xero", "https://github.com/xero/miasma.nvim", "CC0-1.0");
const RETRO_82: Credit = credit("Retro 82", "OldJobobo", "https://github.com/OldJobobo/retro-82.nvim", "CC0-1.0");
const LAST_HORIZON: Credit = credit(
    "Last Horizon",
    "HANCORE-linux",
    "https://github.com/HANCORE-linux/omarchy-lasthorizon-theme",
    "MIT",
);
const SOLITUDE: Credit = credit(
    "Solitude",
    "HANCORE-linux",
    "https://github.com/HANCORE-linux/omarchy-solitude-theme",
    "MIT",
);
const STARSHIP: Credit = credit(
    "Starship",
    "Erik Johansson",
    "https://github.com/erikrjohansson/omarchy-starship-to-orbit-theme",
    "MIT",
);
/// A palette original to Omarchy, by Bjarne Øverli.
const fn bjarne(scheme: &'static str) -> Credit {
    credit(scheme, "Bjarne Øverli, via Omarchy", OMARCHY.url, "MIT")
}
/// A palette original to Omarchy, by its author.
const fn dhh(scheme: &'static str) -> Credit {
    credit(scheme, "David Heinemeier Hansson, via Omarchy", OMARCHY.url, "MIT")
}

macro_rules! palette {
    ($id:literal, $name:literal, $mode:ident, [$($credit:expr),+ $(,)?]) => {
        PaletteTheme {
            id: $id,
            name: $name,
            mode: Appearance::$mode,
            credits: &[$($credit),+],
            source: include_str!(concat!("../../themes/", $id, ".toml")),
        }
    };
}

/// The palettes, in Settings' order.
pub const PALETTES: &[PaletteTheme] = &[
    palette!("tokyo-night", "Tokyo Night", Dark, [TOKYO_NIGHT]),
    palette!("catppuccin", "Catppuccin Mocha", Dark, [CATPPUCCIN]),
    palette!("catppuccin-latte", "Catppuccin Latte", Light, [CATPPUCCIN]),
    palette!("everforest", "Everforest", Dark, [EVERFOREST]),
    palette!("gruvbox", "Gruvbox", Dark, [GRUVBOX_MATERIAL, GRUVBOX]),
    palette!("kanagawa", "Kanagawa", Dark, [KANAGAWA]),
    palette!("nord", "Nord", Dark, [NORD]),
    palette!("rose-pine", "Rosé Pine Dawn", Light, [ROSE_PINE]),
    palette!("flexoki-light", "Flexoki Light", Light, [FLEXOKI]),
    palette!("matte-black", "Matte Black", Dark, [MATTE_BLACK]),
    palette!("ethereal", "Ethereal", Dark, [bjarne("Ethereal")]),
    palette!("hackerman", "Hackerman", Dark, [bjarne("Hackerman")]),
    palette!("white", "White", Light, [bjarne("White")]),
    palette!("lupine", "Lupine", Light, [bjarne("Lupine")]),
    palette!("miasma", "Miasma", Dark, [MIASMA]),
    palette!("retro-82", "Retro 82", Dark, [RETRO_82]),
    palette!("last-horizon", "Last Horizon", Dark, [LAST_HORIZON]),
    palette!("solitude", "Solitude", Dark, [SOLITUDE]),
    palette!("jade-horse", "Jade Horse", Dark, [dhh("Jade Horse")]),
    palette!("starship", "Starship", Dark, [STARSHIP]),
    palette!("vantablack", "Vantablack", Dark, [bjarne("Vantablack")]),
    palette!("lumon", "Lumon", Dark, [dhh("Lumon")]),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::contrast::{meet_contrast, Contrast};
    use crate::theme::{derive, Rgb};
    use std::path::{Path, PathBuf};

    fn crate_dir() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    fn themes_dir() -> PathBuf {
        crate_dir().join("themes")
    }

    #[test]
    fn roadster_comes_first_then_22_palettes() {
        let ids: Vec<_> = entries().map(|e| e.id()).collect();
        assert_eq!(ids.len(), 23);
        assert_eq!(ids[0], ROADSTER_ID);
        assert_eq!(find("roadster"), Some(CatalogEntry::Roadster));
        assert_eq!(find("roadster").unwrap().name(), "Roadster");
        assert_eq!(find("roadster").unwrap().mode(), None);
        assert_eq!(CatalogEntry::Roadster.theme(Appearance::Light), Theme::light());
        assert_eq!(CatalogEntry::Roadster.theme(Appearance::Dark), Theme::dark());
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "ids are unique");
        assert_eq!(find("rose-pine").unwrap().name(), "Rosé Pine Dawn");
        assert_eq!(find("rose-pine").unwrap().mode(), Some(Appearance::Light));
        assert_eq!(find("catppuccin").unwrap().name(), "Catppuccin Mocha");
        assert_eq!(find("nope"), None);
    }

    /// Ristretto is Monokai Pro's palette, whose license forbids
    /// redistribution: never in the catalog, under any name, nor its colors.
    #[test]
    fn ristretto_never_ships() {
        assert!(find("ristretto").is_none());
        let ristretto_background = Rgb::hex(0x2c2525);
        for p in PALETTES {
            assert!(!p.id.contains("ristretto") && !p.name.to_lowercase().contains("ristretto"));
            assert_ne!(p.colors().background, ristretto_background, "{}: Ristretto's background", p.id);
        }
        for file in std::fs::read_dir(themes_dir()).unwrap() {
            let name = file.unwrap().file_name().to_string_lossy().to_lowercase();
            assert!(!name.contains("ristretto"), "{name}");
        }
    }

    /// Each entry's mode is its file's `mode =`, which every file states.
    #[test]
    fn each_palette_is_its_files_mode() {
        for p in PALETTES {
            assert!(p.source.lines().any(|l| l.trim_start().starts_with("mode =")), "{}: no mode", p.id);
            assert_eq!(p.colors().mode, p.mode, "{}", p.id);
            assert_eq!(p.theme().appearance, p.mode, "{}", p.id);
        }
    }

    /// The themes directory holds exactly the catalog's palettes: every file
    /// is a listed `<id>.toml` (so no image, preview or wallpaper sits
    /// there), and each says where it came from and under what license.
    #[test]
    fn the_themes_dir_is_the_catalog_and_nothing_else() {
        let mut files: Vec<String> = std::fs::read_dir(themes_dir())
            .unwrap()
            .map(|f| f.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        let mut expected: Vec<String> = PALETTES.iter().map(|p| format!("{}.toml", p.id)).collect();
        expected.sort();
        assert_eq!(files, expected);
        for p in PALETTES {
            let header: String = p.source.lines().take_while(|l| l.starts_with('#')).collect::<Vec<_>>().join("\n");
            assert!(header.contains(OMARCHY.url) && header.contains(OMARCHY_COMMIT), "{}: source commit", p.id);
            assert!(header.contains(&format!("themes/{}/colors.toml", p.id)), "{}: source path", p.id);
            assert!(header.contains("Omarchy is MIT"), "{}: Omarchy's license", p.id);
            for c in p.credits {
                assert!(header.contains(c.license), "{}: {}'s license", p.id, c.scheme);
            }
        }
    }

    /// Every credit matches its line in `THIRD_PARTY_NOTICES.md`: the
    /// scheme, author, URL and license, in that order, on one `- ` line.
    #[test]
    fn every_credit_matches_the_notices_file() {
        let path = crate_dir().join("../../THIRD_PARTY_NOTICES.md");
        let notices = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(notices.contains(OMARCHY.url) && notices.contains(OMARCHY_COMMIT), "Omarchy's source");
        assert!(notices.contains("Copyright (c) David Heinemeier Hansson"), "Omarchy's MIT notice");
        assert!(notices.contains("crates/shelbi-app/themes/"), "the notices name where the palettes live");
        let lines: Vec<Vec<&str>> = notices
            .lines()
            .filter_map(|l| l.strip_prefix("- "))
            .map(|l| l.split(" · ").collect())
            .collect();
        for p in PALETTES {
            assert!(!p.credits.is_empty(), "{}: credited", p.id);
            for c in p.credits {
                let found = lines.iter().any(|fields| {
                    fields.len() >= 4
                        && (fields[0] == c.scheme || fields[0].split(", ").any(|s| s == c.scheme))
                        && fields[1] == c.author
                        && fields[2] == c.url
                        && fields[3].starts_with(c.license)
                });
                assert!(found, "{}: no notices line for {c:?}", p.id);
            }
        }
    }

    /// The acceptance bar: on every palette, every pairing the clients draw
    /// with the shared tokens meets its minimum after the contrast pass,
    /// with no exceptions; and the pass moves only what's drawn in front.
    #[test]
    fn every_palette_passes_every_contrast_pairing() {
        let mut failures = Vec::new();
        for p in PALETTES {
            let theme = p.theme();
            for x in theme.pairings() {
                if x.ratio() < x.min {
                    failures.push(format!("{}: {} {:.2} < {}", p.id, x.what, x.ratio(), x.min));
                }
            }
            let c = p.colors();
            assert_eq!(theme.canvas.rgb, c.background, "{}: the canvas is the palette's", p.id);
            assert_eq!(theme.background.rgb, c.dark_background, "{}", p.id);
            assert_eq!(meet_contrast(theme), theme, "{}: the pass settles", p.id);
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Fills that sit side by side read apart in every palette.
    #[test]
    fn every_palette_keeps_its_fills_apart() {
        for p in PALETTES {
            let t = p.theme();
            let pairs = [
                ("button", t.button, "input", t.input),
                ("button_primary", t.button_primary, "input", t.input),
                ("button_danger", t.button_danger, "input", t.input),
                ("row_hover", t.row_hover, "selection", t.selection),
                ("input_well", t.input_well, "search", t.search),
                ("dialog", t.dialog, "dialog_control", t.dialog_control),
                ("dialog_control", t.dialog_control, "segment", t.segment),
                ("dialog_control", t.dialog_control, "input_focus", t.input_focus),
                ("primary", t.primary, "dialog_control", t.dialog_control),
                ("input", t.input, "input_focus", t.input_focus),
                ("input", t.input, "input_invalid", t.input_invalid),
                ("input_focus", t.input_focus, "input_invalid", t.input_invalid),
            ];
            for (a, x, b, y) in pairs {
                assert_ne!(x.rgb, y.rgb, "{}: {a} and {b} are the same color", p.id);
            }
        }
    }

    /// The golden snapshot: each palette's derived roles, shared tokens and
    /// terminal colors, checked in under `src/theme/golden/`, so a change
    /// to the mapping shows as a diff. `SHELBI_UPDATE_GOLDEN=1 cargo test -p
    /// shelbi-app theme::catalog` rewrites them.
    #[test]
    fn every_palette_matches_its_golden_snapshot() {
        let dir = crate_dir().join("src/theme/golden");
        let update = std::env::var_os("SHELBI_UPDATE_GOLDEN").is_some();
        let mut stale = Vec::new();
        for p in PALETTES {
            let path = dir.join(format!("{}.txt", p.id));
            let now = snapshot(p);
            if update {
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(&path, &now).unwrap();
                continue;
            }
            let golden = std::fs::read_to_string(&path).unwrap_or_default();
            if golden != now {
                stale.push(p.id);
            }
        }
        assert!(
            stale.is_empty(),
            "derived colors changed for {stale:?}; check the diff, then rerun with SHELBI_UPDATE_GOLDEN=1"
        );
        let mut files: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name()).collect();
        files.sort();
        assert_eq!(files.len(), PALETTES.len(), "one snapshot per palette, no strays");
    }

    fn snapshot(p: &PaletteTheme) -> String {
        let c = p.colors();
        let mut out = format!(
            "# {} ({}): derived by shelbi_app::theme. Regenerate with SHELBI_UPDATE_GOLDEN=1.\nmode {:?}\n",
            p.name, p.id, p.mode
        );
        out.push_str("\n[roles]\n");
        for (name, c) in derive(&c).named() {
            out.push_str(&format!("{name} {}\n", c.css()));
        }
        out.push_str("\n[tokens]\n");
        for (name, s) in p.theme().tokens() {
            out.push_str(&format!("{name} {}\n", s.rgb.css()));
        }
        let t = p.terminal();
        out.push_str("\n[terminal]\n");
        for (name, c) in [
            ("foreground", t.foreground),
            ("background", t.background),
            ("cursor", t.cursor),
            ("cursor_text", t.cursor_text),
            ("selection_background", t.selection_background),
            ("selection_foreground", t.selection_foreground),
        ] {
            out.push_str(&format!("{name} {}\n", c.css()));
        }
        for (i, c) in t.ansi.iter().enumerate() {
            out.push_str(&format!("color{i} {}\n", c.css()));
        }
        out
    }
}
