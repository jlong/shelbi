# settings-project-rename: Settings ▸ Properties becomes Project

## What landed

The project's own Settings page (first in the project section, ⌃4) is named
**Project** instead of Properties, and its desktop nav row draws the folder
(`icons::FOLDER`) instead of the sliders (`adjustments-horizontal`, now
unused and removed from the vendored set).

```
│ My project                │   My project
│ 📁 Project             ⌃4 │   Project
│ 💬 Orchestrator        ⌃5 │   Name, repository and defaults for this project.
│ …                         │
│ 📁 Workspaces             │   Details / Polling sections
```

- One label (`SettingsPage::label`) and one title
  (`shelbi_app::settings::properties::TITLE`) feed both clients, so the TUI's
  nav row and page title read Project too. The TUI keeps its 📋 glyph.
- Internal names stay: `SettingsPage::Properties`, `PropertiesPage`,
  `PropertiesForm`, `shelbi_state::project_properties`, the `properties-*`
  and `settings-*-properties` debug selectors, and the config keys.
- The visual-check fixtures are `settings-project` and
  `state-project-errors` (were `settings-properties` and
  `state-properties-errors`); `SHELBI_VISUAL_ONLY=settings-project` renders
  them with the Orchestrator page's.
- The page's first section is headed Details (was Project, which repeated
  the page title), and the desktop page has a description under its title
  like the other Settings pages (`properties::DESCRIPTION`). The TUI page
  has no sections and keeps its file-path subtitle.

## Open

- Workspaces' nav row draws the same folder, so the two rows share an icon.
  `every_page_has_its_own_selector_and_icon_but_project_shares_the_folder`
  allows exactly that pair until Workspaces gets an icon of its own.
