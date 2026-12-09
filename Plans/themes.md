# Themes: Roadster plus 22 Omarchy-based themes

Status: **draft for John's review. Nothing is built yet.**
Date: 2026-12-09

## Goal

Make Shelbi's colors a choice, in **both clients** (the TUI and the desktop app):

- **Roadster**, Shelbi's own theme (today's built-in palette), with Light, Dark and Auto.
- **22 themes based on Omarchy's bundled themes** (Omarchy's 23 minus Ristretto, D1), on every OS, not only on Omarchy.
- **Follow Omarchy**: on an Omarchy machine, track whatever theme Omarchy is set to (what `auto` does in the desktop today).

Picking a theme recolors everything live (both clients already re-theme without a restart). Settings show each theme as a swatch preview.

## What exists today

- **Desktop, on Omarchy** (`desktop/src/theme/omarchy.rs`, `desktop/docs/theme.md` "Omarchy themes"): with `theme: auto`, the desktop reads `~/.local/state/omarchy/current/theme/colors.toml` and maps it onto every role of its `Palette` (`derive`). It then fixes any text, icon or edge that misses the contrast rules (`meet_contrast`), and takes the terminal's 16 colors from the theme. It polls four times a second, so an Omarchy switch recolors within a second.
- **Repo copies of the palettes:** `desktop/src/theme/omarchy_themes/*.toml` holds a copy of the 23 `colors.toml` files. They are compiled **only into tests** (`#[cfg(test)] SHIPPED`), which check every theme meets contrast. They aren't in the shipped binary.
- **TUI** (`crates/shelbi-tui/src/theme.rs`): it has `auto | dark | light` from `~/.shelbi/config.yaml::theme`. The dark tokens map to the terminal's own palette slots, so they follow the user's terminal colors. Tokens can also be exact RGB, and the TUI falls back to the nearest xterm-256 color when the terminal doesn't advertise truecolor. So it can paint an exact palette today.
- **Config:** `theme: auto | dark | light` (`shelbi_state::ThemePreference`), plus a contrast setting and the desktop's window opacity.

## The theme list

Source: Omarchy `omacom/omarchy` (formerly basecamp/omarchy), default branch `quattro` at `e828d50c` (2026-12-08), release v4.6.0. The repo has 24 theme folders. The manual's "twenty-three themes" (`manual/39-themes.md`) are all of them except `anduril-bluechip`. That one arrived in v4.6.0, carries a `hardware` file, and is only offered on one Anduril device.

The palette for each is its `colors.toml`: about 26 semantic keys (`background` plus three shades, `foreground` plus three shades, `accent`, `selection`, `muted`, six ANSI hues and their bright versions, optional `orange` and `brown`, and `mode`). The terminal's 16 colors follow Omarchy's own mapping (`bin/omarchy-theme-color`).

| # | Id | Shown as | Mode | Based on | License | Verdict |
|---|---|---|---|---|---|---|
| 1 | `tokyo-night` | Tokyo Night | dark | Tokyo Night (enkia / tokyo-night org) | MIT | ship |
| 2 | `catppuccin` | Catppuccin Mocha | dark | Catppuccin | MIT | ship |
| 3 | `catppuccin-latte` | Catppuccin Latte | light | Catppuccin | MIT | ship |
| 4 | `everforest` | Everforest | dark | sainnhe/everforest | MIT | ship |
| 5 | `gruvbox` | Gruvbox | dark | Gruvbox Material (sainnhe) and Gruvbox (morhetz) | MIT, MIT/X11 | ship |
| 6 | `kanagawa` | Kanagawa | dark | rebelot/kanagawa.nvim | MIT | ship |
| 7 | `nord` | Nord | dark | nordtheme/nord | MIT | ship |
| 8 | `rose-pine` | Rosé Pine Dawn | **light** | Rosé Pine | MIT | ship |
| 9 | `flexoki-light` | Flexoki Light | light | kepano/flexoki | MIT | ship |
| 10 | `matte-black` | Matte Black | dark | tahayvr/matteblack.nvim | MIT | ship |
| 11 | `ethereal` | Ethereal | dark | Omarchy original (Bjarne Øverli) | Omarchy MIT | ship |
| 12 | `hackerman` | Hackerman | dark | Bjarne Øverli (merged into Omarchy) | Omarchy MIT | ship |
| 13 | `white` | White | light | Omarchy original | Omarchy MIT | ship |
| 14 | `lupine` | Lupine | light | Bjarne Øverli (merged into Omarchy) | Omarchy MIT | ship |
| 15 | `miasma` | Miasma | dark | xero/miasma.nvim | CC0 | ship |
| 16 | `retro-82` | Retro 82 | dark | OldJobobo/retro-82.nvim | CC0 | ship |
| 17 | `last-horizon` | Last Horizon | dark | HANCORE-linux | MIT | ship |
| 18 | `solitude` | Solitude | dark | HANCORE-linux (ashen, noctokai) | MIT | ship |
| 19 | `jade-horse` | Jade Horse | dark | Omarchy original (DHH) | Omarchy MIT | ship |
| 20 | `starship` | Starship | dark | Erik Johansson | MIT | ship (name kept, D3) |
| 21 | `vantablack` | Vantablack | dark | Omarchy original | Omarchy MIT | ship (name kept, D3) |
| 22 | `lumon` | Lumon | dark | Omarchy original (DHH) | Omarchy MIT | ship (name kept, D2) |
| – | `ristretto` | – | dark | **Monokai Pro "Ristretto" filter** | **proprietary** | **not shipped** (D1) |
| – | `anduril-bluechip` | – | dark | Omarchy, built for one Anduril device | Omarchy MIT | not one of the 23; skip |

## Licensing and trademarks

What was verified, and what it means:

1. **Omarchy is MIT**, "Copyright (c) David Heinemeier Hansson". There's no NOTICE, CLA or trademark file in the repo. Shipping its `colors.toml` values is fine with the MIT notice included.
2. **The upstream schemes** are MIT or CC0, except Ristretto. Hex palettes have thin copyright protection, but the courteous and low-risk thing is to credit each one, and include its MIT notice where it has one.
3. **Ristretto is Monokai Pro's palette.** Omarchy's original `ristretto/neovim.lua` used `monokai-pro.nvim` with `filter = "ristretto"`, and the hexes match. Monokai Pro's license (monokai.pro/license) forbids redistribution and derivatives without written consent. **We must not ship it**, under any name, with those values. (D1: dropped.)
4. **A problem that exists today:** the public Shelbi repo already contains `desktop/src/theme/omarchy_themes/ristretto.toml` as a test fixture. That's redistribution, even if it's test-only. **Removed now** (`themes-fixture-cleanup`). The contrast test just drops that case. Reading a user's *own* active Omarchy Ristretto at runtime (Follow Omarchy) is fine: we don't distribute it.
5. **Wallpapers, previews and art: ship none.** Omarchy moved backgrounds to `omacom/omarchy-themes-backgrounds` under a blanket MIT LICENSE with no per-image credits. At least one set (Starship's SpaceX photos) is explicitly *not* covered by MIT. We use colors only, and Settings previews are drawn from the palette, never Omarchy's `preview.png`.
6. **Names and trademarks:**
   - "Omarchy" is reportedly a trademark of the Omacom Foundation. Use it only to credit and to describe the Follow Omarchy option ("Follow Omarchy", "palettes adapted from Omarchy"). Never use it as a theme or pack name, and never imply endorsement.
   - "Lumon" is the fictional company from Apple TV+'s *Severance*. Name kept by John's decision (D2).
   - "Vantablack" is Surrey NanoSystems' trademark. "Starship" collides with SpaceX and the starship.rs prompt. John chose to keep Omarchy's names (D2/D3).
   - Catppuccin, Nord, Rosé Pine, Kanagawa, Tokyo Night and the rest publish no trademark policy we could find. Use their names as the descriptive names of the palettes, with credit. That's normal practice across editors.
   - The built-in theme is **Roadster** (decided by John). It avoids Shelby American's marks ("Cobra", "Shelby", "427 Cobra", "Daytona Coupe").
7. **Attribution file:** add `THIRD_PARTY_NOTICES.md` at the repo root, shipped in both app bundles and in the Homebrew and Linux packages, and linked from the desktop's Acknowledgements window and the TUI's About. It contains:
   - Omarchy's full MIT text.
   - A line per scheme (name, author, URL, license), plus each MIT upstream's notice.
   - "Adapted from" wording.

   The desktop's Acknowledgements already lists bundled software, so the themes join it. Each theme file in the repo also carries a header comment with its source commit and license.

## Design

### Settings and config

Each client gets its own theme (D7). In `~/.shelbi/config.yaml`:

```yaml
tui:
  theme: omarchy       # roadster | omarchy | <theme id>
  appearance: auto     # auto | light | dark  (only used by roadster)
desktop:
  theme: omarchy
  appearance: auto
```

- **Default, per client:** `omarchy` on a machine where Omarchy's active `colors.toml` exists, else `roadster` (D6). A config without the key takes the default, so moving a config between machines does the right thing.
- `roadster`: Shelbi's palette in `appearance`'s mode. `auto` follows the system (the desktop's window appearance; in the TUI, dark, as today).
- `<theme id>`: that palette, in the theme's own mode. `appearance` doesn't apply (Settings greys it out).
- `omarchy`: follow Omarchy's active theme, live. It can't be chosen where Omarchy isn't present. A config that names it off Omarchy falls back to Roadster with a note in Settings. If the active Omarchy theme has no `colors.toml`, or it's Ristretto (we don't ship that one, but reading the user's own file at runtime is fine), it simply paints from the file as today.
- Contrast and window opacity still apply on top of any theme. Contrast is shared; opacity is the desktop's.
- Each client's Settings edits only its own `theme` / `appearance`.

**Migration:** a `config_upgrade` sniffer rewrites the old top-level `theme:` into **both** clients' keys on load, so existing installs keep exactly what they see today:

| Old | New (`tui.` and `desktop.`) |
|---|---|
| `theme: dark` | `theme: roadster`, `appearance: dark` |
| `theme: light` | `theme: roadster`, `appearance: light` |
| `theme: auto`, on Omarchy | `theme: omarchy` |
| `theme: auto`, elsewhere | `theme: roadster`, `appearance: auto` |

An unknown theme id (`ristretto` from an old hand-edit, or a typo) falls back to the default, with a one-line notice in Settings and `shelbi config lint`. Never an error.

### One shared theme engine

Today the mapping from an Omarchy palette to Shelbi's roles lives in the desktop crate. Move the client-neutral parts into `shelbi_app::theme`:

- **The catalog:** the 22 theme files embedded with `include_str!`, each with id, display name, mode and credit. This is the single list both clients and `shelbi config lint` read.
- **The `colors.toml` parser and the role mapping** (`derive`): background shades, foreground shades, accent, selection, muted, and meaning hues (red for danger, green for success, and so on) mapped to the shared tokens both clients already use. The derived hover and pressed fills, borders and tints stay derived, by the rules in `desktop/docs/theme.md`.
- **The contrast pass** (`meet_contrast`), so a theme reads equally well in both clients.
- **The terminal's 16 colors**, using Omarchy's mapping (color0 = background, color1 = red, … color8 = muted, color15 = bright_foreground).

The desktop keeps its gpui-specific parts (glass, window opacity, motion), and reads the shared result.

### Desktop

- Any theme on any OS, macOS included. The Follow Omarchy behaviour stays as it is, renamed from `auto` to `omarchy`.
- **Settings ▸ General ▸ Theme** becomes a gallery: a card per theme with a small palette-drawn preview (background, a text line, the accent, a chip, a few ANSI hues), its name and Light/Dark. Roadster comes first, with the Light / Dark / Auto segmented control. Follow Omarchy is second, shown only on Omarchy. Hovering or arrowing to a card previews it live, and clicking it applies it. There's also a palette command, "Change Theme…".
- Embedded terminals take the theme's 16 colors, as on Omarchy today.

### TUI

- **Settings ▸ General ▸ Theme**: a list in place of the segmented control. Each row has a strip of five swatch blocks, then the name and mode. Arrow keys preview live and Enter keeps the choice. Roadster's row keeps Light / Dark / Auto. The palette gets "Change Theme…".
- **Painting:** with a theme other than Roadster, every token is exact RGB from the shared engine. That ignores the terminal's own palette, which is the point: the page looks like the theme. On a terminal without truecolor, use the existing nearest-xterm-256 fallback, and run the contrast pass on the *quantized* colors so a 256-color terminal still meets contrast. Roadster Dark keeps today's behaviour, painting through the terminal's palette slots.
- **Panes the TUI draws itself** (agent session panes, the Changelog's images) use the theme's background and 16 colors where the TUI controls them. The outer terminal's own colors outside Shelbi's frame are untouched.
- **Follow Omarchy** works in the TUI too, with the same file and polling.

### Testing

- For every theme × both clients × (truecolor, 256-color for the TUI): the contrast checks pass, and a golden snapshot of the derived tokens is kept so a mapping change is a visible diff.
- Config migration tests for each row of the migration table, plus unknown-id fallback.
- Visual checks on the desktop (`--visual-figma` / `--visual-views`): a few representative themes (Roadster Dark and Light, Tokyo Night, Catppuccin Latte, Rosé Pine Dawn, Matte Black) across the main views. The renders double as changelog screenshots.
- A license guard test: every catalog entry has a credit and a license, no theme file contains Ristretto's values, and no image file sits under the themes directory.

## Build order (once approved)

One umbrella feature with these subtasks, in order:

1. **`themes-fixture-cleanup`** (can go first, today): remove `ristretto.toml` from the repo's test fixtures, add `THIRD_PARTY_NOTICES.md` with the Omarchy MIT text and per-scheme credits, and link it from the desktop's Acknowledgements.
2. **`themes-shared-engine`**: move the parser, role mapping, contrast pass and terminal colors into `shelbi_app::theme`, with the catalog (ids, names, modes, credits). The desktop's Follow Omarchy keeps working, unchanged in behaviour.
3. **`themes-config`**: per-client `tui.` / `desktop.` `theme` / `appearance` keys, the Omarchy-aware default, the migration sniffer, unknown-id fallback, and `config lint`.
4. **`themes-desktop`**: any theme on any OS, the Settings gallery with live preview, "Change Theme…", and terminal colors.
5. **`themes-tui`**: RGB painting from the engine, the 256-color contrast pass, the Settings list with swatches and live preview, Follow Omarchy, and session pane colors.
6. **`themes-docs`**: the site's settings docs, `desktop/docs/theme.md` and `parity.md`, plus a changelog entry with screenshots.

Steps 4 and 5 can run in parallel once 2 and 3 land.

## Decisions for John

Decided by John on 2026-12-09:

- **D1. Ristretto: dropped. Ship 22 themes.** No replacement palette.
- **D2/D3. Keep Omarchy's names**, Lumon, Vantablack and Starship included. No renames. John accepted the trademark-collision risk noted under Licensing item 6.
- **D4.** The TUI's Roadster Dark keeps following the terminal's own palette (today's behaviour).
- **D5.** ~~Left out: each theme is one mode. No light/dark pairing.~~ Revised 2026-12-09: each client picks one theme per mode. Settings shows the mode switcher (Auto / Light / Dark) on top, then a "Light mode theme" section listing the light themes and a "Dark mode theme" section listing the dark ones. The mode switcher picks which of the two is painted, so switching modes is visible. Config: `light_theme:` and `dark_theme:` beside `appearance:` in each client's block; a legacy `theme:` fills the slot for its own mode.
- **D6 (new). On Omarchy, follow Omarchy by default.** On a machine where Omarchy's active `colors.toml` exists, the default theme is `omarchy`. Elsewhere the default is `roadster`.
- **D7 (new). Separate settings for the TUI and the desktop app.** Each client has its own theme and appearance, so the TUI can run, say, Tokyo Night while the desktop app follows Omarchy. See "Settings and config".
- **Done first, before approval of the rest:** `themes-fixture-cleanup` (remove the Ristretto fixture, add `THIRD_PARTY_NOTICES.md`).

## Sources

- Omarchy: https://github.com/omacom/omarchy (LICENSE; `themes/*/colors.toml`; `manual/39-themes.md`; `bin/omarchy-theme-color`). Default branch `quattro` @ `e828d50c`, v4.6.0.
- Backgrounds repo: https://github.com/omacom/omarchy-themes-backgrounds. Starship commit `d38b70c3c2` states that the SpaceX photos aren't MIT.
- Monokai Pro license: https://monokai.pro/license
- Upstreams, each repo's LICENSE: catppuccin/catppuccin, tokyo-night/tokyo-night-vscode-theme, sainnhe/gruvbox-material, morhetz/gruvbox (README: MIT/X11), sainnhe/everforest, rebelot/kanagawa.nvim, nordtheme/nord, rose-pine/rose-pine-theme, kepano/flexoki, tahayvr/matteblack.nvim, xero/miasma.nvim (CC0), OldJobobo/retro-82.nvim (CC0), HANCORE-linux/omarchy-lasthorizon-theme, HANCORE-linux/omarchy-solitude-theme, erikrjohansson/omarchy-starship-to-orbit-theme, craftzdog/solarized-osaka (Apache-2.0).
- Not checked: formal trademark registrations for Lumon, Vantablack or Starship, which are inferred from public knowledge. This is not legal advice. If Shelbi is ever sold commercially, have a lawyer glance at the NOTICE file and the renames.
