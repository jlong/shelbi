//! Which palette a client paints: its theme setting, read and resolved
//! against the machine.
//!
//! Each client has its own theme (`~/.shelbi/config.yaml`):
//!
//! ```yaml
//! tui:
//!   theme: omarchy       # roadster | omarchy | <theme id>
//!   appearance: auto     # auto | light | dark  (only used by roadster)
//! desktop:
//!   theme: omarchy
//!   appearance: auto
//! ```
//!
//! - **Unset `theme`** is the client's default: `omarchy` on a machine where
//!   Omarchy's active `colors.toml` exists, else `roadster`
//!   ([`ThemeChoice::default_for`]). It's decided at read time and never
//!   written, so a config copied between machines does the right thing.
//! - **`roadster`** is Shelbi's own palette in `appearance`'s mode (`auto`:
//!   the system appearance in the desktop app, dark in the TUI).
//! - **A theme id** (`tokyo-night`) is that [`catalog`](super::catalog)
//!   palette in its own mode; `appearance` doesn't apply.
//! - **`omarchy`** follows Omarchy's active theme. Off Omarchy it falls back
//!   to Roadster, with a [`Notice`].
//! - **An id Shelbi doesn't ship** (`ristretto`, a typo) takes the default,
//!   with a [`Notice`]. Never an error, never a failed load.
//!
//! [`ClientTheme::from_config`] reads a client's setting (falling back to
//! the legacy shared `theme:` both clients used before, while the config
//! upgrade hasn't moved it yet: [`migrate_legacy`]), and [`resolve`] turns
//! it into what to paint ([`Paint`]) for the machine it runs on
//! ([`Environment`]). Both clients go through here, so the two agree on
//! every rule above.

use shelbi_state::{ThemeClient, ThemePreference, ThemeSetting, UserConfig};

use super::catalog::{self, PaletteTheme, ROADSTER_ID};
use super::{omarchy, resolve_appearance, Appearance, Theme, ThemeColors};

/// The id that follows Omarchy's active theme.
pub const OMARCHY_ID: &str = "omarchy";

/// What a client's `theme:` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Shelbi's own palette, in the setting's `appearance`.
    Roadster,
    /// Omarchy's active theme, followed live.
    Omarchy,
    /// A palette Shelbi ships, in its own mode.
    Palette(&'static PaletteTheme),
}

impl ThemeChoice {
    /// The choice an id names: `roadster`, `omarchy` or a catalog palette's
    /// id (any case, surrounding space ignored). `None` for an id Shelbi
    /// doesn't ship.
    pub fn parse(id: &str) -> Option<ThemeChoice> {
        let id = id.trim().to_ascii_lowercase();
        match id.as_str() {
            ROADSTER_ID => Some(ThemeChoice::Roadster),
            OMARCHY_ID => Some(ThemeChoice::Omarchy),
            other => catalog::palette(other).map(ThemeChoice::Palette),
        }
    }

    /// The id a config writes for it.
    pub fn id(self) -> &'static str {
        match self {
            ThemeChoice::Roadster => ROADSTER_ID,
            ThemeChoice::Omarchy => OMARCHY_ID,
            ThemeChoice::Palette(p) => p.id,
        }
    }

    /// How a notice or Settings names it.
    pub fn name(self) -> &'static str {
        match self {
            ThemeChoice::Roadster => "Roadster",
            ThemeChoice::Omarchy => "Follow Omarchy",
            ThemeChoice::Palette(p) => p.name,
        }
    }

    /// A client's theme when its config doesn't name one (D6): follow
    /// Omarchy where it runs, else Roadster.
    pub fn default_for(omarchy_present: bool) -> ThemeChoice {
        if omarchy_present {
            ThemeChoice::Omarchy
        } else {
            ThemeChoice::Roadster
        }
    }
}

/// A client's theme setting, read: what its `theme:` names (`None`: the
/// default, because it's unset or names nothing Shelbi ships) and
/// Roadster's `appearance`. `Copy`, so a client can keep it with what it
/// painted and re-resolve when the machine changes (the system appearance,
/// Omarchy coming or going).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientTheme {
    pub choice: Option<ThemeChoice>,
    pub appearance: ThemePreference,
}

impl ClientTheme {
    /// Roadster in `appearance`: what each client's Theme control picks
    /// (Auto / Dark / Light) until Settings offers the other themes.
    pub fn roadster(appearance: ThemePreference) -> ClientTheme {
        ClientTheme {
            choice: Some(ThemeChoice::Roadster),
            appearance,
        }
    }

    /// `setting` read, with a notice when its `theme:` names a theme
    /// Shelbi doesn't ship (which then takes the default).
    pub fn read(setting: &ThemeSetting) -> (ClientTheme, Option<UnknownTheme>) {
        let id = setting.theme.as_deref().map(str::trim).filter(|id| !id.is_empty());
        let choice = id.and_then(ThemeChoice::parse);
        let unknown = match (id, choice) {
            (Some(id), None) => Some(UnknownTheme { id: id.to_string() }),
            _ => None,
        };
        let theme = ClientTheme {
            choice,
            appearance: setting.appearance.unwrap_or_default(),
        };
        (theme, unknown)
    }

    /// `client`'s setting in `cfg` ([`setting`]), read.
    pub fn from_config(cfg: &UserConfig, client: ThemeClient) -> (ClientTheme, Option<UnknownTheme>) {
        Self::read(&setting(cfg, client))
    }

    /// The setting a config writes for this: Roadster, `omarchy` or a
    /// palette's id, and the appearance (`auto` written too, so the keys
    /// say what the user picked).
    pub fn to_setting(self) -> ThemeSetting {
        ThemeSetting {
            theme: self.choice.map(|c| c.id().to_string()),
            appearance: Some(self.appearance),
        }
    }

    /// The theme this setting picks on a machine where Omarchy is (or isn't)
    /// present: the named one, else the default.
    pub fn choice_or_default(self, omarchy_present: bool) -> ThemeChoice {
        self.choice.unwrap_or(ThemeChoice::default_for(omarchy_present))
    }
}

/// `client`'s theme keys in `cfg`. A client with neither key set takes the
/// legacy top-level `theme:` both clients shared before each had its own,
/// read as the config upgrade will rewrite it ([`migrate_legacy`]): `dark`
/// and `light` are Roadster in that mode, and `auto` leaves the theme to
/// its default (Omarchy where it runs, else Roadster following the system),
/// so a config looks the same before the upgrade as after it.
pub fn setting(cfg: &UserConfig, client: ThemeClient) -> ThemeSetting {
    let keys = cfg.theme_keys(client);
    match cfg.legacy_theme {
        Some(legacy) if keys.is_empty() => legacy_setting(legacy, None),
        _ => keys,
    }
}

/// The keys the legacy `theme: <legacy>` becomes. `omarchy_present` decides
/// `auto`: `Some(true)` writes `omarchy`, `Some(false)` Roadster, and
/// `None` (a read, where the default decides the same thing live) leaves
/// the theme unset.
fn legacy_setting(legacy: ThemePreference, omarchy_present: Option<bool>) -> ThemeSetting {
    let roadster = |appearance| ThemeSetting {
        theme: Some(ROADSTER_ID.to_string()),
        appearance: Some(appearance),
    };
    match (legacy, omarchy_present) {
        (ThemePreference::Dark | ThemePreference::Light, _) => roadster(legacy),
        (ThemePreference::Auto, Some(true)) => ThemeSetting {
            theme: Some(OMARCHY_ID.to_string()),
            appearance: None,
        },
        (ThemePreference::Auto, Some(false)) => roadster(ThemePreference::Auto),
        (ThemePreference::Auto, None) => ThemeSetting {
            theme: None,
            appearance: Some(ThemePreference::Auto),
        },
    }
}

/// The config upgrade for the legacy shared `theme:`: write it into every
/// client that has no theme keys of its own, then remove it.
///
/// | Old | New, in `tui:` and `desktop:` |
/// |---|---|
/// | `theme: dark` | `theme: roadster`, `appearance: dark` |
/// | `theme: light` | `theme: roadster`, `appearance: light` |
/// | `theme: auto`, on Omarchy | `theme: omarchy` |
/// | `theme: auto`, elsewhere | `theme: roadster`, `appearance: auto` |
///
/// A client that already has keys keeps them (the legacy key never applied
/// to it), so nothing it shows changes. Returns whether `cfg` changed.
pub fn migrate_legacy(cfg: &mut UserConfig, omarchy_present: bool) -> bool {
    let Some(legacy) = cfg.legacy_theme.take() else {
        return false;
    };
    for client in ThemeClient::ALL {
        if cfg.theme_keys(client).is_empty() {
            cfg.set_theme_keys(client, legacy_setting(legacy, Some(omarchy_present)));
        }
    }
    true
}

/// A `theme:` id that names nothing Shelbi ships.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownTheme {
    /// The id as written (trimmed).
    pub id: String,
}

/// What the machine a client runs on says about its theme.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Environment {
    /// Omarchy's active theme, where Omarchy runs and its `colors.toml`
    /// reads as a palette.
    pub omarchy: Option<ThemeColors>,
    /// The system appearance, where the client can read it (the desktop
    /// window's); `None` in a terminal.
    pub system_is_dark: Option<bool>,
}

impl Environment {
    /// This machine now: Omarchy's active theme, read once
    /// ([`omarchy::state_dir`], so never on macOS or in this crate's tests),
    /// and `system_is_dark` as the client knows it.
    pub fn current(system_is_dark: Option<bool>) -> Environment {
        Environment {
            omarchy: omarchy::state_dir().and_then(|dir| omarchy::load(&dir)).map(|t| t.colors),
            system_is_dark,
        }
    }
}

/// What a client paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paint {
    /// Shelbi's own palette in this mode ([`Theme::dark`] / [`Theme::light`]).
    Roadster(Appearance),
    /// Omarchy's active theme, these colors.
    Omarchy(ThemeColors),
    /// A palette Shelbi ships.
    Palette(&'static PaletteTheme),
}

impl Paint {
    /// The palette's colors; `None` for Roadster, which isn't one.
    pub fn colors(self) -> Option<ThemeColors> {
        match self {
            Paint::Roadster(_) => None,
            Paint::Omarchy(colors) => Some(colors),
            Paint::Palette(p) => Some(p.colors()),
        }
    }

    /// The mode it paints in.
    pub fn appearance(self) -> Appearance {
        match self {
            Paint::Roadster(appearance) => appearance,
            Paint::Omarchy(colors) => colors.mode,
            Paint::Palette(p) => p.mode,
        }
    }

    /// The shared tokens for it (a palette's after the contrast pass).
    pub fn theme(self) -> Theme {
        match self {
            Paint::Roadster(appearance) => catalog::roadster(appearance),
            Paint::Omarchy(colors) => Theme::from_colors(&colors),
            Paint::Palette(p) => p.theme(),
        }
    }
}

/// Why a client doesn't paint the theme its config names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// `theme:` names a theme Shelbi doesn't ship: the default is painted.
    UnknownTheme { id: String, fallback: ThemeChoice },
    /// `theme: omarchy` on a machine without Omarchy: Roadster is painted.
    OmarchyAbsent,
}

impl Notice {
    /// The one line Settings shows for it.
    pub fn message(&self) -> String {
        match self {
            Notice::UnknownTheme { id, fallback } => {
                let showing = match fallback {
                    ThemeChoice::Omarchy => "Omarchy's theme".to_string(),
                    other => other.name().to_string(),
                };
                format!("Shelbi has no theme called \"{id}\", so it shows {showing}.")
            }
            Notice::OmarchyAbsent => "Omarchy isn't running on this machine, so Shelbi shows Roadster.".to_string(),
        }
    }
}

/// A client's theme resolved: what it shows and paints, and why it isn't
/// what the config names, when it isn't.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The theme painted, after the fallbacks.
    pub choice: ThemeChoice,
    pub paint: Paint,
    pub notice: Option<Notice>,
}

/// What `theme` paints on a machine like `env`. The setting's own unknown
/// id isn't known here ([`ClientTheme`] has dropped it); [`resolve_config`]
/// adds that notice.
pub fn resolve(theme: ClientTheme, env: &Environment) -> Resolved {
    let roadster = Paint::Roadster(resolve_appearance(theme.appearance, env.system_is_dark));
    match theme.choice_or_default(env.omarchy.is_some()) {
        ThemeChoice::Roadster => Resolved {
            choice: ThemeChoice::Roadster,
            paint: roadster,
            notice: None,
        },
        ThemeChoice::Omarchy => match env.omarchy {
            Some(colors) => Resolved {
                choice: ThemeChoice::Omarchy,
                paint: Paint::Omarchy(colors),
                notice: None,
            },
            None => Resolved {
                choice: ThemeChoice::Roadster,
                paint: roadster,
                notice: Some(Notice::OmarchyAbsent),
            },
        },
        ThemeChoice::Palette(p) => Resolved {
            choice: ThemeChoice::Palette(p),
            paint: Paint::Palette(p),
            notice: None,
        },
    }
}

/// `client`'s theme in `cfg`, resolved for `env`: [`ClientTheme::from_config`]
/// then [`resolve`], with the notice for an id Shelbi doesn't ship.
pub fn resolve_config(cfg: &UserConfig, client: ThemeClient, env: &Environment) -> Resolved {
    resolve_setting(&setting(cfg, client), env)
}

/// A client's theme keys (as [`setting`] reads them, or as its Settings
/// holds them before a save) resolved for `env`: [`ClientTheme::read`] then
/// [`resolve`], with the notice for an id Shelbi doesn't ship.
pub fn resolve_setting(keys: &ThemeSetting, env: &Environment) -> Resolved {
    let (theme, unknown) = ClientTheme::read(keys);
    let mut resolved = resolve(theme, env);
    if let Some(UnknownTheme { id }) = unknown {
        resolved.notice = Some(Notice::UnknownTheme {
            id,
            fallback: resolved.choice,
        });
    }
    resolved
}

/// The theme ids a config names that Shelbi doesn't ship, per client, for
/// `shelbi config lint` (each falls back to the default at read time).
pub fn unknown_ids(cfg: &UserConfig) -> Vec<(ThemeClient, String)> {
    ThemeClient::ALL
        .into_iter()
        .filter_map(|client| ClientTheme::from_config(cfg, client).1.map(|u| (client, u.id)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ThemePreference::{Auto, Dark, Light};

    /// A config with a legacy shared `theme:` and each client's keys.
    fn cfg(legacy: Option<ThemePreference>, tui: ThemeSetting, desktop: ThemeSetting) -> UserConfig {
        let mut c = UserConfig {
            legacy_theme: legacy,
            ..UserConfig::default()
        };
        c.set_theme_keys(ThemeClient::Tui, tui);
        c.set_theme_keys(ThemeClient::Desktop, desktop);
        c
    }

    fn keys(theme: Option<&str>, appearance: Option<ThemePreference>) -> ThemeSetting {
        ThemeSetting {
            theme: theme.map(str::to_string),
            appearance,
        }
    }

    fn none() -> ThemeSetting {
        ThemeSetting::default()
    }

    fn tokyo() -> ThemeColors {
        catalog::palette("tokyo-night").unwrap().colors()
    }

    const OFF: Environment = Environment {
        omarchy: None,
        system_is_dark: None,
    };

    fn on() -> Environment {
        Environment {
            omarchy: Some(tokyo()),
            system_is_dark: None,
        }
    }

    #[test]
    fn ids_parse_to_choices() {
        assert_eq!(ThemeChoice::parse("roadster"), Some(ThemeChoice::Roadster));
        assert_eq!(ThemeChoice::parse(" Omarchy "), Some(ThemeChoice::Omarchy));
        assert_eq!(ThemeChoice::parse("nord").map(ThemeChoice::id), Some("nord"));
        assert_eq!(ThemeChoice::parse("ristretto"), None, "never shipped");
        assert_eq!(ThemeChoice::parse("tokyo-nite"), None);
        for entry in catalog::entries() {
            assert_eq!(ThemeChoice::parse(entry.id()).map(ThemeChoice::id), Some(entry.id()));
        }
    }

    #[test]
    fn the_default_follows_omarchy_where_it_runs() {
        for tui in [none(), keys(None, Some(Light))] {
            let c = cfg(None, tui.clone(), none());
            let r = resolve_config(&c, ThemeClient::Tui, &on());
            assert_eq!((r.choice, r.paint, r.notice), (ThemeChoice::Omarchy, Paint::Omarchy(tokyo()), None), "{tui:?}");
            let r = resolve_config(&c, ThemeClient::Tui, &OFF);
            assert_eq!(r.choice, ThemeChoice::Roadster, "{tui:?}");
        }
    }

    #[test]
    fn roadster_paints_its_appearance() {
        let c = cfg(None, keys(Some("roadster"), None), keys(Some("roadster"), Some(Light)));
        let desktop = resolve_config(&c, ThemeClient::Desktop, &on());
        assert_eq!(desktop.paint, Paint::Roadster(Appearance::Light), "Omarchy present changes nothing");
        // auto: the system's in the desktop, dark in a terminal.
        let tui = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert_eq!(tui.paint, Paint::Roadster(Appearance::Dark));
        let sys_light = Environment {
            system_is_dark: Some(false),
            ..OFF
        };
        assert_eq!(resolve_config(&c, ThemeClient::Tui, &sys_light).paint, Paint::Roadster(Appearance::Light));
        assert_eq!(desktop.paint.theme(), Theme::light());
    }

    #[test]
    fn a_palette_paints_in_its_own_mode() {
        let latte = catalog::palette("catppuccin-latte").unwrap();
        let c = cfg(None, keys(Some("catppuccin-latte"), Some(Dark)), none());
        let r = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert_eq!((r.choice, r.paint, r.notice), (ThemeChoice::Palette(latte), Paint::Palette(latte), None));
        assert_eq!(r.paint.appearance(), Appearance::Light, "appearance doesn't apply");
        assert_eq!(r.paint.theme(), latte.theme());
        assert_eq!(r.paint.colors(), Some(latte.colors()));
        // Each client reads its own keys.
        assert_eq!(resolve_config(&c, ThemeClient::Desktop, &OFF).choice, ThemeChoice::Roadster);
    }

    #[test]
    fn omarchy_off_omarchy_falls_back_to_roadster_with_a_notice() {
        let c = cfg(None, none(), keys(Some("omarchy"), Some(Light)));
        let r = resolve_config(&c, ThemeClient::Desktop, &OFF);
        assert_eq!(r.choice, ThemeChoice::Roadster);
        assert_eq!(r.paint, Paint::Roadster(Appearance::Light));
        assert_eq!(r.notice, Some(Notice::OmarchyAbsent));
        assert!(r.notice.unwrap().message().contains("Omarchy"));
        assert_eq!(resolve_config(&c, ThemeClient::Desktop, &on()).paint, Paint::Omarchy(tokyo()));
    }

    #[test]
    fn an_unknown_id_falls_back_to_the_default_with_a_notice() {
        let c = cfg(None, keys(Some("ristretto"), Some(Light)), none());
        let r = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert_eq!(r.paint, Paint::Roadster(Appearance::Light));
        let notice = r.notice.unwrap();
        assert_eq!(
            notice,
            Notice::UnknownTheme {
                id: "ristretto".into(),
                fallback: ThemeChoice::Roadster
            }
        );
        assert_eq!(notice.message(), "Shelbi has no theme called \"ristretto\", so it shows Roadster.");
        let r = resolve_config(&c, ThemeClient::Tui, &on());
        assert_eq!(r.paint, Paint::Omarchy(tokyo()));
        assert!(r.notice.unwrap().message().ends_with("shows Omarchy's theme."));
        assert_eq!(unknown_ids(&c), vec![(ThemeClient::Tui, "ristretto".to_string())]);
        assert!(unknown_ids(&cfg(Some(Dark), keys(Some("nord"), None), keys(Some(" "), None))).is_empty());
    }

    /// The legacy shared `theme:`, read before the upgrade and after it,
    /// paints the same for each row of the migration table, on and off
    /// Omarchy.
    #[test]
    fn each_migration_row_looks_the_same_before_and_after() {
        let rows = [
            (Dark, false, keys(Some("roadster"), Some(Dark))),
            (Light, true, keys(Some("roadster"), Some(Light))),
            (Auto, true, keys(Some("omarchy"), None)),
            (Auto, false, keys(Some("roadster"), Some(Auto))),
        ];
        for (old, omarchy, want) in rows {
            let env = if omarchy { on() } else { OFF };
            for system_is_dark in [None, Some(true), Some(false)] {
                let env = Environment { system_is_dark, ..env };
                let mut before = cfg(Some(old), none(), none());
                before.editor = Some("hx".into());
                let mut after = before.clone();
                assert!(migrate_legacy(&mut after, omarchy));
                assert_eq!(after.legacy_theme, None, "removed");
                for client in ThemeClient::ALL {
                    assert_eq!(after.theme_keys(client), want, "theme: {old:?}, omarchy {omarchy}");
                    assert_eq!(
                        resolve_config(&before, client, &env),
                        resolve_config(&after, client, &env),
                        "theme: {old:?}, omarchy {omarchy}, {client:?}, {system_is_dark:?}"
                    );
                }
                assert_eq!(after.editor, before.editor, "nothing else moves");
                assert!(!migrate_legacy(&mut after, omarchy), "idempotent");
            }
        }
    }

    #[test]
    fn migration_leaves_a_client_with_its_own_keys_alone() {
        let mut c = cfg(Some(Light), keys(Some("nord"), None), none());
        let tui_before = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert!(migrate_legacy(&mut c, false));
        assert_eq!(c.theme_keys(ThemeClient::Tui), keys(Some("nord"), None));
        assert_eq!(c.theme_keys(ThemeClient::Desktop), keys(Some("roadster"), Some(Light)));
        assert_eq!(resolve_config(&c, ThemeClient::Tui, &OFF), tui_before);
    }

    #[test]
    fn the_theme_control_writes_roadster_and_its_appearance() {
        let picked = ClientTheme::roadster(Auto);
        let mut c = cfg(Some(Dark), none(), keys(Some("kanagawa"), None));
        c.set_theme_keys(ThemeClient::Tui, picked.to_setting());
        assert_eq!(c.theme_keys(ThemeClient::Tui), keys(Some("roadster"), Some(Auto)));
        assert_eq!(c.theme_keys(ThemeClient::Desktop), keys(Some("kanagawa"), None), "only its own client's");
        assert_eq!(ClientTheme::from_config(&c, ThemeClient::Tui).0, picked);
    }
}
