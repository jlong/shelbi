//! Which palette a client paints: its theme setting, read and resolved
//! against the machine.
//!
//! Each client has its own theme setting (`~/.shelbi/config.yaml`): a mode
//! and one theme per mode.
//!
//! ```yaml
//! tui:
//!   appearance: auto           # auto | light | dark | omarchy
//!   light_theme: roadster      # roadster | <a light theme's id>
//!   dark_theme: tokyo-night    # roadster | <a dark theme's id>
//! desktop:
//!   appearance: omarchy
//! ```
//!
//! - **`appearance`** picks which of the two is painted: `light` and `dark`
//!   their own, `auto` the system appearance's (in the TUI, that of the
//!   terminal it runs in), and `omarchy` neither: it follows
//!   Omarchy's active theme, its palette and its mode. Unset is the client's
//!   default ([`ClientTheme::mode_or_default`], D6): `omarchy` on a machine
//!   where Omarchy's active `colors.toml` exists, else `auto`. It's decided
//!   at read time and never written, so a config copied between machines
//!   does the right thing. Off Omarchy, `omarchy` reads as `auto`, with a
//!   [`Notice`].
//! - **`light_theme` / `dark_theme`**: `roadster` (Shelbi's own, and what
//!   unset means) or a [`catalog`](super::catalog) palette of that mode. An
//!   id Shelbi doesn't ship (`ristretto`, a typo), or a palette of the other
//!   mode, is Roadster for that slot, with a [`Notice`]. Never an error,
//!   never a failed load.
//! - **The legacy `theme:`**, the single theme a client had before it had
//!   one per mode, is still read while neither slot is set: a palette fills
//!   the slot for its own mode and its mode becomes the mode (so the client
//!   looks as it did), `omarchy` is the Omarchy mode, and `roadster` leaves
//!   the slots to Roadster (in `appearance`, else `auto`). Settings writes
//!   only the new keys.
//!
//! [`ClientTheme::from_config`] reads a client's setting (falling back to
//! the legacy shared top-level `theme:` both clients used before each had
//! its own, while the config upgrade hasn't moved it yet:
//! [`migrate_legacy`]), and [`resolve`] turns it into what to paint
//! ([`Paint`]) for the machine it runs on ([`Environment`]). Both clients go
//! through here, so the two agree on every rule above.

use shelbi_state::{ThemeClient, ThemePreference, ThemeSetting, UserConfig};

use super::catalog::{self, PaletteTheme, ROADSTER_ID};
use super::{omarchy, resolve_appearance, Appearance, Theme, ThemeColors};

/// The id that follows Omarchy's active theme (the legacy `theme:`'s
/// spelling of the Omarchy mode).
pub const OMARCHY_ID: &str = "omarchy";

/// Every mode, in the order a mode switcher shows them. Omarchy is offered
/// only where it runs ([`modes`]).
pub const MODES: [ThemePreference; 4] = [
    ThemePreference::Auto,
    ThemePreference::Light,
    ThemePreference::Dark,
    ThemePreference::Omarchy,
];

/// The modes a client's switcher offers on a machine where Omarchy is (or
/// isn't) present.
pub fn modes(omarchy_present: bool) -> &'static [ThemePreference] {
    if omarchy_present {
        &MODES
    } else {
        &MODES[..3]
    }
}

/// A mode's label in a switcher.
pub fn mode_label(mode: ThemePreference) -> &'static str {
    match mode {
        ThemePreference::Auto => "Auto",
        ThemePreference::Light => "Light",
        ThemePreference::Dark => "Dark",
        ThemePreference::Omarchy => "Omarchy",
    }
}

/// The mode that paints `appearance`'s theme.
pub fn preference(appearance: Appearance) -> ThemePreference {
    match appearance {
        Appearance::Light => ThemePreference::Light,
        Appearance::Dark => ThemePreference::Dark,
    }
}

/// A theme: in a slot (Roadster or a palette), or what a client paints
/// (also Omarchy's active theme).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    /// Shelbi's own palette, in the mode of the slot it's in.
    Roadster,
    /// Omarchy's active theme, followed live. Never in a slot: it's a mode.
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

    /// Whether it can be `mode`'s theme: Roadster in either, a palette only
    /// in its own mode, Omarchy in neither.
    pub fn fits(self, mode: Appearance) -> bool {
        match self {
            ThemeChoice::Roadster => true,
            ThemeChoice::Omarchy => false,
            ThemeChoice::Palette(p) => p.mode == mode,
        }
    }
}

/// A client's theme setting, read: its mode (`None`: the default, because
/// it's unset) and the theme each mode paints. `Copy`, so a client can keep
/// it with what it painted and re-resolve when the machine changes (the
/// system appearance, Omarchy coming or going).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientTheme {
    pub mode: Option<ThemePreference>,
    /// Light mode's theme: Roadster or a light palette.
    pub light: ThemeChoice,
    /// Dark mode's theme: Roadster or a dark palette.
    pub dark: ThemeChoice,
}

impl Default for ClientTheme {
    fn default() -> Self {
        ClientTheme {
            mode: None,
            light: ThemeChoice::Roadster,
            dark: ThemeChoice::Roadster,
        }
    }
}

impl ClientTheme {
    /// `mode` with Roadster in both slots.
    pub fn roadster(mode: ThemePreference) -> ClientTheme {
        ClientTheme {
            mode: Some(mode),
            ..ClientTheme::default()
        }
    }

    /// The mode on a machine where Omarchy is (or isn't) present: the one
    /// set, else the default (D6): Omarchy where it runs, else Auto.
    pub fn mode_or_default(self, omarchy_present: bool) -> ThemePreference {
        self.mode.unwrap_or(if omarchy_present {
            ThemePreference::Omarchy
        } else {
            ThemePreference::Auto
        })
    }

    /// `mode`'s theme.
    pub fn slot(self, mode: Appearance) -> ThemeChoice {
        match mode {
            Appearance::Light => self.light,
            Appearance::Dark => self.dark,
        }
    }

    /// With `choice` as `mode`'s theme. A choice that can't be (a palette of
    /// the other mode, Omarchy) changes nothing.
    pub fn with_slot(mut self, mode: Appearance, choice: ThemeChoice) -> ClientTheme {
        if choice.fits(mode) {
            match mode {
                Appearance::Light => self.light = choice,
                Appearance::Dark => self.dark = choice,
            }
        }
        self
    }

    /// With `mode` as its mode.
    pub fn with_mode(self, mode: ThemePreference) -> ClientTheme {
        ClientTheme {
            mode: Some(mode),
            ..self
        }
    }

    /// `setting` read, with a notice for each key that names a theme Shelbi
    /// doesn't ship (or one of the other mode), which then takes Roadster
    /// (a slot) or changes nothing (the legacy `theme`).
    pub fn read(setting: &ThemeSetting) -> (ClientTheme, Vec<UnknownTheme>) {
        let clean = |v: &Option<String>| v.as_deref().map(str::trim).filter(|id| !id.is_empty()).map(str::to_string);
        let mut theme = ClientTheme {
            mode: setting.appearance,
            ..ClientTheme::default()
        };
        let mut unknown = Vec::new();
        let slots = [
            (Appearance::Light, clean(&setting.light_theme)),
            (Appearance::Dark, clean(&setting.dark_theme)),
        ];
        if slots.iter().all(|(_, id)| id.is_none()) {
            if let Some(id) = clean(&setting.theme) {
                match ThemeChoice::parse(&id) {
                    Some(ThemeChoice::Roadster) => theme.mode = Some(theme.mode.unwrap_or_default()),
                    Some(ThemeChoice::Omarchy) => theme.mode = Some(ThemePreference::Omarchy),
                    Some(ThemeChoice::Palette(p)) => {
                        theme = theme.with_slot(p.mode, ThemeChoice::Palette(p)).with_mode(preference(p.mode));
                    }
                    None => unknown.push(UnknownTheme { id, slot: None }),
                }
            }
        }
        for (mode, id) in slots {
            let Some(id) = id else { continue };
            match ThemeChoice::parse(&id).filter(|c| c.fits(mode)) {
                Some(choice) => theme = theme.with_slot(mode, choice),
                None => unknown.push(UnknownTheme { id, slot: Some(mode) }),
            }
        }
        (theme, unknown)
    }

    /// `client`'s setting in `cfg` ([`setting`]), read.
    pub fn from_config(cfg: &UserConfig, client: ThemeClient) -> (ClientTheme, Vec<UnknownTheme>) {
        Self::read(&setting(cfg, client))
    }

    /// The keys a config writes for this: the mode (left unset while it's
    /// the default) and both slots' ids (`roadster` written too, so the
    /// keys say what the user picked). Never the legacy `theme`.
    pub fn to_setting(self) -> ThemeSetting {
        ThemeSetting {
            theme: None,
            appearance: self.mode,
            light_theme: Some(self.light.id().to_string()),
            dark_theme: Some(self.dark.id().to_string()),
        }
    }
}

/// `client`'s theme keys in `cfg`. A client with no key set takes the
/// legacy top-level `theme:` both clients shared before each had its own,
/// read as the config upgrade will rewrite it ([`migrate_legacy`]): `dark`
/// and `light` are that mode, and `auto` leaves the mode to its default
/// (Omarchy where it runs, else Auto), so a config looks the same before
/// the upgrade as after it.
pub fn setting(cfg: &UserConfig, client: ThemeClient) -> ThemeSetting {
    let keys = cfg.theme_keys(client);
    match cfg.legacy_theme {
        Some(legacy) if keys.is_empty() => legacy_setting(legacy, None),
        _ => keys,
    }
}

/// The keys the legacy `theme: <legacy>` becomes. `omarchy_present` decides
/// `auto`: `Some(true)` writes `omarchy`, `Some(false)` `auto`, and `None`
/// (a read, where the default decides the same thing live) leaves the mode
/// unset. The slots stay Roadster, as the legacy key painted.
fn legacy_setting(legacy: ThemePreference, omarchy_present: Option<bool>) -> ThemeSetting {
    let appearance = match (legacy, omarchy_present) {
        (ThemePreference::Auto, Some(true)) => Some(ThemePreference::Omarchy),
        (ThemePreference::Auto, None) => None,
        (other, _) => Some(other),
    };
    ThemeSetting {
        appearance,
        ..ThemeSetting::default()
    }
}

/// The config upgrade for the legacy shared `theme:`: write it into every
/// client that has no theme keys of its own, then remove it.
///
/// | Old | New, in `tui:` and `desktop:` |
/// |---|---|
/// | `theme: dark` | `appearance: dark` |
/// | `theme: light` | `appearance: light` |
/// | `theme: auto`, on Omarchy | `appearance: omarchy` |
/// | `theme: auto`, elsewhere | `appearance: auto` |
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

/// A theme key that names nothing Shelbi ships, or a palette of the other
/// mode in a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownTheme {
    /// The id as written (trimmed).
    pub id: String,
    /// The slot it names (`light_theme` / `dark_theme`); `None` for the
    /// legacy `theme`.
    pub slot: Option<Appearance>,
}

impl UnknownTheme {
    /// The key it's written under (`light_theme`, `dark_theme`, `theme`).
    pub fn key(&self) -> &'static str {
        slot_key(self.slot)
    }
}

fn slot_key(slot: Option<Appearance>) -> &'static str {
    match slot {
        Some(Appearance::Light) => "light_theme",
        Some(Appearance::Dark) => "dark_theme",
        None => "theme",
    }
}

/// What the machine a client runs on says about its theme.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Environment {
    /// Omarchy's active theme, where Omarchy runs and its `colors.toml`
    /// reads as a palette.
    pub omarchy: Option<ThemeColors>,
    /// The system appearance, where the client can read it: the desktop
    /// window's, or in the TUI whether its terminal's background is dark.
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
    /// A theme key names a theme Shelbi doesn't ship (or, in a slot, one of
    /// the other mode): that slot is Roadster; the legacy `theme` (`slot:
    /// None`) changes nothing.
    UnknownTheme { id: String, slot: Option<Appearance> },
    /// The Omarchy mode on a machine without Omarchy: Auto is painted.
    OmarchyAbsent,
}

impl Notice {
    /// The one line Settings shows for it.
    pub fn message(&self) -> String {
        match self {
            Notice::UnknownTheme { id, slot: Some(mode) } => {
                let mode = match mode {
                    Appearance::Light => "light",
                    Appearance::Dark => "dark",
                };
                format!("Shelbi has no {mode} theme called \"{id}\", so {mode} mode shows Roadster.")
            }
            Notice::UnknownTheme { id, slot: None } => {
                format!("Shelbi has no theme called \"{id}\", so it shows its default.")
            }
            Notice::OmarchyAbsent => "Omarchy isn't running on this machine, so Shelbi uses Auto mode.".to_string(),
        }
    }
}

/// A client's theme resolved: what it shows and paints, and why it isn't
/// what the config names, when it isn't.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The theme painted, after the fallbacks: Omarchy, or the painted
    /// mode's slot.
    pub choice: ThemeChoice,
    /// The mode whose slot is painted (Settings marks that section active);
    /// `None` while Omarchy's theme is.
    pub section: Option<Appearance>,
    pub paint: Paint,
    pub notice: Option<Notice>,
}

/// What `theme` paints on a machine like `env`. A setting's own unknown ids
/// aren't known here ([`ClientTheme`] has dropped them); [`resolve_setting`]
/// adds those notices.
pub fn resolve(theme: ClientTheme, env: &Environment) -> Resolved {
    let mode = theme.mode_or_default(env.omarchy.is_some());
    if let (ThemePreference::Omarchy, Some(colors)) = (mode, env.omarchy) {
        return Resolved {
            choice: ThemeChoice::Omarchy,
            section: None,
            paint: Paint::Omarchy(colors),
            notice: None,
        };
    }
    let appearance = resolve_appearance(mode, env.system_is_dark);
    let choice = theme.slot(appearance);
    let paint = match choice {
        ThemeChoice::Palette(p) => Paint::Palette(p),
        ThemeChoice::Roadster | ThemeChoice::Omarchy => Paint::Roadster(appearance),
    };
    Resolved {
        choice,
        section: Some(appearance),
        paint,
        notice: (mode == ThemePreference::Omarchy).then_some(Notice::OmarchyAbsent),
    }
}

/// `client`'s theme in `cfg`, resolved for `env`: [`ClientTheme::from_config`]
/// then [`resolve`], with the notice for an id Shelbi doesn't ship.
pub fn resolve_config(cfg: &UserConfig, client: ThemeClient, env: &Environment) -> Resolved {
    resolve_setting(&setting(cfg, client), env)
}

/// A client's theme keys (as [`setting`] reads them, or as its Settings
/// holds them before a save) resolved for `env`: [`ClientTheme::read`] then
/// [`resolve`], with the notice for a key that names nothing Shelbi ships
/// ([`with_unknown`]).
pub fn resolve_setting(keys: &ThemeSetting, env: &Environment) -> Resolved {
    let (theme, unknown) = ClientTheme::read(keys);
    with_unknown(resolve(theme, env), &unknown)
}

/// `resolved` with a notice for one of `unknown` (the keys its setting
/// named that Shelbi doesn't ship) when nothing more pressing has one: the
/// painted slot's first, then the legacy `theme`'s, then the other slot's.
pub fn with_unknown(mut resolved: Resolved, unknown: &[UnknownTheme]) -> Resolved {
    if resolved.notice.is_none() {
        let rank = |u: &&UnknownTheme| match u.slot {
            s if s == resolved.section => 0,
            None => 1,
            Some(_) => 2,
        };
        resolved.notice = unknown.iter().min_by_key(rank).map(|u| Notice::UnknownTheme {
            id: u.id.clone(),
            slot: u.slot,
        });
    }
    resolved
}

/// The theme ids a config names that Shelbi doesn't ship (or that sit in
/// the other mode's slot), per client and key, for `shelbi config lint`
/// (each falls back at read time).
pub fn unknown_ids(cfg: &UserConfig) -> Vec<(ThemeClient, &'static str, String)> {
    ThemeClient::ALL
        .into_iter()
        .flat_map(|client| {
            ClientTheme::from_config(cfg, client)
                .1
                .into_iter()
                .map(move |u| (client, u.key(), u.id))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ThemePreference::{Auto, Dark, Light, Omarchy};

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

    /// Keys: the mode and the two slots.
    fn keys(appearance: Option<ThemePreference>, light: Option<&str>, dark: Option<&str>) -> ThemeSetting {
        ThemeSetting {
            theme: None,
            appearance,
            light_theme: light.map(str::to_string),
            dark_theme: dark.map(str::to_string),
        }
    }

    /// Keys from before a theme per mode: the legacy `theme` and `appearance`.
    fn legacy(theme: Option<&str>, appearance: Option<ThemePreference>) -> ThemeSetting {
        ThemeSetting {
            theme: theme.map(str::to_string),
            appearance,
            ..ThemeSetting::default()
        }
    }

    fn none() -> ThemeSetting {
        ThemeSetting::default()
    }

    fn pal(id: &str) -> ThemeChoice {
        ThemeChoice::Palette(catalog::palette(id).unwrap())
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

    fn system(dark: bool) -> Environment {
        Environment {
            system_is_dark: Some(dark),
            ..OFF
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
    fn a_slot_takes_roadster_or_a_palette_of_its_mode() {
        assert!(ThemeChoice::Roadster.fits(Appearance::Light) && ThemeChoice::Roadster.fits(Appearance::Dark));
        assert!(pal("white").fits(Appearance::Light) && !pal("white").fits(Appearance::Dark));
        assert!(!ThemeChoice::Omarchy.fits(Appearance::Dark));
        let t = ClientTheme::default().with_slot(Appearance::Light, pal("nord"));
        assert_eq!(t, ClientTheme::default(), "a dark palette isn't light mode's");
        let light = catalog::PALETTES.iter().filter(|p| p.mode == Appearance::Light).count();
        assert_eq!((light, catalog::PALETTES.len() - light), (5, 17));
    }

    #[test]
    fn the_mode_picks_which_slot_paints() {
        let c = cfg(None, keys(Some(Light), Some("catppuccin-latte"), Some("tokyo-night")), none());
        let latte = catalog::palette("catppuccin-latte").unwrap();
        let r = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert_eq!((r.choice, r.section, r.paint, r.notice), (pal("catppuccin-latte"), Some(Appearance::Light), Paint::Palette(latte), None));
        assert_eq!(r.paint.theme(), latte.theme());

        // Switching the mode swaps the theme, in either direction.
        let mut dark = c.clone();
        dark.tui.appearance = Some(Dark);
        let r = resolve_config(&dark, ThemeClient::Tui, &OFF);
        assert_eq!((r.choice, r.section), (pal("tokyo-night"), Some(Appearance::Dark)));

        // Auto: the system's in the desktop, dark in a terminal.
        let mut auto = c.clone();
        auto.tui.appearance = Some(Auto);
        assert_eq!(resolve_config(&auto, ThemeClient::Tui, &OFF).choice, pal("tokyo-night"));
        assert_eq!(resolve_config(&auto, ThemeClient::Tui, &system(false)).choice, pal("catppuccin-latte"));
        assert_eq!(resolve_config(&auto, ThemeClient::Tui, &system(true)).choice, pal("tokyo-night"));

        // Each client reads its own keys.
        assert_eq!(resolve_config(&c, ThemeClient::Desktop, &OFF).paint, Paint::Roadster(Appearance::Dark));
    }

    #[test]
    fn unset_slots_are_roadster_in_their_mode() {
        let c = cfg(None, keys(Some(Light), None, Some("nord")), none());
        let r = resolve_config(&c, ThemeClient::Tui, &on());
        assert_eq!((r.choice, r.paint), (ThemeChoice::Roadster, Paint::Roadster(Appearance::Light)), "Omarchy present changes nothing");
        assert_eq!(r.paint.theme(), Theme::light());
    }

    #[test]
    fn the_default_mode_follows_omarchy_where_it_runs() {
        for tui in [none(), keys(None, None, Some("nord")), legacy(Some("ristretto"), None)] {
            let c = cfg(None, tui.clone(), none());
            let r = resolve_config(&c, ThemeClient::Tui, &on());
            assert_eq!((r.choice, r.section, r.paint), (ThemeChoice::Omarchy, None, Paint::Omarchy(tokyo())), "{tui:?}");
            let r = resolve_config(&c, ThemeClient::Tui, &system(false));
            assert_eq!(r.section, Some(Appearance::Light), "off Omarchy the default is Auto: {tui:?}");
        }
    }

    #[test]
    fn the_omarchy_mode_follows_omarchy_and_reads_as_auto_without_it() {
        let c = cfg(None, none(), keys(Some(Omarchy), Some("white"), Some("nord")));
        assert_eq!(resolve_config(&c, ThemeClient::Desktop, &on()).paint, Paint::Omarchy(tokyo()));
        let r = resolve_config(&c, ThemeClient::Desktop, &system(false));
        assert_eq!((r.choice, r.section), (pal("white"), Some(Appearance::Light)));
        assert_eq!(r.notice, Some(Notice::OmarchyAbsent));
        assert!(r.notice.unwrap().message().contains("Omarchy"));
        assert_eq!(resolve_config(&c, ThemeClient::Desktop, &OFF).choice, pal("nord"), "a terminal's Auto is dark");
    }

    #[test]
    fn a_slot_naming_nothing_of_its_mode_is_roadster_with_a_notice() {
        // An unknown id, and a dark palette in light mode's slot.
        let c = cfg(None, keys(Some(Light), Some("ristretto"), Some("white")), none());
        let r = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert_eq!(r.paint, Paint::Roadster(Appearance::Light));
        let notice = r.notice.unwrap();
        assert_eq!(notice, Notice::UnknownTheme { id: "ristretto".into(), slot: Some(Appearance::Light) }, "the painted slot's first");
        assert_eq!(notice.message(), "Shelbi has no light theme called \"ristretto\", so light mode shows Roadster.");
        let (theme, unknown) = ClientTheme::from_config(&c, ThemeClient::Tui);
        assert_eq!((theme.light, theme.dark), (ThemeChoice::Roadster, ThemeChoice::Roadster));
        assert_eq!(unknown.iter().map(UnknownTheme::key).collect::<Vec<_>>(), ["light_theme", "dark_theme"]);
        assert_eq!(
            unknown_ids(&c),
            vec![(ThemeClient::Tui, "light_theme", "ristretto".to_string()), (ThemeClient::Tui, "dark_theme", "white".to_string())]
        );
        // The other slot's still shows when the painted one is fine.
        let c = cfg(None, keys(Some(Light), Some("white"), Some("purple")), none());
        let r = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert_eq!(r.choice, pal("white"));
        assert!(r.notice.unwrap().message().contains("no dark theme called \"purple\""));
        assert!(unknown_ids(&cfg(Some(Dark), keys(None, Some("white"), None), keys(None, Some(" "), None))).is_empty());
    }

    /// A client's legacy single `theme:` keeps its look: a palette lands in
    /// its mode's slot and its mode is kept, `omarchy` is the Omarchy mode,
    /// `roadster` paints Roadster in the appearance.
    #[test]
    fn the_legacy_client_theme_keeps_its_look() {
        let read = |theme, appearance| ClientTheme::read(&legacy(Some(theme), appearance));
        let (t, unknown) = read("tokyo-night", Some(Light));
        assert_eq!(t, ClientTheme { mode: Some(Dark), light: ThemeChoice::Roadster, dark: pal("tokyo-night") });
        assert!(unknown.is_empty());
        let (t, _) = read("catppuccin-latte", None);
        assert_eq!((t.mode, t.light), (Some(Light), pal("catppuccin-latte")));
        for env in [OFF, system(true), system(false), on()] {
            let r = resolve_setting(&legacy(Some("catppuccin-latte"), Some(Dark)), &env);
            assert_eq!(r.choice, pal("catppuccin-latte"), "{env:?}");
        }
        assert_eq!(read("omarchy", Some(Light)).0, ClientTheme::roadster(Omarchy));
        assert_eq!(read("roadster", Some(Light)).0, ClientTheme::roadster(Light));
        assert_eq!(read("roadster", None).0, ClientTheme::roadster(Auto), "Roadster on Omarchy stays Roadster");
        let (t, unknown) = read("ristretto", Some(Light));
        assert_eq!(t, ClientTheme::roadster(Light));
        assert_eq!(unknown, vec![UnknownTheme { id: "ristretto".into(), slot: None }]);
        assert_eq!(resolve_setting(&legacy(Some("ristretto"), None), &OFF).notice.unwrap().message(), "Shelbi has no theme called \"ristretto\", so it shows its default.");

        // Once either slot is set the legacy key is ignored, and a save
        // writes only the new keys.
        let mixed = ThemeSetting { light_theme: Some("white".into()), ..legacy(Some("nord"), Some(Dark)) };
        let (t, _) = ClientTheme::read(&mixed);
        assert_eq!((t.mode, t.light, t.dark), (Some(Dark), pal("white"), ThemeChoice::Roadster));
        let saved = read("tokyo-night", None).0.to_setting();
        assert_eq!(saved, keys(Some(Dark), Some("roadster"), Some("tokyo-night")));
        assert_eq!(ClientTheme::read(&saved).0, read("tokyo-night", None).0, "round trips");
    }

    /// The legacy shared `theme:`, read before the upgrade and after it,
    /// paints the same for each row of the migration table, on and off
    /// Omarchy.
    #[test]
    fn each_migration_row_looks_the_same_before_and_after() {
        let rows = [
            (Dark, false, keys(Some(Dark), None, None)),
            (Light, true, keys(Some(Light), None, None)),
            (Auto, true, keys(Some(Omarchy), None, None)),
            (Auto, false, keys(Some(Auto), None, None)),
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
        let mut c = cfg(Some(Light), legacy(Some("nord"), None), none());
        let tui_before = resolve_config(&c, ThemeClient::Tui, &OFF);
        assert!(migrate_legacy(&mut c, false));
        assert_eq!(c.theme_keys(ThemeClient::Tui), legacy(Some("nord"), None));
        assert_eq!(c.theme_keys(ThemeClient::Desktop), keys(Some(Light), None, None));
        assert_eq!(resolve_config(&c, ThemeClient::Tui, &OFF), tui_before);
    }

    #[test]
    fn a_save_writes_only_its_own_clients_new_keys() {
        let picked = ClientTheme::default().with_slot(Appearance::Dark, pal("kanagawa")).with_mode(Light);
        let mut c = cfg(Some(Dark), legacy(Some("nord"), Some(Dark)), legacy(Some("kanagawa"), None));
        c.set_theme_keys(ThemeClient::Tui, picked.to_setting());
        assert_eq!(c.theme_keys(ThemeClient::Tui), keys(Some(Light), Some("roadster"), Some("kanagawa")));
        assert_eq!(c.theme_keys(ThemeClient::Desktop), legacy(Some("kanagawa"), None), "only its own client's");
        assert_eq!(ClientTheme::from_config(&c, ThemeClient::Tui).0, picked);
        // The default mode stays unset, so it keeps following the machine.
        assert_eq!(ClientTheme::default().to_setting().appearance, None);
    }

    #[test]
    fn the_switcher_offers_omarchy_only_where_it_runs() {
        assert_eq!(modes(false).iter().map(|m| mode_label(*m)).collect::<Vec<_>>(), ["Auto", "Light", "Dark"]);
        assert_eq!(modes(true).last(), Some(&Omarchy));
        assert_eq!(ClientTheme::default().mode_or_default(true), Omarchy);
        assert_eq!(ClientTheme::default().mode_or_default(false), Auto);
        assert_eq!(ClientTheme::roadster(Light).mode_or_default(true), Light);
    }
}
