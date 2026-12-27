//! A project's icon (`icon:` in its settings): an image file of the
//! project's own that its tab in the desktop app shows, with an optional
//! second one for dark mode.
//!
//! ```yaml
//! icon: site/public/favicon.svg
//! # or
//! icon:
//!   light: site/public/icon.png
//!   dark: site/public/icon-dark.png
//! # or, once the user has removed it
//! icon: none
//! ```
//!
//! Paths are relative to the project's folder. One icon serves both modes; a
//! project can't have only a dark one. `none` isn't the same as no key: it
//! says the user doesn't want an icon, so the orchestrator never looks for
//! one again. (A file that is really called `none` is written `./none`.)
//!
//! This module is what the setting says. Which files may be an icon, and
//! whether one is there, is `shelbi_app::project_icon`'s.

use std::collections::BTreeMap;

use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// What `icon:` is once the user has removed the icon.
pub const REMOVED: &str = "none";

/// The two files of an icon, as written: relative to the project's folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectIcon {
    pub light: String,
    /// The one dark mode uses. `None` uses `light` there too.
    pub dark: Option<String>,
}

impl ProjectIcon {
    /// One icon for both modes.
    pub fn new(path: impl Into<String>) -> ProjectIcon {
        ProjectIcon { light: path.into(), dark: None }
    }

    /// The file a mode shows.
    pub fn for_mode(&self, dark: bool) -> &str {
        match &self.dark {
            Some(path) if dark => path,
            _ => &self.light,
        }
    }
}

/// The project's `icon:` setting.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IconSetting {
    /// The user removed it: there's none, and none is to be looked for.
    Removed,
    Icon(ProjectIcon),
}

impl IconSetting {
    pub fn icon(&self) -> Option<&ProjectIcon> {
        match self {
            IconSetting::Removed => None,
            IconSetting::Icon(icon) => Some(icon),
        }
    }
}

/// The spellings in the YAML.
#[derive(Deserialize)]
#[serde(untagged)]
enum Written {
    Path(String),
    // A map and not a struct, which would take a list too.
    Pair(BTreeMap<String, Option<String>>),
}

/// Why an `icon:` value isn't one, for `shelbi config lint`.
pub const EXPECTED: &str = "expected an image's path, `light:` and `dark:` paths (`light:` is required), or `none`";

impl Serialize for IconSetting {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            IconSetting::Removed => s.serialize_str(REMOVED),
            IconSetting::Icon(ProjectIcon { light, dark: None }) => s.serialize_str(light),
            IconSetting::Icon(ProjectIcon { light, dark }) => {
                let mut pair = s.serialize_map(None)?;
                pair.serialize_entry("light", light)?;
                pair.serialize_entry("dark", dark)?;
                pair.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for IconSetting {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let expected = || serde::de::Error::custom(EXPECTED);
        let path = |text: String| Some(text.trim().to_string()).filter(|text| !text.is_empty());
        match Written::deserialize(d).map_err(|_| expected())? {
            Written::Path(text) => match path(text).ok_or_else(expected)? {
                text if text.eq_ignore_ascii_case(REMOVED) => Ok(IconSetting::Removed),
                text => Ok(IconSetting::Icon(ProjectIcon::new(text))),
            },
            Written::Pair(mut pair) => {
                let light = pair.remove("light").flatten();
                let dark = pair.remove("dark").flatten();
                if !pair.is_empty() {
                    return Err(expected());
                }
                Ok(IconSetting::Icon(ProjectIcon {
                    light: light.and_then(path).ok_or_else(expected)?,
                    dark: dark.map(|dark| path(dark).ok_or_else(expected)).transpose()?,
                }))
            }
        }
    }
}

/// The project's `icon:` field: a value that isn't one reads as none, so it
/// never fails the project's load (`shelbi config lint` reports it).
pub fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IconSetting>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Maybe {
        Icon(IconSetting),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::<Maybe>::deserialize(d)? {
        Some(Maybe::Icon(icon)) => Some(icon),
        Some(Maybe::Other(_)) | None => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(yaml: &str) -> Result<IconSetting, String> {
        yaml_serde::from_str(yaml).map_err(|e| e.to_string())
    }

    #[test]
    fn each_spelling_reads_and_writes_back_as_it_was() {
        let pair = ProjectIcon { light: "a.png".into(), dark: Some("b.png".into()) };
        for (yaml, setting) in [
            ("site/favicon.svg\n", IconSetting::Icon(ProjectIcon::new("site/favicon.svg"))),
            ("light: a.png\ndark: b.png\n", IconSetting::Icon(pair)),
            ("none\n", IconSetting::Removed),
        ] {
            assert_eq!(read(yaml).as_ref(), Ok(&setting));
            assert_eq!(yaml_serde::to_string(&setting).unwrap(), yaml);
        }
        // A pair with no dark one is just an icon.
        assert_eq!(read("light: a.png\n"), Ok(IconSetting::Icon(ProjectIcon::new("a.png"))));
        assert_eq!(read("./none\n"), Ok(IconSetting::Icon(ProjectIcon::new("./none"))));
    }

    #[test]
    fn what_isnt_an_icon_says_what_one_is() {
        for yaml in ["dark: b.png\n", "''\n", "12\n", "[a.png]\n", "light: a.png\ndrak: b.png\n", "light: ''\n"] {
            let refused = read(yaml).unwrap_err();
            assert!(refused.contains("`light:` is required"), "{yaml}: {refused}");
        }
    }

    #[test]
    fn dark_mode_uses_the_dark_one_when_there_is_one() {
        let one = ProjectIcon::new("a.png");
        assert_eq!((one.for_mode(false), one.for_mode(true)), ("a.png", "a.png"));
        let two = ProjectIcon { dark: Some("b.png".into()), ..one };
        assert_eq!((two.for_mode(false), two.for_mode(true)), ("a.png", "b.png"));
    }
}
