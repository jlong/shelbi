# Desktop Settings redesign

## Summary

Settings grew one page at a time, and it shows. Each page picked its own
title size, gaps, helper style, table geometry, delete confirmation and
save feedback, so moving between pages feels like moving between apps.
Copy explains implementation ("as recorded when it was set up", "(v2)",
"review.diff_command") where it should say what the setting does for you.

This plan resets Settings on one scaffold, one row pattern, one control set
and one table component. The goal is the calm, roomy feel of Linear, Framer,
Raycast and ChatGPT settings. **Every setting keeps its field, its file and
its behavior.** Only presentation changes: layout, grouping, order within a
page, copy and control types. The shared `shelbi_app::settings` model
(pages, sections, nav, shortcuts) stays as it is, so the TUI is unaffected
apart from copy strings it shares (see
[Shared model and TUI impact](#shared-model-and-tui-impact)).

What changes, in one breath:

- **One page scaffold.** A centered 800pt column, a 24pt title with an
  optional one-line description, sections with 40pt between them, and a
  save indicator in the header instead of a "Saved to …" line at the
  bottom.
- **Grouped cards with inline rows.** The label and description sit on the
  left and the control on the right, like Linear and macOS System Settings.
  A row stacks (control below the text) only when its control needs more
  than 320pt.
- **One boolean control (the switch), one picker (the Select) and one
  option list (radio cards).** Today's checkboxes, horizontal radios,
  textbox-plus-button pickers and three dropdown styles collapse into these.
- **A real table component**: sortable headers, hover rows, actions revealed
  on hover, typed cells (pills, dots, middle-truncated paths, right-aligned
  numbers), keyboard navigation and empty and loading states. It is used by
  every table in Settings (twelve of them).
- **A rewrite of every label and description.** The before and after for
  each is in [Per-page redesign](#per-page-redesign). Many descriptions
  are cut outright; most of the rest get shorter.

## Decisions for John

Each has a recommendation. None blocks the shared primitives (chunks 1-4),
so implementation can start while these are open.

1. **Keep the Global / project split and today's page order.** Recommended:
   keep both. The split is real (machine scope vs project scope), the order
   was set deliberately in earlier tasks (`settings-orchestrator-first`,
   `settings-properties-page`), and changing `SECTIONS` moves the TUI's
   digit keys and the ⌃N shortcuts. The
   alternative order is listed under
   [Navigation](#navigation) with its TUI cost.
2. **Confirm before deleting a workflow.** Today the Workflows page and the
   workflow editor delete with no confirmation. The shared model already has
   `workflows::confirmation()`; the desktop never calls it. Recommended:
   adopt it, matching Agents and Workspaces. This is the only place the plan
   adds a step to an existing action.
3. **Drop "(v1)" and "(v2)" from the Orchestrator's event delivery options.**
   Recommended: drop them in the UI ("Heartbeat", "Awareness"). The config
   values (`heartbeat`, `awareness`) are unchanged.
4. **Add an "Open {file}" item to each page header's ⋯ menu** (config.yaml,
   keys.yaml, the project YAML, statuses.yaml). These are new menu entries
   over files the pages already write; they replace the "Saved to {path}"
   lines as the way to find the file. Recommended: yes.
5. **Settings ▸ Issues gets a "Guided setup…" button** that opens the
   existing Connect to Issue Tracker window, which today is reachable only
   from the board's ⋮, File ▸ and the palette. Recommended: yes.

Not decided here, because each changes behavior: removing a machine (no UI
exists today), a confirm step before **Reset all** keybindings (today it
runs at once). Both are listed under [Out of scope](#out-of-scope).
**Status (2026-11-29, orchestrator under Zen):** building with every recommendation above: keep the split and order (1), confirm workflow deletes (2), drop (v1)/(v2) (3), add Open {file} to the ⋯ menu (4), add Guided setup… to Issues (5). John can override any of these. Umbrella issue: `settings-redesign`, one subtask per chunk in the Implementation breakdown.

## Audit

### How the screenshots were made

`shelbi docs` has no attachments, so the captures live in
`~/.shelbi/projects/shelbi/scratch/settings-redesign/` (1440 × 1024, 1x,
Dark and Light). They come from the app's own offscreen renderer
(`--visual-figma`, `SHELBI_VISUAL_ONLY=settings`) at `main`'s
`cd25039d`, over the fixture project "My project". Orchestrator, Issues
and Documentation had no frames, so they were rendered from a scratch copy
of the tree with three extra frames added. Nothing was changed in the
repo. To regenerate: `cd desktop && SHELBI_VISUAL_ONLY=settings cargo run
--features visual-check -- --visual-figma <dir>`.

Every frame exists as `-dark.png` and `-light.png`:

| Page | Frames |
|---|---|
| General | `settings-general` |
| Keybindings | `settings-keybindings`, `state-keybindings-{capture,conflict,search,picker,customized,add}` |
| Terminal | `settings-terminal` |
| Properties | `settings-properties`, `state-properties-advanced` |
| Orchestrator | `settings-orchestrator` |
| Issues | `settings-issues` (local board), `settings-tracker-linear`, `settings-tracker-no-key`, `settings-tracker-refused` |
| Documentation | `settings-docs` (also the hub-unreachable error state: the sandbox has no hub) |
| Agents | `settings-agents`, `state-agents-{menu,confirm,shared-editor}` |
| Agent editor | `settings-agent-details`, `state-agent-details-{focused,menu,model,add-skill,leave,user,delete}` |
| Workspaces | `settings-workspaces`, `state-workspaces-{menu,remove,unreachable,new-picker}`, `settings-workspaces-{new,edit}` |
| Machine form | `settings-machine-{add,configure}`, `state-machine-{add-empty,checking,check-failed,needs-cli,installing,install-failed,needs-attention,configure-local}` |
| Workflows | `settings-workflows`, `settings-statuses-managed` |
| Workflow editor | `settings-workflow-form`, `state-workflow-form-{edited,leave-prompt,bottom}` |
| Workflow builder | `settings-workflow-builder{,-status,-drawing,-new,-added}`, `state-workflow-builder-{fit,zoomed,handle-hot,action-drag,action-focused,back,big}` |
| Controls | `components/` (buttons, button sizes, textbox, checkbox, checkbox list, segmented control, labeled control, picker) |

The font picker and tool select menus have no frames of their own; the
audit of them is from the code. The narrow-window (940pt) layout is
covered by `desktop/docs/status/narrow-window.md`.

### What's wrong across every page

1. **No shared scaffold.** General and Terminal have no title at all.
   Keybindings' title is `BaseMedium` (14). Properties, Orchestrator,
   Issues, Docs, Agents, Workspaces and Workflows use an 18pt semibold
   literal that matches no Figma style, defined separately in six files.
   Page gaps are 16 (Orchestrator, Keybindings), 24 (most) or 32 (Agents,
   Workflows).
2. **No content width.** Pages run from the main area's left edge with
   32pt padding and no max width; controls cap at 400 and helpers at 640,
   so on a 1440 window two-thirds of the page is an empty right margin while
   the left edge is crowded.
3. **Labels and helpers fight.** Labels are regular-weight `Base`
   (14/18) and helpers `XSmall` (12/16) wrapping at 640, which turns most
   helpers into two- or three-line paragraphs of fine print. Some pages use
   `Small` (13) helpers instead, and `form_hint` and `muted` are mixed for
   the same job.
4. **Four save models, four kinds of feedback.** General, Terminal,
   Properties, Orchestrator and Docs print "Saved to {path}" at the bottom
   of the page, often below the fold. Keybindings, Agents and Workflows say
   nothing. Issues has Save and Cancel buttons. Docs has them only before
   setup.
5. **Every table is hand-rolled.** Two kits plus ad hoc lists. Radius 6
   or 12, heading padding 8 or 12 (headings don't line up with cells on
   Workflows), actions column 90 or 188 wide. No sorting, no row hover, no
   keyboard navigation in any table. Machines is a list with no headings.
   Only Workspaces has loading, empty and error copy.
6. **Three ways to confirm a delete, and one with none.** Agents confirms
   inline under the row, Workspaces in a modal, the agent editor in an
   overlay, and the Workflows page and workflow editor delete at once.
7. **Booleans are checkboxes** (Notifications, Auto-sync, agent rules)
   while the Connect flow uses switch cards for the same agent rules, and
   `controls::switch` sits unused by Settings.
8. **Three pickers.** `ToolSelect` (Editor, Diff tool), `FontPicker`
   (a textbox plus "Choose font"), and button-plus-chevron dropdowns
   (Default workflow, the Linear selects, the keybindings context, the
   agent editor). Each looks and keys differently.
9. **Radios go every which way.** Vertical with descriptions on
   Orchestrator and Docs, horizontal with labels only on Issues.
10. **Copy explains the implementation.** "(v1)", "(v2)",
    "review.diff_command", "decoration:blur:size", "as recorded when it was
    set up", "the hub checks out", "reconcile interval". Many helpers
    restate their label ("How often the orchestrator checks each
    workspace" under "Workspace poll interval").
11. **Inconsistent button sizes and disabled styles.** Small vs Base for
    the same role on neighboring pages; disabled as 40% hand-rolled
    opacity, `disabled_button`, or hidden.
12. **Black wells and filled controls everywhere.** In Dark every text
    field and preview is the `textbox` near-black (`#020303`), and every
    dropdown a filled button. The workflow Form shows 30 such slabs in one
    screen; the Statuses table makes every status name an always-open text
    field. Nothing reads as content; everything reads as a control.
13. **Row actions always on.** Every Agents, Workspaces and Workflows row
    carries two filled icon buttons at rest, a column of 12 to 18 buttons
    that competes with the names.
14. **Numbers aligned left** (Workflows' Statuses and Transitions, Agents'
    Skills, Workspaces' Slot), so counts don't line up by digit.
15. **Pages hide while loading** (Issues, Docs) or show a bare table head
    (Agents, Workflows), with no word about why.

### Page by page

| Page | Spacing and type | Controls | Copy | Tables | Save and validation |
|---|---|---|---|---|---|
| **General** | No title; a flat stack of 9 rows 24 apart; helpers at 640 run to 3 lines (Contrast, CLI, Editor). | Checkboxes for Notifications; the CLI is a half-opacity "disabled" textbox that isn't disabled (Browse works); App icon tiles hide their names in tooltips. | Contrast's helper is 30 words; Editor and Diff tool explain panes vs windows; the CLI helper lists the search path. | n/a | "Saved to ~/.shelbi/config.yaml" at the bottom, out of view on a short window. |
| **Keybindings** | Title is `BaseMedium`; list is 640 + 58 because hover actions hang past the row; rule `divider_strong` (loud). App rows use a different gap (8 vs 16) and rule color. | Three button sizes in one header (Small "Open keys.yaml", Base context picker, Base "Reset all"); "or" text between keycaps. | Good context hints; reserved-chord warnings lead with `mode.action` IDs. | Hand-built; no headings; not sortable. | Writes on capture; no success feedback; errors as bare red lines under the header. |
| **Terminal** | No title. A fixed 400 control column beside a 694-tall preview, so helpers wrap at 400 (Option key's three helper lines). "ANSI colors" and "Preview" are `BaseMedium` while other labels are `Base`. | Option key's four long segments don't fit a segmented control's purpose. The font picker is a textbox + button. | Option key needs three paragraphs. ANSI helper uses `muted`, others `form_hint`. | ANSI colors is a hand-built grid with "Color" 80 wide. | Saves on change; ANSI Reset is `disabled_button` while the CLI Reset is hidden. |
| **Properties** | 18pt literal title; Advanced disclosure indented 26. | Number fields 96 with "seconds" outside the field. | The subtitle prints the YAML path; Repository's helper restates the label; "GitHub reconcile interval" is jargon. | n/a | Saves per field; validation is good; save line at the bottom. Dead `issue_tracker()` code. |
| **Orchestrator** | Gap 16 (others 24); no subtitle; title is a string literal. | Radio rows with `BaseSemibold` labels (others Base/BaseMedium). | "Simple heartbeat system (v1)", "Awareness system (v2)". | n/a | Saves on pick; Restart status line and save line both at the bottom. |
| **Issues** | No visible section header (only an aria label); internal gap 16; `max_w(640)` hard-coded. | Horizontal radios with no descriptions; checkboxes for rules; Linear labels `BaseMedium` vs `Base` elsewhere; "Team *". | The subtitle explains a constraint the UI already enforces; rule help reads "You must move them out of the backlog status…". | n/a | Explicit Save/Connect/Cancel footer (right for an operation); body hidden while loading; no way to open the Connect window from here. |
| **Documentation** | Status sits last though it's the most-read thing on the page; checkbox help indented 26 (Issues 30). | Checkbox for Auto-sync. | "that the hub checks out beside the repo"; the branch helper restates its label. | n/a | Saves on change once set up, draft before; controls hidden while loading. |
| **Agents** | Gap 32; a divider between sections; table radius overridden to 12. | ⋮ has no tooltip; reset/delete confirm inline under the row. | Header helper starts "Configure…"; the footnote's second sentence describes the editor. | Columns fixed widths; "Not assigned" for empty; no hover, no sort; headings only while loading. | Saves on change; no feedback. |
| **Agent editor** | Spans the full window width; labels `Base` `foreground` gap 8 (workflow editor: `text_loud` gap 6). | Four stacked pickers in a 456 column. | Footnotes repeat each other ("Changes apply to new agent sessions. Existing sessions keep…"). | Skills is a bordered list, not a table. | Draft with Save / Discard and a leave prompt (good). |
| **Workspaces** | Its own `heading()` (button centered beside the title, gap 8) unlike every other page. | Tags as plain text; "Configure" buttons on machines vs pencils on workspaces. | The header helper is vague ("their own place to work"); the machines helper restates the title while the useful line is a footnote. | Two tables, two styles: workspaces has headings, machines is a headless list with 88-tall rows. Machine status badges have no tone ("Reachable" and "Local" are the same gray). Worktree paths print in full. The only page with loading, empty and failure copy. | Dialogs. The workspace dialog has no shadow; the machine dialog has one; labels `form_text` vs `foreground`. |
| **Workflows** | Table radius 6 and heading padding 8 (rows 12), so headings sit 4pt left of their cells; actions column 188. | Category picker is the Secondary button style. | The Statuses helper repeats the page description; the rename note is a footnote under the table. | No wrapping (fixed row); Statuses' ID column mono (good, the only mono). | Delete with no confirm. |
| **Workflow editor / Builder** | Form tables' headings `XSmall` (helper tables `SmallMedium`); Builder buttons Base, Form buttons Small. | A second kit of pickers, buttons and menus duplicating `workflows.rs`'s. | Mostly good; some footnotes restate section titles. | Fixed-width tables. | Draft with Save / Discard (good); Delete with no confirm. |
| **Font picker / tool select** | Different popover shapes and row heights. | Font picker opens from a separate button; ToolSelect from the field. | "Choose font" duplicates the click target. | n/a | Both save on pick (good). |

## The Settings design system

Concrete enough that several workers can build pages in parallel and land
on the same pixels. Every value is in points. New Rust names are
suggestions; keep them if nothing better turns up.

### Principles

1. **One look per kind of thing.** A boolean is always a switch; a choice
   from a list is always a Select; a table is always the table component.
2. **Whitespace does the grouping.** Sections are separated by space and a
   heading, not by rules. Rules appear only between rows inside a card.
3. **The label says what; the description says why or when.** A
   description that restates the label is cut.
4. **Quiet until touched.** Row actions, sort arrows and reset buttons
   appear on hover or focus. Nothing on a page competes with the values.
5. **Changes save themselves.** Only operations (connect a tracker, set up
   docs, an editor's draft, a dialog) have a Save button.

### Page scaffold

```
 main area (Settings column on the left is unchanged)
 ┌────────────────────────────────────────────────────────────────────────┐
 │                         ↑ 40                                           │
 │        ┌──────────────── content column, max 800 ───────────────┐      │
 │        │ My project                                 ✓ Saved  ⋯  │ ← eyebrow + header actions
 │        │ Agents                                    [+ New agent]│ ← title (Title 24/32 600)
 │        │ Roles, instructions and skills for this project.       │ ← description (Base, muted)
 │        │                         ↕ 32                           │
 │        │ Section title                           [action]       │ ← BaseSemibold, loud
 │        │ Optional section description.                          │ ← Small, muted
 │        │                         ↕ 12                           │
 │        │ ┌────────────────────────────────────────────────────┐ │
 │        │ │ card / table                                       │ │
 │        │ └────────────────────────────────────────────────────┘ │
 │        │ Optional footnote. (8 above)                           │ ← Small, muted
 │        │                         ↕ 40                           │
 │        │ Next section …                                         │
 │        └────────────────────────────────────────────────────────┘      │
 │                         ↓ 80                                           │
 └────────────────────────────────────────────────────────────────────────┘
```

| Token | Value | Notes |
|---|---|---|
| `PAGE_MAX_W` | 800 | Every page, forms and tables alike. Centered in the main area. |
| `PAGE_PAD_X` | 40 min | When the main area is narrower than 880, the column shrinks and keeps 40 on each side. At 940pt windows (`narrow-window`) the column is 940 − 280 sidebar − 80 = 580. |
| `PAGE_PAD_TOP` | 40 | |
| `PAGE_PAD_BOTTOM` | 80 | So the last card never sits on the window edge. |
| Eyebrow | `Small`, `muted`, 18 tall | "Global" on Global pages, the project's name on project pages. It replaces any sentence about scope. |
| Title | `Type::Title` (24/32, 600), `text_loud` | Replaces today's three title styles (18 semibold literals in 6 files, `BaseMedium` on Keybindings, none on General and Terminal). |
| Eyebrow → title | 2 | |
| Title → description | 4 | |
| Description | `Base` (14/18), `muted`, one line, max 560 wide | Optional. Only when it says something the title can't. |
| Header → first section | 32 | |
| Header actions | Right, top-aligned with the title's line box | Primary page action (Small `Secondary` with icon, such as "New agent"), then the save indicator, then the ⋯ menu (24pt icon button). |
| Section title | `BaseSemibold`, `text_loud` | |
| Section title → description | 2 | |
| Section description | `Small`, `muted`, max 2 lines | Optional. |
| Section head → content | 12 | |
| Section action | Right of the section title, Small button | Such as "New status", "Reset colors". |
| Content → footnote | 8 | |
| Footnote | `Small`, `muted` | At most one per section. Links in `link`. |
| Section → section | 40 | |
| Scroll | The whole page scrolls; the header does not stick | Pages are short enough. Exceptions: Keybindings' search row sticks (below). |

**No sticky footer**, except the Issues page's form bar (see
[Saving](#saving-and-feedback)). Editors (agent, workflow) keep their 52pt
titlebar.
**Resolved 2026-11-29 (q-001, c01):** the wireframes win over the Header actions row above. The save indicator and ⋯ menu sit right on the eyebrow line. The page's primary action sits right on the title line, centered on its line box.

### Sections: cards versus flat

- **Card (`group`)**: the default for setting rows. 1px `divider` border,
  10 corner radius, **no fill** in either theme, rows inside separated by a
  1px `divider` rule inset 16 from both edges. No fill means it works over
  the window's glass without a tint pass (`glass.rs` needs no new role) and
  reads as a lighter, airier surface than a filled box. Linear's settings
  use the same treatment.
- **Table**: the same frame as a card (see [Table component](#table-component)).
- **Flat**: no frame, for content that is its own surface: the terminal
  preview, the app icon tiles, the shared instructions preview, and an empty
  state. Never use a flat list of rows with dividers outside a card.

### Setting rows

Two patterns, one rule for choosing between them.

**Inline row** (default):

```
 ┌───────────────────────────────────────────────────────────────────────┐
 │  Label                                              [ control      ▾] │  ← min height 56
 │  Description, at most two lines.                                      │
 └───────────────────────────────────────────────────────────────────────┘
   ↑ 16                                                               16 ↑
```

| Part | Value |
|---|---|
| Padding | 12 top and bottom, 16 left and right |
| Min height | 56 (a 32pt control plus 12 + 12) |
| Text column | Grows. Max 440 wide, so descriptions wrap before they reach the control. |
| Label | `BaseMedium` (14/18, 500), `text_loud` |
| Label → description | 2 |
| Description | `Small` (13/18), `muted`, max 2 lines |
| Text ↔ control gap | 24 min |
| Control | Right-aligned, vertically centered on the row. Widths below. |
| Disabled row | The control at 40% (as `disabled_button`); the label and description stay at full strength, and the description says why. |
| Error | Below the description, `Small`, `error`, with a 16pt `EXCLAMATION_TRIANGLE` (`error`). The control takes its error edge. The row grows; nothing shifts sideways. |

**Stacked row**: the label and description on top, the control full width
below, 12 apart. Same padding, label and description styles.

**When to stack:** stack only when the control needs more than 320pt (a
textarea, a slider with marks, the app icon tiles, a long path with buttons,
an option list whose options carry descriptions). Everything else is inline.
Within one card, prefer all-inline or all-stacked. Mixing is allowed when a
card's last row is the one that stacks.

**Control widths in an inline row:**

| Control | Width |
|---|---|
| Switch | 32 × 18 (hit area the whole row) |
| Select | 220 (min 160, max 280; Linear filter selects 200 in a three-across stack) |
| Segmented | hugs its items, max 320 |
| Text field | 280 |
| Path field | 320 (the field grows; the buttons are inside the 320) |
| Number field | 96, unit inside the field on the right |
| Stepper | 96 field + two 32 icon buttons, 4 apart |
| Slider | 200 track + 48 value readout (right-aligned `Small`, `form_text`), 12 apart |
| Button | hugs its label |

### Control set

Sizes: **every control in a settings row or dialog is 32 tall** (Base),
matching the Textbox component. Section actions and table toolbar buttons
are 28 (Small). Row actions in tables are 24 (X-Small icon buttons).

Shared states for every control (from `docs/theme.md`, unchanged):
hover fades the fill in over ~200ms; focus is the 1px `focus_ring` plus the
4px `focus_glow` drawn as bands outside the control; disabled is the
whole control at 40%, inert; error is the `error` edge plus the row's error
line. Tab order follows reading order, rows top to bottom.

| Control | Spec | Replaces |
|---|---|---|
| **Switch** | `controls::switch`, 32 × 18, the knob 14. Off: `background` track, `text_on_color` knob. On: `check_fill` track. Hover: `background_hover` track (off). Focus: ring around the track. Clicking anywhere on the row toggles it. Space toggles. | The Notifications checkboxes, Docs' Auto-sync checkbox, the Issues agent-rule checkboxes (the Connect flow already uses switch cards). |
| **Select** | One component for every pick-from-a-list. Trigger: 32 tall, the Default button fill (`background`, hover `background_hover`, 6 radius, no border, as today's dropdowns), the value in `Base` `form_text` with an optional 16pt leading icon, the `CHEVRON_UP_DOWN` 16pt in `icon` at the right. Open: the trigger takes the focus ring; a popover (`raised`, 8 radius, 1px `ring`, menu shadow) opens 4 below, at least the trigger's width, max 420 tall, scrolling. Optional search row on top when the list can pass 12 items. Rows 28 tall, `Small`, a check in `accent` on the current one, group headings `XSmallMedium` `muted`. Keys: ↑↓, Return, Esc, type-to-select. A pending pick shows a 12pt spinner in place of the chevron. | `ToolSelect` (Editor, Diff tool), `FontPicker`'s textbox + "Choose font", the Default workflow button, the Linear Team / Project / Label / Assignee dropdowns, the Keybindings context picker, the agent editor's four pickers, the workspace dialog's Machine picker, the statuses' Category picker, the workflow editor's pickers. |
| **Segmented** | Unchanged component (`segmented_track`, `segment`, the sliding chip). Use for 2 to 4 short options (one or two words each) where seeing all of them matters. | Same use today for Theme and Scrollbar. Option key moves to a Select (its labels are too long to read as segments). |
| **Option list** | Radio cards, stacked: each option a 1px `divider` box (10 radius, 12 × 16 padding) with a 16pt radio, the label `BaseMedium` and a `Small` `muted` description; 8 apart. Selected: border `accent` at 1px, fill `select_fill` at rest opacity. Hover: `toolbar` fill. Keys: ↑↓ move and select. With icons (trackers) each card gets a 20pt icon before the label. | The Orchestrator radio, Docs' Source radio, the Issues tracker radios (today horizontal, labels only). |
| **Text field** | The Textbox component, 32 tall, with the **field** treatment (below) instead of the `textbox` well. Commit on Return or blur (unchanged). `Base` `form_text`; **monospace** (`Small` in the terminal face, 13pt) only for values that are code: branch names, `owner/repo`, IDs, commands, hex colors, YAML keys. Placeholder `form_hint`. | Same component; the mono rule is new (today only the status ID is mono). |
| **Number field** | A text field 96 wide with the unit inside on the right (`Small`, `muted`: "sec", "pt"). ↑↓ step by 1, ⇧↑↓ by 10. | Properties' interval fields ("seconds" outside the field), the font size field. |
| **Path field** | A read-only or editable text field whose value is **middle-truncated** (`/Users/jlong/…/wt/charlie`), full path as a tooltip, followed inside the same 320 by a Small `Secondary` button ("Choose…"). A reset appears as a 24pt `ARROW_UTURN_LEFT` icon button inside the field's right edge, only while overridden. | Shelbi CLI (opacity 0.5 textbox + Browse + Reset), Project directory in the machine form. |
| **Slider** | Unchanged component; 200 track, value readout to the right. Applies live, saves on release (unchanged). | Contrast, Window transparency, Background blur. |
| **Key-chord recorder** | The keycap: `button_hotkey` shape at 24 tall, min 32 wide, the chord in `XSmallMedium`. Recording: the cap reads "Press keys" in `muted` with the focus ring; Esc cancels. Several chords sit 4 apart with no "or" between them (the caps already read as separate). | Today's Small keycap buttons with "or" between. |
| **Color field** | A 20pt swatch (4 radius, 1px `ring`) inside the left of a 112-wide mono text field holding the hex. Clicking the swatch focuses the field (no color wheel; behavior unchanged). | ANSI rows. |
| **Font** | A Select whose rows draw each family in its own face, with search. The trigger shows the current family in its own face. "Not installed" appears as the Select's error line. | `FontPicker`. |
| **Icon tiles** | Unchanged tiles (64 image in a 12-padded well), plus the name under each tile (`Small`, `form_text`; `text_loud` when picked). | App icon (names only in tooltips today). |
| **Quiet variant** (in table cells) | A Select or text field inside a table row renders with **no fill and no edge at rest**: just its value (and the Select's chevron, at 0 opacity until hover). Row hover shows the control's fill or edge; focus shows the full control with its ring. Linear's inline-editable tables work this way. Applies to Statuses (name, category), the workflow Form's statuses (owner, agent, tags) and transitions (from, to). | Rows of always-on black wells and filled buttons (`settings-workflows`, `settings-workflow-form`). |
| **Buttons** | The existing Button component. Section and header actions: Small `Secondary`, leading icon where one exists. Dialog and form footers: Base, `Ghost` Cancel then `Primary` confirm, destructive actions `Danger` on the far left. A disabled button stays visible at 40% with a tooltip saying why; it is never hidden. | Mixed Small / Base, hidden vs dimmed, three hand-rolled disabled styles. |
| **Destructive actions** | Never a bare button in a row. In a ⋮ menu as the last item, below a rule, in `error`. Always confirmed in a **dialog** (400 wide, Heading-less: `BaseSemibold` title, `Base` body, `Ghost` Cancel and `Danger` confirm, the confirm labelled with the verb: "Delete agent"). The inline row confirm on Agents goes away. | Inline confirm (Agents), modal (Workspaces), overlay (agent editor), none (Workflows). |

### Saving and feedback

The save model doesn't change; its feedback does.

| Kind of setting | Saves | Today's feedback | New feedback |
|---|---|---|---|
| Single values (all of General, Terminal, Properties, Orchestrator, a set-up Docs page, Agents, Workflows and statuses, keybindings) | On change, or on Return / blur for text | "Saving…" / "Saved to {path}" line at the page bottom (General, Terminal, Properties, Orchestrator, Docs); nothing (Agents, Workflows, Keybindings) | The header's **save indicator** on every page: "Saving…" (`muted`, 12pt spinner) while a write is in flight, then "Saved" with a `CHECK_SMALL` in `muted` for 2s, then nothing. |
| A field the model refuses | Not written; the other fields still save | Error under the field (XSmall or Small depending on page) | The row's error line (above). The indicator doesn't say Saved. |
| A failed write | Nothing written | Error text in the bottom line | A **callout** under the page header: `error` icon, "Couldn't save config.yaml.", the error in `Small`, and Retry. It stays until the next successful save. |
| A file that won't read | The page is read-only | Raw error text, in various places | A callout under the header: "Couldn't read {file}." plus the error and Retry; the controls render disabled with today's values blank. |
| An operation (Issues connect/save, Set up docs, Restart orchestrator, Sync now, Test connection, Install CLI) | On its button | Varies | The button shows its busy label and a spinner; the result appears as a callout in that section (success `success` tone, failure `error`), not at the page bottom. |
| Drafts (agent editor, workflow editor, dialogs, Issues form, shared instructions, Other command) | On Save | Save buttons | Unchanged. The Issues form gets a **form bar** pinned to the bottom of the main area while the draft differs from disk: "Unsaved changes" on the left, `Ghost` Cancel and the `Primary` action on the right (Save, Connect or Use local board), `Danger` "Switch anyway" left of them after a refusal. |

The "Saved to {path}" sentence goes away everywhere. The path moves into the
header ⋯ menu ("Open config.yaml", Decision 4), which is the only reason
anyone read it.

**Callout** (new shared element): 1px border in the tone's color at 30%,
fill the tone at the chip-tint opacity (`notice` for warning, the
`danger_fill` rest for error, `success_fill` rest for success), 10 radius,
12 × 16 padding, a 16pt icon, `Small` text in `text_loud` (first sentence)
and `form_text` (detail), an optional Small `Secondary` action on the right.
Used for read and write failures, the Linear-managed statuses banner, the
Reduce Transparency note, the PATH warning, the macOS-reserved keybinding
warnings and the "save dropped these comments" notice.

### Empty, loading and remote states

- **Loading**: a card or table frame with three skeleton rows (`toolbar`
  fill bars, 12 tall, 40% / 25% / 15% of the row), shown only after 150ms
  so fast reads don't flash. Never hide a page's body without saying why
  (Issues and Docs hide theirs today).
- **Empty**: inside the card or table frame, centered, 32 above and below:
  a 20pt icon in `icon`, one `BaseMedium` line saying what's missing, one
  `Small` `muted` line saying how to add it, and the action as a Small
  `Secondary` button. Copy per table is in the page specs.
- **Remote project**: unchanged behavior (the far services). Pages show the
  eyebrow as "{project} · {host}" so it's clear the files are on another
  machine.

### Typography and color tokens

The type ramp in `theme/style.rs` holds up. Settings uses five of its
styles and nothing else:

| Use | Style | Size / line, weight | Color role |
|---|---|---|---|
| Page title | `Title` | 24 / 32, 600 | `text_loud` |
| Section title | `BaseSemibold` | 14 / 18, 600 | `text_loud` |
| Row label, table name cell | `BaseMedium` | 14 / 18, 500 | `text_loud` |
| Page description, body, table cells, control values | `Base` | 14 / 18 | `foreground` (cells), `form_text` (control values), `muted` (page description) |
| Row description, section description, footnote, table secondary line, errors | `Small` | 13 / 18 | `muted`; `error` for errors |
| Table headers, badges, units, keycaps | `XSmallMedium` | 12 / 16, 500 | `muted` |
| Mono values | terminal face (Source Code Pro) at 13 / 18 | | `form_text` |

Where today's tokens **don't hold up**:

1. **`form_hint` vs `muted`.** They resolve to the same value (theme.md:
   "the collection now defines one value each") but pages mix them for the
   same job. Settings uses `muted` for every quiet line. `form_hint` stays
   for placeholders only.
2. **Helpers at `XSmall` (12) under `Base` (14) labels** read as fine print,
   and wrap at 640 into three-line paragraphs. Descriptions move to
   `Small` (13) and a 440 measure, with the copy cut so two lines is the
   ceiling.
3. **`TITLE_SIZE = 18.0` literals** in six files sit between `LargeSemibold`
   (16) and `Heading` (20) with no Figma style behind them. Replaced by
   `Title`.
4. **`divider_strong` under table headings and between keybinding rows** is
   too loud for row rules on a no-fill card. Use `divider` for every rule
   in Settings; `divider_strong` is left for the editors' section breaks.
5. **`input_border` as a table frame** (Workflows, Statuses) is the
   textbox edge, which makes the table read as a giant input. Tables use
   `divider`.
6. **`textbox` (`surface/depth-0`, `#020303` in Dark) as the field
   fill.** In Dark every text field, textarea and preview well is a
   near-black slab cut into the canvas; a page with eight of them (the
   workflow Form, the Statuses table, the agent editor) reads as a grid of
   holes. Settings uses the **field** treatment instead, in both themes:
   the `toolbar` tint as the fill, a 1px `input_border` edge, 6 radius,
   the focus ring unchanged. It's the glass mode's edged style
   (`controls::edged`) made the default, so it needs no new role. Dialogs
   follow Settings. The terminal preview keeps the terminal's own
   background.
7. **Light mode `muted`** (`#444c65` at 50%) is 4.6:1 on white, just over
   AA. Fine for descriptions; don't use it for anything smaller than 12.
   Table headers use `XSmallMedium` at 500 weight to compensate.

New roles: **none**. The card, table, callout and switch draw from
existing roles (`divider`, `toolbar`, `selection`, `notice`,
`danger_fill`, `success_fill`, `check_fill`). Both themes come for free,
and so do Omarchy palettes and the contrast pass. A worker adding a role is
a sign the spec was missed.

Spacing uses the Figma scale (2, 4, 6, 8, 12, 16) plus 24, 32, 40 and 80
for layout. Nothing else.

### Copy rules

1. **Sentence case** for every label, title, button and menu item ("New
   agent", not "New Agent"). Proper nouns keep their case: Shelbi, GitHub,
   Linear, Claude Code, Zen.
2. **"Shelbi" capitalized** in prose; `shelbi` only as the binary, in code
   formatting.
3. **No em dashes.** Use a period, a colon or a comma. No en dashes in
   prose either.
4. **A label is a noun phrase or a short verb phrase**, never a sentence.
   No colon at the end.
5. **A description earns its place** only if it says one of: what the
   setting affects that the label doesn't ("Used by View Diff"), when it
   takes effect ("Takes effect on next launch"), a consequence the user
   would otherwise discover the hard way ("Renaming keeps its ID"), or why
   the control is disabled. It never restates the label, never explains the
   UI ("Click a shortcut to change it" is the one exception, because the
   affordance is invisible), and never names an implementation (YAML keys,
   file names, version numbers, "v2") unless the user has to type it
   somewhere.
6. **Two lines at most** at 440pt. If it needs more, it belongs in the docs
   and the description gets a "Learn more" link.
7. **Speak to "you", about "this Mac" or "this project".** Not "the user",
   not "the app".
8. **Buttons say the verb and the object** when the object isn't obvious
   from context: "Delete agent", "Test connection", "Set up docs". "OK" is
   never a label.
9. **Errors say what's wrong and what to do**, in one sentence each: "Use 1
   to 3600 seconds." not "Invalid value."
10. **Numbers and units**: digits always; units abbreviated inside fields
    ("sec", "pt", "%"), spelled out in prose.
11. **Platform words come from `crate::keys::MAC`**: "this Mac" / "this
    computer", "System Settings" / "your desktop". Keep today's pattern.

### Table component

Today there are three table kits: `workflows.rs`'s helpers (used by
Agents, Workspaces, Workflows and Statuses, with radius 6 or a local 12
override, headings px8 or px12), `workflow_editor.rs`'s parallel kit, and
hand-built lists (Keybindings, Machines, ANSI colors, Linear filters). None
sorts, none has a row hover, and only Workspaces has loading, empty and
failure copy. One component replaces all of them:
`desktop/src/views/settings_ui/table.rs`, over a toolkit-free sort model
in `shelbi_app::settings::table` (so the TUI can adopt it later).

```
 ┌────────────────────────────────────────────────────────────────────────────┐
 │ Agent ↓                     Runner          Statuses                Skills │ ← header 32
 ├────────────────────────────────────────────────────────────────────────────┤
 │ Orchestrator  Customized    Claude Code     ◌ Backlog  ○ To do  +1      0  │ ← row 56
 │ Coordinates the board…      Recommended                                    │
 │╶──────────────────────────────────────────────────────────────────────────╴│
 │ Developer                   Claude Code     ◐ In progress           3 ✎ ⋮ │ ← hovered: tint + actions
 │ Implements tasks on an…     Recommended                                    │
 └────────────────────────────────────────────────────────────────────────────┘
```

**Frame.** The card frame: 1px `divider`, 10 radius, no fill, clipped to
its corners (gpui clips to a rectangle; round the first and last rows'
hover fill instead, as the task pane rounds its header).

**Header row.** 32 tall, 16 left and right padding (the same as the cells,
so headings line up with values), `XSmallMedium` in `muted`, sentence case (no uppercase
headings, per the copy rules). A 1px `divider` under it. No fill.

**Sort affordance.** A sortable heading is a button: hover turns its text
`text_loud` and shows a 12pt `CHEVRON_UP_DOWN` in `icon` after the label.
The active sort column shows a 12pt up or down chevron (`CHEVRON_DOWN_SMALL` exists; vendor its up twin) in
`text_loud` and its label in `text_loud`. Click: ascending, then
descending, then back to the table's default order (a third click clears
it, like Linear). Sort state lives on the page view for the visit (not
saved) and survives refreshes. Keyboard: Tab reaches the headings; Space or
Return cycles. A table whose order is the user's data (Statuses, which
drag-reorder) has **no sortable headings**. Sorting is a view; it never
writes.

**Rows.**

| | |
|---|---|
| Height | 56 for two-line rows (name over a secondary line), 44 for one-line rows. A table uses one height. |
| Padding | 12 top and bottom (two-line), 16 left and right; columns 16 apart |
| Rule | 1px `divider`, inset 16 from both edges, between rows only |
| Hover | `toolbar` fill (10% Dark, 8% Light), fades in over the hover motion; reveals row actions |
| Selected (keyboard cursor) | `selection` fill plus the focus ring inside the frame, inset 2 |
| Pressed | `background` fill |
| Click | The row's primary action (open the editor or dialog), as today. Cursor: pointer. |
| Drag (Statuses) | The `BARS_2` handle shows on hover at the far left, 16 wide; the drop target row gets a 2px `accent` line at its top edge (today: the whole row tints `background`) |

**Cell types** (each a function in the component; a column declares its
type):

| Type | Rendering | Alignment |
|---|---|---|
| `Name` | `BaseMedium` `text_loud`, then up to one inline badge 6 after; an optional secondary line in `Small` `muted`, single line, truncated at the end with the full text in a tooltip | Left, grows (min 200) |
| `Text` | `Base` `foreground`, truncated at the end with tooltip; optional secondary line in `Small` `muted` | Left |
| `Mono` | Terminal face 13/18, `form_text`. IDs, branches, hosts, hex | Left |
| `Path` | `Small` `foreground`, **middle-truncated** (keep the first segment and the last two), full path in a tooltip, selectable on click-hold | Left |
| `Number` | `Base` `foreground`, tabular figures | **Right** |
| `Status` | A 6pt dot in the tone (`icon_green` ok, `warning` checking, `error` failed, `icon` neutral) and the label in `Small` `foreground` | Left |
| `Pill` | 20 tall, 6 across, 6 radius, `XSmallMedium`, the tone's chip tint and text: neutral (`background`, `form_text`), success, warning, error, accent | Left |
| `Pills` | Pills 4 apart on one line; past the column width a `+N` pill whose tooltip lists the rest | Left |
| `StatusGlyphs` | The board's 16pt status glyphs with the status name, 12 apart; overflow `+N` as above | Left |
| `Keys` | Keycaps (the chord recorder's caps) | **Right** |
| `Badge` | Inside `Name`: "Customized", "Default", "Built in" as neutral pills | n/a |
| `Empty` | "None" in `muted` (not "Not assigned", "No tags", "Not declared": one word for absence) | n/a |

**Row actions.** Right-most column, 64 wide (two 24pt icon buttons, 8
apart), no heading. At rest the column is empty; hover or keyboard
selection shows the actions with the hover fade. The ⋮ menu button stays
visible while its menu is open. Every action button has a tooltip ("Edit
agent", "More") and an accessible label naming the row ("Edit developer").
Menus: `MENU_W` 200, items 28 tall, `Small`; destructive last, after a rule,
in `error`; a blocked item at 40% with its reason as a tooltip (unchanged).
An inline primary action is never duplicated in the menu.

**Keyboard.** Focus enters the table on the first row. ↑↓ move the
selection, Return does the row's click, ⌘⌫ (Ctrl+Backspace on Linux) opens
the delete confirm when the row has one, ⇧F10 or the menu key opens ⋮, Esc
returns focus to the page. Typing a letter jumps to the next row whose name
starts with it.

**Narrow widths.** Below 640 the table keeps its `Name` column and the
action column; the other columns wrap under the name as `Small` `muted`
"Runner: Claude Code" lines, as `name_and_columns` does today. The table
never scrolls sideways.

**States.** Loading: the frame with three skeleton rows after 150ms.
Empty: the frame with the empty state (icon, line, hint, action). Failed:
the frame holds a callout with Retry (today only Workspaces has this). A
row that can't be read: its name, then the error as the secondary line in
`error`, its menu limited to "Edit YAML" (unchanged behavior).

**Inline drafts** (New agent, Duplicate, New workflow, New status): a row
appears at the top of the table (not the bottom, so it's always in view)
holding a 280 text field with its placeholder, Return to create and Esc to
cancel. The hint "Enter to create, Esc to cancel." moves into the
field's trailing edge as two keycaps, `↵` and `esc`, in `muted`. Errors use
the row's secondary line in `error`.

#### Every table in Settings

| Table | Page | Columns (type) | Sortable | Default order | Row click | Actions | Empty state |
|---|---|---|---|---|---|---|---|
| Agents | Agents | Agent (`Name` + description, badge Customized) · Runner (`Text` + "Recommended") · Statuses (`StatusGlyphs`) · Skills (`Number`) | Agent, Runner, Skills | Shipped agents in shipped order, then yours A to Z (today's) | Open agent editor | Edit, ⋮ (Edit YAML, Duplicate, Reset to default, Delete) | Can't happen (shipped agents) |
| Workspaces | Workspaces | Workspace (`Name` + `Path` worktree) · Machine (`Text` + Local / SSH) · Tags (`Pills`) · Slot (`Number`) | Workspace, Machine, Slot | Config order (today's) | Edit dialog | Edit, ⋮ (Remove workspace) | "No workspaces yet" / "Workspaces give each agent its own worktree." / New workspace |
| Machines | Workspaces | Machine (`Name` + `Mono` host) · Directory (`Path`) · Workspaces (`Number`) · Status (`Status`: Local, Checking, Reachable, Unreachable) | Machine, Workspaces, Status | Config order | Configure dialog | Configure (pencil). No ⋮: there's no remove today | Can't happen (the local machine) |
| Workflows | Workflows | Workflow (`Name` + description, badge Default) · Statuses (`Number`) · Transitions (`Number`) | Workflow, Statuses, Transitions | Today's order | Open workflow editor | Edit, ⋮ (Edit YAML, Duplicate, Set as default, Delete) | Can't happen (one is required) |
| Statuses | Workflows | Name (drag handle, glyph, inline-editable `Text`) · ID (`Mono`) · Category (Select with glyph) · Used in (`Pills`, workflow names) | No (order is data) | Catalog order | Nothing (cells are controls) | Delete (trash, on hover) | Can't happen |
| Keybindings | Keybindings | Action (`Name`, a 6pt `accent` dot before it when customized) · Shortcuts (`Keys`) | Action | Context's own order, grouped by context with sticky group headings | Record a new shortcut on the first cap | Add shortcut (+), Reset (↺, customized only) | "No shortcuts match" / "Try another word or chord." |
| App shortcuts | Keybindings | Action (`Name`, badge Built in) · Shortcuts (`Keys`, read-only) | Action | Today's | Nothing | None | n/a |
| ANSI colors | Terminal | Color (`Text`, with a swatch) · Regular (color field) · Bold (color field) | No | Black to White | Nothing | None (Reset colors is the section action) | n/a |
| Skills | Agent editor | Skill (`Name` + description) | Skill | Today's | Open SKILL.md | Edit (pencil), Remove (trash) | "No skills" / "Skills are reusable instructions for tasks this agent does often." / Add skill |
| Workflow statuses | Workflow editor ▸ Form | Status (drag, glyph, `Name` + category) · Owner (Select) · Agent (Select) · Workspace tags (text) | No (order is data) | Workflow order | Nothing | Remove (trash) | n/a |
| Transitions | Workflow editor ▸ Form | From (Select) → To (Select) · Actions (`Pills`, each a menu) · Details | No (order is data) | Workflow order | Nothing | Details, Delete | "No transitions" / "Moves between statuses run no actions until you add one." / Add transition |
| Workflow assignments | Agent editor | Workflow / status (`Text`) | No | Today's | Open the workflow | None | "Not assigned" / "Assign agents to statuses in Workflows." |

## Navigation

**The split stays.** Global pages are this machine's (config.yaml,
keys.yaml); project pages are the shown project's. Linear, Raycast and
Framer all separate account-wide from workspace-wide settings the same
way. The order stays as `SECTIONS` has it (Decision 1).

```
 ┌──────────────────────────────┐
 │ ←  Settings          ⌕  ▯   │  header row: unchanged
 │                              │
 │ Global                       │  section header: Small medium, muted (was Base medium, loud)
 │ ⚒  General             ⌃1   │
 │ ⌨  Keybindings         ⌃2   │
 │ >_ Terminal            ⌃3   │
 │                              │  24 gap, no divider (was a 1px divider)
 │ My project                   │  the project's name: Small medium, muted, like "Global"
 │ ☰  Properties          ⌃4   │    (was Large semibold: louder than the pages it heads)
 │ 💬 Orchestrator        ⌃5   │
 │ 🤖 Agents              ⌃6   │
 │ ▤  Issues              ⌃7   │
 │ 📖 Documentation       ⌃8   │
 │ ▥  Workflows           ⌃9   │
 │ 📁 Workspaces               │
 └──────────────────────────────┘
```

Desktop-only changes (no shared model change):

- **Section headers** match each other: `SmallMedium`, `muted`, 28 tall,
  12 in, 24 above (8 for the first). Today "Global" is Base medium and the
  project name Large semibold, which makes the project name the loudest
  text in the column.
- **No divider** between sections; the 24pt gap does it.
- **Icons**: keep the set, change one. Properties' `LIST_BULLET` reads as
  "a list"; use `ADJUSTMENTS_HORIZONTAL` (Heroicons outline, vendor it
  with `scripts/` as the other icons were). Workspaces keeps `FOLDER` (a
  workspace is a worktree). The rest already match the main sidebar's
  meanings.
- **Rows**: unchanged (34 tall, the selection chip, the ⌃N hint).
- **The module doc in `settings_nav.rs`** (stale: Integrations, old order)
  gets corrected.

Considered and **not recommended** (Decision 1): ordering the project
pages by setup flow (Properties, Issues, Documentation, Workflows, Agents,
Workspaces, Orchestrator). It reads better for a new project, but it
renumbers ⌃4 to ⌃9 and the TUI's digit keys, breaks the tests that pin
the order (in `shelbi-app`, the TUI and `settings_nav.rs`), and undoes the deliberate Orchestrator-near-the-top order. If John
wants it, it's a one-line `SECTIONS` change plus those tests, in its own
chunk.

## Per-page redesign

Each page: a wireframe at the default window (1440 wide; main area 1160,
content column 800), its sections, each setting's pattern, and its copy.
Copy tables list **every** visible string: "Before" is today's verbatim
text, "After" the new text, "Why" one reason. "(cut)" means the string is
gone and nothing replaces it. Strings that live in `shelbi_app::settings`
are marked **shared** (the TUI shows them too; see
[Shared model and TUI impact](#shared-model-and-tui-impact)).

### General (Global)

```
 Global                                                        ✓ Saved   ⋯
 General
 How Shelbi looks and works on this Mac.

 Appearance
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Theme                                          [ Auto │ Dark │ Light ]   │
 │ Auto follows your system appearance.                                     │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Contrast                                       ───────●────────   40%    │
 │ Pushes text and backgrounds apart. Terminals                             │
 │ keep their own colors.                                                   │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Window transparency                            ──────────────●─  100%    │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Background blur                                ────●───────────    12    │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ App icon                                                                 │
 │ Shown in the Dock and About while Shelbi runs.                           │
 │  ┌──────┐  ┌──────┐  ┌──────┐  ┌──────┐                                  │
 │  │ icon │  │ icon │  │ icon │  │ icon │                                  │
 │  └──────┘  └──────┘  └──────┘  └──────┘                                  │
 │  Command    Retro     Racing S  Retro                                    │
 │  Grille                         Racing S                                 │
 └──────────────────────────────────────────────────────────────────────────┘

 Tools
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Editor                                         [ ◧ Zed              ⇅ ]  │
 │ Opens files from Edit in…. Terminal editors                              │
 │ open in a pane.                                                          │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Diff tool                                      [ Shelbi's diff view ⇅ ]  │
 │ Used by View Diff. A project's own diff                                  │
 │ command comes first.                                                     │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Shelbi CLI                             [ /opt/homebrew/bin/shelbi  ↺ ][Choose…] │
 │ Found on your login PATH unless you choose                               │
 │ one. Takes effect on next launch.                                        │
 └──────────────────────────────────────────────────────────────────────────┘
   ⚠ Terminals won't find shelbi: /opt/homebrew/bin isn't on your shell's PATH.
     Add  export PATH="/opt/homebrew/bin:$PATH"  to ~/.zshrc.            (callout, only when true)

 Notifications
 Only for what isn't already on screen. macOS asks permission the first time.
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ A workspace needs you                                              ( ●)  │
 │ Waiting for input or a permission.                                       │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ A task is ready for review                                         ( ●)  │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ The orchestrator has a question                                    ( ●)  │
 └──────────────────────────────────────────────────────────────────────────┘
```

| Setting | Section | Pattern | Control |
|---|---|---|---|
| Theme | Appearance | Inline | Segmented (Auto, Dark, Light) |
| Contrast | Appearance | Inline | Slider 0-100 % |
| Window transparency | Appearance | Inline | Slider 30-100 % |
| Background blur | Appearance | Inline (shown only where adjustable) | Slider 0-50 |
| App icon | Appearance | Stacked (last row) | Icon tiles with names |
| Editor | Tools | Inline | Select (`ToolSelect` menu, unchanged contents) |
| Diff tool | Tools | Inline | Select |
| Shelbi CLI | Tools | Inline | Path field, read-only, Choose… and ↺ reset |
| 3 notification switches | Notifications | Inline | Switch |

Reduce Transparency, Hyprland's blur off, and no Wayland session replace
the two sliders' descriptions with one callout under the Appearance card,
and the sliders render disabled (unchanged behavior).

| Before | After | Why |
|---|---|---|
| (no title) | General | Every page has one. |
| (none) | How Shelbi looks and works on this Mac. ("this computer" off Mac) | States the scope once, so no row has to. |
| Theme | Theme | |
| Shared with the TUI, which picks it up when it starts or opens Settings. | Auto follows your system appearance. | Says what Auto means. TUI timing moves to the footnote below. |
| Auto follows the Omarchy theme ({name}). (prefix) | Auto follows your Omarchy theme ({name}). | |
| (none) | Section footnote under Appearance, only where the TUI is installed: "The TUI picks up a new theme when it next starts." | Keeps the one useful fact from the old helper. |
| Contrast | Contrast | |
| Separates text and icons from the backgrounds: darker backgrounds and brighter text in Dark, lighter backgrounds and darker text in Light. Terminals keep their colors. | Pushes text and backgrounds apart. Terminals keep their own colors. | Half the words; the Dark/Light detail is visible as you drag. |
| Window transparency | Window transparency | |
| How much of the desktop shows through the window. 100% is opaque. | (cut) | The label and the % readout say it. |
| Your compositor blurs what shows through. (suffix) | Your compositor blurs what shows through. (as the description, when no blur slider) | Still true and not otherwise visible. |
| Background blur | Background blur | |
| Blurs what shows through. 0 is a clear see-through. | (cut) | Restates the label. |
| Blurs what shows through, at Hyprland's blur size (decoration:blur:size). 0 is a clear see-through. | Uses Hyprland's blur size. | The key name helps no one here. |
| Hyprland's global blur setting (decoration:blur:enabled) is off, so no window blurs. Turn it on in your Hyprland config, or with Omarchy's glassy mode: omarchy hyprland window transparency glassy. | Callout: "Hyprland's blur is off, so windows don't blur." Detail: "Turn on decoration:blur:enabled, or run `omarchy hyprland window transparency glassy`." | The user has to type these, so they stay, in mono. |
| Reduce Transparency is on (System Settings ▸ Accessibility ▸ Display), so windows are opaque. | Callout: "Reduce Transparency is on, so windows are opaque." Detail: "System Settings ▸ Accessibility ▸ Display." | |
| Your desktop asks for high contrast, so windows are opaque. | Callout: "Your desktop asks for high contrast, so windows are opaque." | |
| Transparency needs a Wayland session, so windows are opaque. | Callout: unchanged text | |
| App icon | App icon | |
| Shown in the Dock while Shelbi runs and in About. Finder, and the Dock before launch, show the app's own icon, Command Grille. | Shown in the Dock and About while Shelbi runs. | The Finder caveat is a macOS rule users already know; cut. |
| Shown in the app launcher, the window switcher and About, from your icon theme (~/.local/share/icons). Command Grille is the package's own. | Shown in the launcher, the window switcher and About. | Same. |
| Command Grille, Retro, Racing S, Retro Racing S (tooltips) | Same names, shown under the tiles | Visible names beat tooltips. |
| Shelbi CLI | Shelbi CLI | |
| The `shelbi` binary the app runs, found on your login PATH, in Homebrew, ~/.cargo/bin, or ~/bin unless you pick one. Takes effect on the next launch. | Found on your login PATH unless you choose one. Takes effect on next launch. | The search list is an implementation detail. |
| Not found (value) | Not found (value, in `error`) | |
| Browse | Choose… | Matches the macOS panel's own "Choose" and the machine form. |
| Reset | ↺ icon button, tooltip "Use the one found automatically" | Quieter; the tooltip says what reset means. |
| Choose (panel button) | Choose | |
| Your shell's PATH doesn't include {dir}, so a terminal won't find shelbi: add `export PATH="{shown}:$PATH"` to ~/.zshrc (or your shell's startup file). | Callout: "Terminals won't find shelbi: {dir} isn't on your shell's PATH." Detail: "Add `export PATH="{shown}:$PATH"` to ~/.zshrc or your shell's startup file." | A warning, so a callout; the fix stays verbatim. |
| Editor | Editor | |
| Used by Edit in … for workspaces and reviews. A command-line editor opens as a pane; an app opens in its own window. Shared with the TUI. | Opens files from Edit in…. Terminal editors open in a pane. | The app case is the obvious one. TUI sharing is covered by the page's scope line. |
| Default ($EDITOR or vim), Command line, Applications, Your setting, Browse…, Other command… | Default ($EDITOR or vim), Terminal, Applications, Yours, Browse…, Other command… | "Terminal" is what users call it; "Yours" is shorter. |
| Choose an editor: an app, or a program to run in a pane. (panel) | Choose an editor: an app, or a program to run in a pane. | |
| A command line, with any flags (code --wait). Return saves it; Escape cancels; a blank command uses the default. | A command with any flags, like `code --wait`. Blank uses the default. | Return/Esc are standard; the field shows ↵ and esc caps. |
| Save (Other command) | Save | |
| Diff tool | Diff tool | |
| Used by View Diff. A command-line tool opens as a pane; an app opens in its own window. A project's review.diff_command comes first. | Used by View Diff. A project's own diff command comes first. | Drops the YAML key and the pane/window line. |
| Shelbi's diff view, Git's difftool | Shelbi's diff view, Git difftool | |
| Choose a diff tool: an app, or a program to run in a pane. | Choose a diff tool: an app, or a program to run in a pane. | |
| Notifications (label) | Notifications (section title) | |
| Not shown for what's already on screen in the front window. macOS asks for permission the first time. | Only for what isn't already on screen. macOS asks permission the first time. (section description) | |
| Sent to your notification daemon (mako on Omarchy). (Linux suffix) | Sent to your notification daemon. | |
| A workspace is waiting for input or permission | A workspace needs you · "Waiting for input or a permission." | Label scans; the detail moves to the description. |
| A task is ready for review | A task is ready for review | |
| The orchestrator is waiting for an answer | The orchestrator has a question | Plainer. |
| Saving… / Saved to ~/.shelbi/config.yaml / {error} **shared** | Header save indicator; failures as a callout | See Saving. |
| Couldn't read config.yaml: {e} | Callout: "Couldn't read config.yaml." + {e} + Retry | |
| Couldn't save config.yaml: {e} | Callout: "Couldn't save config.yaml." + {e} + Retry | |

### Keybindings (Global)

```
 Global                                                              ⋯
 Keybindings                                            [Reset all]
 Click a shortcut to record a new one. Shared with the TUI.

 ┌────────────────────────────────────────────┐ ┌────────────────┐   ← sticks to the
 │ ⌕ Search actions or shortcuts              │ │ All contexts ⇅ │     top while the
 └────────────────────────────────────────────┘ └────────────────┘     list scrolls
   ⚠ ⌘H is bound to sidebar.hide, which macOS uses for Hide: it won't reach Shelbi.  (callout)

 Global                                       Available throughout Shelbi
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Action ↑                                                       Shortcuts │
 │ Open command palette                                         [⌘P]        │
 │ • Toggle sidebar                                       [⌘B] [⌘\]  + ↺    │ ← hovered, customized
 │ New issue                                                   [None]       │
 └──────────────────────────────────────────────────────────────────────────┘

 Sidebar                                      While the sidebar is focused
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ …                                                                        │
 └──────────────────────────────────────────────────────────────────────────┘

 App                                    Built in, not set in keys.yaml
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Quit Shelbi  Built in                                         [⌘Q]       │
 └──────────────────────────────────────────────────────────────────────────┘
```

- One table per context, each a section (title = context, the hint
  right-aligned on the title row in `Small` `muted`). Rows are 44
  (one-line).
- The search and context row sticks under the header as the page scrolls
  (the only sticky element in Settings), on the canvas with a `divider`
  rule under it once scrolled.
- The + and ↺ row actions move **inside** the row (today they hang 58pt
  past its right edge, which is why the list is 640 + 58 wide).
- A conflict replaces the row's secondary line, in `error`.
- "Open keys.yaml" moves into ⋯ (Decision 4), named "Open keys.yaml".
  "Reset all" stays a header button: it's the page's one action.

| Before | After | Why |
|---|---|---|
| Keybindings (BaseMedium) | Keybindings (Title) | |
| Click a shortcut to change it. Bindings are shared with the TUI. | Click a shortcut to record a new one. Shared with the TUI. | The affordance is invisible, so it stays. |
| Open keys.yaml (button) | Open keys.yaml (⋯ menu) | One place for files. |
| Search actions or shortcuts | Search actions or shortcuts | |
| All contexts | All contexts | |
| Reset all | Reset all (disabled with tooltip "Nothing is customized" when so) | Says why it's disabled. |
| Context titles and hints (Global, "Available throughout Shelbi", …) | Unchanged | Already good. |
| App · "Built in, everywhere in the window; not set in keys.yaml" | App · "Built in, not set in keys.yaml" | |
| None (unbound keycap) | None | |
| Press keys | Press keys | |
| or (between caps) | (cut) | Separate caps read as alternatives. |
| Add a shortcut / Reset to default (tooltips) | Add shortcut / Reset to default | |
| {keys} is already {other}. Press {keys} again to move it here, or Esc to keep it there. | {keys} is already {other}. Press it again to move it here, or Esc to keep it. | Shorter, same meaning. |
| No actions or shortcuts match. | Empty state: "No shortcuts match" / "Try another word or chord." | |
| {mode}.{action} is bound to {chord}, which macOS uses for {reserved_by}: it won't reach Shelbi. | Callout: "{chord} won't reach Shelbi: macOS uses it for {reserved_by}." Detail: "It's bound to {action label}." | Leads with the consequence; the label instead of `mode.action`. |
| {e}. Fix it in keys.yaml. / keys.yaml doesn't parse: {message} / Couldn't save keys.yaml: {e} / Couldn't read keys.yaml: {e} / Couldn't create keys.yaml: {e} / Couldn't open keys.yaml in a text editor: {e} / No Shelbi home directory. | Callouts with the same first sentences, the error as detail, and "Open keys.yaml" as the action where the fix is in the file | |

### Terminal (Global)

The preview moves from a fixed side column (694pt tall, which squeezes
the controls to 400 and their helpers to three lines) to the top of the
page, full width, so every change shows right above the control that made
it. It is 240 tall and **sticks** under the header while the page scrolls,
like Ghostty's and Warp's settings previews.

```
 Global                                                        ✓ Saved   ⋯
 Terminal
 Font, colors and keys for every terminal in Shelbi.
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ ╭─ Claude Code ─╮  (live preview, read-only, 240 tall, flat, 1px divider)│
 │ > Fix the flaky test                                                     │
 │ ⏺ Reading crates/shelbi-client/src/connect.rs                            │
 └──────────────────────────────────────────────────────────────────────────┘

 Font
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Family                                    [ Source Code Pro          ⇅ ] │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Size                                          [ 14  pt ] [−] [+]         │
 └──────────────────────────────────────────────────────────────────────────┘

 Behavior
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Option key                                    [ Types characters     ⇅ ] │
 │ Meta sends Esc and the key, for word motion                              │
 │ in shells and Claude Code.                                               │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Scrollbar                         [ Automatic │ When scrolling │ Always ]│
 │ Automatic follows System Settings.                                       │
 └──────────────────────────────────────────────────────────────────────────┘

 Colors                                                      [Reset colors]
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Color          Regular                    Bold                           │
 │ ■ Black        [■ #1E2330 ]               [■ #545B70 ]                   │
 │ ■ Red          [■ #E04F52 ]               [■ #FF6B6E ]                   │
 │ …                                                                        │
 └──────────────────────────────────────────────────────────────────────────┘
```

| Setting | Section | Pattern | Control |
|---|---|---|---|
| Terminal font | Font | Inline | Font Select |
| Terminal font size | Font | Inline | Stepper (96 number field with "pt", − +) |
| Option key (macOS) | Behavior | Inline | **Select** (was segmented) |
| Show scrollbar | Behavior | Inline | Segmented |
| ANSI colors (16) | Colors | Table | Color fields |

| Before | After | Why |
|---|---|---|
| (no title) | Terminal · "Font, colors and keys for every terminal in Shelbi." | States what's here and that it's every terminal (orchestrator, workspaces, shells). |
| Preview | (cut) | It's obviously a preview. |
| Terminal font | Family (in section Font) | The section and page already say "terminal font". |
| Not installed | "{family} isn't installed. Shelbi uses Source Code Pro." (the row's error line) | Says what happens. |
| Choose font | (cut; the Select opens on click) | |
| Search fonts / Finding installed fonts… / No monospaced font matches. | Search fonts / Finding installed fonts… / No monospaced fonts match. | |
| Terminal font size | Size | |
| 14pt (field) | 14 with "pt" inside the field | |
| ANSI colors | Colors (section title) | Plainer. |
| Regular and bold colors used by terminal applications. | (cut) | The column headings say Regular and Bold. |
| Color / Regular / Bold | Color / Regular / Bold | |
| Black … White | Black … White | |
| Reset | Reset colors (disabled with tooltip "No colors are customized") | |
| A color is six hex digits, like #E04F52. | Use six hex digits, like #E04F52. | Says what to do. |
| Option key in terminals | Option key | |
| Types characters / Meta / Left is Meta / Right is Meta | Types characters / Acts as Meta / Left acts as Meta / Right acts as Meta | Readable as menu items. Values unchanged. |
| Characters: Option+E, E types é, as in other Mac apps. | (cut) | That's what "Types characters" means. |
| Meta: Option+B sends Esc B, for shell word motion and Claude Code's Option shortcuts. | Meta sends Esc and the key, for word motion in shells and Claude Code. | |
| Option with Enter, the arrows, Backspace, or Delete is Meta either way. | (cut; tooltip on the Select: "Option with Enter, the arrows, Backspace or Delete is always Meta.") | True but rarely needed; kept one hover away. |
| Show scrollbar | Scrollbar | |
| Automatic / When scrolling / Always | Unchanged | |
| Automatic follows Show scroll bars in System Settings ▸ Appearance. | Automatic follows System Settings. | |
| Automatic follows the desktop's overlay scroll bars setting. | Automatic follows your desktop's setting. | |

### Properties (project)

```
 My project                                                    ✓ Saved   ⋯
 Properties

 Project
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Name                                          [ Shelbi                 ] │
 │ Renaming keeps the project's ID.                                         │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Repository                                    [ git@github.com:jlong/sh… │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Default branch                                [ main                   ] │
 │ Where workspace branches start, unless a                                 │
 │ workflow sets its own.                                                   │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Default workflow                              [ task                 ⇅ ] │
 │ For new issues that don't name one.                                      │
 └──────────────────────────────────────────────────────────────────────────┘

 Polling
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Check workspaces every                                     [   5   sec ] │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Check GitHub for merged pull requests every                [ 900   sec ] │
 │ 0 turns it off.                                                          │
 └──────────────────────────────────────────────────────────────────────────┘
```

- **Advanced** stops being a disclosure. Two rows don't need hiding, and a
  collapsed section is a place settings get lost. They become the
  **Polling** section. Its auto-open-on-error behavior goes away with the
  disclosure (the row's error is always visible now).
- Repository and Default branch values are mono.

| Setting | Section | Pattern | Control |
|---|---|---|---|
| `name` | Project | Inline | Text field 280 |
| `github_url` | Project | Inline | Text field 280, mono |
| `default_branch` | Project | Inline | Text field 280, mono |
| `default_workflow` | Project | Inline | Select |
| `workspace_poll_interval_secs` | Polling | Inline | Number field, "sec" |
| `github_reconcile_interval_secs` | Polling | Inline | Number field, "sec" |

| Before | After | Why |
|---|---|---|
| Properties (18 semibold) | Properties (Title) | |
| Settings for this project, stored in {path}. **shared** | (cut; "Open {project}.yaml" in ⋯) | The eyebrow carries the scope; the path moves to the menu. |
| Name **shared** | Name | |
| Shown on the project's tab and in the sidebar. Its ID stays the same. **shared** | Renaming keeps the project's ID. | Where a name shows is obvious; the ID fact isn't. |
| Repository **shared** | Repository | |
| The project's remote, as recorded when it was set up. **shared** | (cut) | Restates the label. |
| `git@github.com:owner/repo.git` (placeholder) | unchanged | |
| Default branch **shared** | Default branch | |
| Where workspace branches start, unless a workflow says otherwise. **shared** | Where workspace branches start, unless a workflow sets its own. | |
| Default workflow **shared** | Default workflow | |
| The workflow a new issue gets when it doesn't name one. **shared** | For new issues that don't name one. | |
| Advanced (disclosure) | Polling (section) | |
| Workspace poll interval **shared** | Check workspaces every | Reads as a sentence with the value. |
| How often the orchestrator checks each workspace. **shared** | (cut) | The label now says it. |
| GitHub reconcile interval **shared** | Check GitHub for merged pull requests every | "Reconcile" is jargon. |
| How often Shelbi checks GitHub for pull requests merged there. 0 turns it off. **shared** | 0 turns it off. | |
| seconds | sec (inside the field) | |
| Enter a whole number of seconds. **shared** | Use a whole number of seconds. | Copy rule 9. |
| The name must be one line. | unchanged | |
| The repository URL can't contain spaces. | unchanged | |
| Name the default branch. | unchanged | |
| `{name}` isn't a valid branch name. | unchanged | |
| Use 1 to 3600 seconds. | unchanged | |
| Use 60 to 86400 seconds, or 0 to turn it off. | unchanged | |
| Saving… / Saved to {path} / {error} **shared** | Header indicator / callout | |
| (raw read error under the header) | Callout: "Couldn't read {file}." + error + Retry | |

### Orchestrator (project)

```
 My project                                                    ✓ Saved   ⋯
 Orchestrator

 Event delivery
 How the orchestrator learns that something happened.
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ ( ) Heartbeat                                                            │
 │     Checks in on a timer.                                                │
 └──────────────────────────────────────────────────────────────────────────┘
 ┌──────────────────────────────────────────────────────────────────────────┐ ← selected:
 │ (●) Awareness                                                            │   accent edge
 │     Wakes only for board changes, reminders, finished jobs and overdue   │
 │     tasks.                                                               │
 └──────────────────────────────────────────────────────────────────────────┘
 Takes effect when the orchestrator restarts.          [Restart orchestrator]
```

- The option list, then a footnote row holding the note on the left and
  the button on the right (the button sits on the footnote's line).
- Restart's progress and result show in the button ("Restarting…") and as
  a callout on failure; "Orchestrator restarted." shows in the footnote's
  place for 3s.

| Setting | Section | Pattern | Control |
|---|---|---|---|
| `orchestrator.awareness` | Event delivery | Stacked | Option list (2) |
| Restart orchestrator (action) | Event delivery | Footnote action | Small Secondary button |

| Before | After | Why |
|---|---|---|
| Orchestrator (literal, 18) | Orchestrator (Title) | |
| Event delivery | Event delivery | |
| (none) | How the orchestrator learns that something happened. | The section title alone is opaque. |
| Simple heartbeat system (v1) **shared** | Heartbeat | Version numbers are jargon (Decision 3). |
| A periodic heartbeat keeps the orchestrator up to date. **shared** | Checks in on a timer. | |
| Awareness system (v2) **shared** | Awareness | |
| Notifies the orchestrator only on board changes, reminders, finished jobs and overdue tasks. **shared** | Wakes only for board changes, reminders, finished jobs and overdue tasks. | |
| Applies when the orchestrator restarts. **shared** | Takes effect when the orchestrator restarts. | Matches the other "takes effect" lines. |
| Restart orchestrator | Restart orchestrator | |
| Restarting the orchestrator… / Orchestrator restarted. / Restart failed: {e} **shared** | Restarting… (button) / Orchestrator restarted. / Callout "Couldn't restart the orchestrator." + {e} | |
| Saving… / Saved to {path} / {error} **shared** | Header indicator / callout | |

### Issues (project)

The tracker choice becomes three option cards with the trackers' logos;
the connection's fields and agent rules become cards below it; the Save
row becomes the form bar (see Saving) that appears only while there's
something to save.

```
 My project                                                              ⋯
 Issues                                                 [Guided setup…]
 Where this project's issues live.

 Tracker
 ┌───────────────────────┐ ┌───────────────────────┐ ┌───────────────────────┐
 │ (●) ▤ Local board     │ │ ( )  GitHub Issues   │ │ ( ) ◩ Linear          │  ← option cards,
 │ Markdown files on     │ │ Issues in a GitHub    │ │ Issues in a Linear    │    three across
 │ this Mac.             │ │ repository.           │ │ team.                 │    (stack below 640)
 └───────────────────────┘ └───────────────────────┘ └───────────────────────┘

 Connection                                    (GitHub shown)
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Repository                                    [ jlong/shelbi           ] │
 │ Needs the GitHub CLI (gh), signed in.                                    │
 └──────────────────────────────────────────────────────────────────────────┘

 Connection                                    (Linear shown)
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Account                                  ● John Long        [Change key] │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Team                                          [ Engineering          ⇅ ] │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Project                                       [ Any                  ⇅ ] │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Label                                         [ Any                  ⇅ ] │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Assignee                                      [ Any                  ⇅ ] │
 └──────────────────────────────────────────────────────────────────────────┘
 Shelbi shows and creates issues in Engineering, labeled shelbi.

 Agent rules
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Require review before work starts                                  ( ●)  │
 │ Agents wait until someone moves an issue out of the backlog, even        │
 │ in Zen mode.                                                             │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Only issues assigned to me                                         (● )  │
 │ Agents start only issues assigned to @jlong.                             │
 └──────────────────────────────────────────────────────────────────────────┘

 ═══════════════════════════════════════════════════════════════════════════  ← form bar, pinned to
  Unsaved changes                                       [Cancel] [Connect]      the main area's bottom
```

With no working Linear key, the Account row stacks: the note, then a
masked mono field with Verify ("Verifying…") and, while changing a key,
Cancel. Team and the three filters render disabled with "Verify an API key
first" in the Select until then.

| Setting | Section | Pattern | Control |
|---|---|---|---|
| `issue_tracker.backend` | Tracker | Option cards, 3 across | Option list with icons |
| `issue_tracker.github.repo` | Connection | Inline | Text field, mono |
| Linear API key (machine keychain) | Connection | Inline (connected) / stacked (entering) | Status + Change key / masked field + Verify |
| `issue_tracker.linear.team` | Connection | Inline | Select |
| `issue_tracker.linear.project` | Connection | Inline | Select |
| `issue_tracker.linear.label` | Connection | Inline | Select |
| `issue_tracker.linear.assignee` | Connection | Inline | Select |
| `issue_tracker.agent_rules.require_review` | Agent rules | Inline | Switch |
| `issue_tracker.agent_rules.assigned_only` | Agent rules | Inline | Switch |
| Save / Connect / Use local board / Cancel / Switch anyway | Form bar | | Buttons |

Behavior unchanged: nothing writes until the form bar's action, which runs
one `TrackerService` operation.

| Before | After | Why |
|---|---|---|
| Issues (18) | Issues (Title) | |
| Where this project's issues live. A project uses one external tracker at most: GitHub or Linear. **shared** | Where this project's issues live. | The single-choice cards show "one at most". |
| (no button) | Guided setup… | Decision 5. |
| Issue tracker (aria only) **shared** | Tracker (section title) | |
| Local board / GitHub Issues / Linear | unchanged | |
| Tasks are private markdown files on this machine. No GitHub needed. **shared** (`new_project.rs`) | Markdown files on this Mac. | "Private" and "No GitHub needed" are implied by the other two cards. |
| (GitHub) Tasks are GitHub issues your team can see and file. Needs the GitHub CLI (gh), signed in. **shared** | Card: "Issues in a GitHub repository." Repository row: "Needs the GitHub CLI (gh), signed in." | Splits what it is from what it needs. |
| (Linear, none) | Card: "Issues in a Linear team." | Parallel to the others. |
| GitHub repo (owner/repo) | Repository | The placeholder `owner/repo` shows the format. |
| Linear account | Account | The section is the connection. |
| Connected / Checking the Linear API key… / {viewer} | ● {viewer} / Checking key… / ● Connected | |
| Change key… | Change key | No dialog follows; no ellipsis. |
| Not connected. Paste a personal API key. | Paste a personal API key to connect. | |
| Paste the new key. The current one stays until it's verified. | The current key stays until the new one is verified. | |
| Create one in Linear: Settings > Account > Security & access > Personal API keys. | Create one in Linear under Settings ▸ Account ▸ Security & access. | Uses the app's ▸ path style. |
| `lin_api_…` / Verify / Verifying… / Cancel | unchanged | |
| Team * | Team | Required is shown by Connect staying disabled until it's set. |
| Choose a team / Loading… / Couldn't load / Verify an API key first | unchanged | |
| Couldn't load the teams: {e} + Try Again | Row error "Couldn't load the teams." + {e}, and "Try again" | Sentence case. |
| Project / Label / Assignee, "Any" | unchanged | |
| Optional. The board shows only the issues that match, and new issues get them too. | (moved) The scope sentence below already shows the result. Cut. | |
| Shelbi shows and creates issues in {team}[, project X][, labeled Y][, assigned to you\|to Z]. | unchanged, as the card's footnote | It's the best line on the page. |
| Always require human review before beginning work **shared** | Require review before work starts | Label as a noun phrase. |
| You must move them out of the backlog status before work begins. Even in Zen mode. **shared** | Agents wait until someone moves an issue out of the backlog, even in Zen mode. | Says who waits. |
| Only work on issues assigned to me ({account}) **shared** | Only issues assigned to me | The account moves to the description. |
| Issues must be assigned to your user before work begins. **shared** | Agents start only issues assigned to {account}. | |
| Cancel / Save / Connect / Use local board / Switch anyway | unchanged, in the form bar | |
| (none) | Unsaved changes (form bar) | Says why the bar appeared. |
| Enter the GitHub repo as owner/repo. **shared** | Use the owner/repo form, like `jlong/shelbi`. | |
| Choose the Linear team this project's issues live in. **shared** | Choose a team. | The context is on screen. |
| Connecting… / Connected: {summary}. / Statuses synced: {what}. / The statuses didn't sync: {why}. **shared** | Connecting… (button) / success callout "Connected to {summary}." + " Statuses synced: {what}." / warning callout "Connected, but the statuses didn't sync." + {why} | |
| The project's settings don't read: {e} | Callout "Couldn't read the project's settings." + {e} + Retry | |
| (body hidden while loading) | Skeleton cards | |

The **Connect to Issue Tracker** window keeps its own step layout (it's
an onboarding flow, not a settings page), but takes the copy above for the
agent rules (its switch cards already match) and the shared tracker card
descriptions.

### Documentation (project)

Status comes first: it's what people open this page to check.

```
 My project                                                    ✓ Saved   ⋯
 Documentation
 Plans, designs and decisions everyone on the project shares.

 Sync
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ ● Synced · 2 minutes ago                                     [Sync now]  │
 │ docs/planning, at ~/.shelbi/projects/shelbi/docs                          │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Auto-sync                                                          ( ●)  │
 │ Commits after each change and syncs on a timer. Off, only Sync now       │
 │ syncs.                                                                   │
 └──────────────────────────────────────────────────────────────────────────┘

 Storage
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ (●) Orphan branch                                                        │
 │     A branch with no history shared with the code, checked out beside    │
 │     the repo.                                                            │
 └──────────────────────────────────────────────────────────────────────────┘
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ ( ) Repo folder                                                          │
 │     A folder of the main repo. Edits go to one rolling pull request.     │
 └──────────────────────────────────────────────────────────────────────────┘
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Branch                                        [ docs/planning          ] │
 │ Created and pushed if origin doesn't have it.                            │
 └──────────────────────────────────────────────────────────────────────────┘
```

**Not set up yet:** the Sync card is replaced by an empty state ("This
project has no docs yet" / "Choose where they live, then set them up." /
Primary **Set up docs**), Storage stays editable as the draft, and nothing
writes until Set up docs (unchanged behavior).

| Setting | Section | Pattern | Control |
|---|---|---|---|
| Hub sync status (read-only) + Sync now / Set up docs | Sync | Status row | Status dot + button |
| `docs.sync` | Sync | Inline | Switch (auto = on) |
| `docs.source` | Storage | Stacked | Option list |
| `docs.branch` / `docs.path` | Storage | Inline | Text field, mono |

| Before | After | Why |
|---|---|---|
| Documentation (18) | Documentation (Title) | |
| Where this project's docs live (its plans, designs and decisions), and whether Shelbi syncs them on its own. **shared** | Plans, designs and decisions everyone on the project shares. | Defines "docs" once; the sections say the rest. |
| Status | Sync (section) | |
| Synced / Syncing / Changes waiting to sync / Offline / 1 file held for a conflict / {n} files held for a conflict / Sync failed: {detail}, suffixes " · {age}", " · Paused", " · Manual" **shared** | unchanged, after a tone dot | Already good. |
| At {root} **shared** | {branch or folder}, at {root} (root middle-truncated) | |
| Pull request: {pr} **shared** | Pull request #{n} (link) | |
| Setting up… / Syncing… / Checking… / Couldn't reach the hub: {e} **shared** | unchanged (in the status row); the hub error as a callout | |
| Not set up yet / Not set up. This project has no docs yet. **shared** | Empty state "This project has no docs yet" / "Choose where they live, then set them up." | |
| Sync now / Set up docs | unchanged | |
| Auto-sync | Auto-sync | |
| Commit a few seconds after each change, and pull and push on a timer. Off, the docs sync on Sync now only. **shared** | Commits after each change and syncs on a timer. Off, only Sync now syncs. | |
| Source | Storage (section) | |
| Orphan branch / Repo folder **shared** | unchanged | |
| A branch of its own, with no history shared with the code, that the hub checks out beside the repo. **shared** | A branch with no history shared with the code, checked out beside the repo. | "The hub" is internal. |
| A folder of the main repo. Edits are committed to one rolling pull request. **shared** | A folder of the main repo. Edits go to one rolling pull request. | |
| Branch / Folder **shared** | unchanged | |
| The orphan branch the docs live on. Created (and pushed) if origin doesn't have it. **shared** | Created and pushed if origin doesn't have it. | The first sentence restates the label. |
| The folder, relative to the repo's root. **shared** | Relative to the repo's root. | |
| docs.branch `{b}`: … / docs.path `{p}`: … (wrapping) **shared** | The message alone, sentence-cased, under the field | The field already names it. |
| The project's docs: block doesn't read ({e}). A change here replaces it. | Callout (warning): "The docs settings don't read, so a change here replaces them." + {e} | |
| Saving… / Saved to {path} / {error} **shared** | Header indicator / callout | |

### Agents (project)

```
 My project                                                    ✓ Saved   ⋯
 Agents                                                     [+ New agent]
 Roles, instructions and skills for this project's agents.

 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Agent ↓                        Runner         Statuses             Skills│
 │ Orchestrator  Customized       Claude Code    ◌ Backlog  ○ To do  +1   0 │
 │ Coordinates the board and d…   Recommended                               │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ Developer                      Claude Code    ◐ In progress        3 ✎ ⋮ │
 │ Implements tasks on an isol…   Recommended                               │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ QA                             Codex          None                     0 │
 │ Verifies changes against ac…                                             │
 └──────────────────────────────────────────────────────────────────────────┘
 Assign agents to statuses in Workflows.

 Shared instructions                                    [✎ Edit instructions]
 Included before every agent's own instructions.
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ You are working on Shelbi, an agent orchestrator built with Rust.        │  (flat preview,
 │ Keep changes focused on the assigned task. …                             │   8 lines, fades
 └──────────────────────────────────────────────────────────────────────────┘   at the bottom)
 Changes apply to new agent sessions.
```

- The table drops the page-level header row's separate "Agents" section
  title: the page title is the section's.
- The divider between the two sections goes (whitespace, principle 2).
- "Recommended" under the runner shows only when the agent's runner is
  its recommended one (today's rule); otherwise the secondary line is
  empty.
- Delete and Reset confirm in a dialog (see Destructive actions). The
  inline row confirm goes away.
- While editing shared instructions, the preview becomes the textarea
  (360 tall, mono) and the section action becomes Cancel + Save (unchanged
  behavior).

| Setting / data | Where | Control |
|---|---|---|
| Agents (`agents/<name>/`) | Agents table | Table, editor on click |
| New agent / Duplicate (draft name) | Table draft row | Text field |
| Edit YAML / Reset to default / Delete | Row ⋮ | Menu + confirm dialog |
| `agents/_shared/preamble.md` | Shared instructions | Flat preview, textarea in edit |

| Before | After | Why |
|---|---|---|
| Agents (18) | Agents (Title) | |
| Configure the roles, instructions, and skills agents use in this project. **shared** | Roles, instructions and skills for this project's agents. | "Configure" is implied by Settings. |
| New agent | New agent | |
| Agent / Preferred runner / Workflow statuses / Skills | Agent / Runner / Statuses / Skills | Shorter headings; same meaning in context. |
| Customized | Customized | |
| Project default (runner) | Project default | |
| Recommended | Recommended | |
| Not assigned | None | One word for absence. |
| In {workflows} (status tooltip) | In {workflows} | |
| Edit agent (tooltip), ⋮ (no tooltip) | Edit agent, More | Every icon button has a tooltip. |
| Edit YAML / Duplicate / Reset to default / Delete | Edit YAML / Duplicate / Reset to default / Delete agent | The destructive item names its object. |
| Only the agents Shelbi ships have a default to reset to. / Already the shipped default. | Only agents Shelbi ships can be reset. / Already the default. | |
| Reset {name} to the shipped default? Its instructions, agent.yaml and skills go back to what Shelbi ships, and your changes to them are lost. **shared** | Dialog: "Reset {name}?" / "Its instructions, settings and skills go back to what Shelbi ships. Your changes are lost." / Cancel, Reset agent | |
| Delete {name}? Its directory, with its instructions and skills, is removed. **shared** | Dialog: "Delete {name}?" / "Its instructions and skills are deleted. This can't be undone." / Cancel, Delete agent | Matches the agent editor's existing copy. |
| Can't be edited here: {error} | Can't be edited here: {error} | |
| Agent name (placeholder) | Agent name | |
| Enter to create, Esc to cancel. / Duplicate of {from}. Enter to create, Esc to cancel. | ↵ esc caps in the field / secondary line "Duplicate of {from}" | |
| An agent named `{name}` already exists | An agent named `{name}` already exists. | |
| Assign agents to workflow statuses in [Workflows]. Runner and model preferences can be changed for each role. | Assign agents to statuses in [Workflows]. | The second sentence describes the editor, which you reach by clicking. |
| Shared instructions | Shared instructions | |
| Project context included before every agent's own instructions. **shared** | Included before every agent's own instructions. | |
| Edit instructions / Cancel / Save | unchanged | |
| No shared instructions yet. | Empty state: "No shared instructions" / "Add context every agent should know about this project." / Edit instructions | |
| Changes apply to new agent sessions. Existing sessions keep their current instructions. | Changes apply to new agent sessions. | The second sentence is the first one's consequence. |
| Couldn't read the agents: {e} | Callout + Retry | |
| The save dropped these comments: … | Warning callout "Saving dropped some YAML comments." + the list | |
| Couldn't find agent.yaml. / Couldn't open agent.yaml: {e} | Callouts | |
| (headings only while loading) | Skeleton rows | |

### Agent editor

A full-window editor, kept. It adopts the scaffold's type and rows inside
its own two-column layout.

```
 ←  Developer  Customized                       Discard changes [Save changes] ⋮
 ─────────────────────────────────────────────────────────────────────────────────
     ┌──────── max 1040, centered ───────────────────────────────────────────┐
     │ Name                                    Description                    │
     │ [ developer        ]                    [ Implements tasks on an iso… ]│
     │                                                                        │
     │ Instructions                       Markdown   │  Runner                │
     │ How this agent approaches a task and when     │  ┌──────────────────┐  │
     │ it's done.                                    │  │ Runner   [Claude⇅]│  │
     │ ┌───────────────────────────────────────────┐ │  │ Model    [Def.  ⇅]│  │
     │ │ mono textarea, 410 tall                   │ │  │ Effort   [Def.  ⇅]│  │
     │ └───────────────────────────────────────────┘ │  │ Permissions[Pr.⇅]│  │
     │ Shared instructions come first.               │  └──────────────────┘  │
     │                                               │  Model and effort apply│
     │ Skills  3                       [+ Add skill] │  to Claude Code.       │
     │ ┌───────────────────────────────────────────┐ │                        │
     │ │ release-notes                       ✎ 🗑  │ │  Assignments           │
     │ │ When the agent writes release notes       │ │  ┌──────────────────┐  │
     │ └───────────────────────────────────────────┘ │  │ task / In progr.›│  │
     │                                               │  └──────────────────┘  │
     │                                               │  Manage in Workflows.  │
     └────────────────────────────────────────────────────────────────────────┘
       Changes apply to new agent sessions.
```

- The content gets a max width (1040, the right column 360) so it stops
  stretching on wide windows; today it spans the window.
- Runner preferences become a card of inline rows with label-left
  selects (each 180), which reads faster than four stacked pickers.
- Skills is the table component (`Skills` row in the table list).
- Dialogs (Leave, Delete, Conflict) take the shared dialog shape.

| Before | After | Why |
|---|---|---|
| Back to Agents (tooltip) | Back to Agents | |
| Default / Customized (badge) | unchanged | |
| Discard changes / Save changes / Saving… | unchanged | |
| ⋮: Edit YAML, Edit instructions.md, Duplicate, Reset to default, Delete | Edit YAML, Open instructions.md, Duplicate, Reset to default, Delete agent | "Open" matches the other file items. |
| Name / Description / "What this agent does" | unchanged | |
| Instructions / Markdown | unchanged | |
| Define how this agent approaches a task and when its work is complete. **shared** | How this agent approaches a task and when it's done. | |
| [Shared project instructions] are included before these instructions. | [Shared instructions] come first. | |
| Skills / Add skill | unchanged | |
| Open SKILL.md in your editor / Remove skill | Open SKILL.md / Remove skill | |
| No skills added / Add reusable instructions for tasks this agent performs often. | No skills / Skills are reusable instructions for tasks this agent does often. | |
| Add skill form: Name ("release-notes"), Description ("When the agent should use this skill"), Instructions, Import…, Cancel, Add skill; Import tooltip "Copy a skill folder (with its SKILL.md) or a .md file" | unchanged, in the dialog field style | Already plain. |
| Runner preferences | Runner | |
| Choose the runner and defaults recommended for this role. **shared** | (cut) | Restates the section. |
| Preferred runner / Model / Reasoning effort / Permissions | Runner / Model / Effort / Permissions | Fit an inline row; tooltips keep the long names. |
| Project default, Use runner default, Custom model…, Low/Medium/High/Max, Use project settings, Plan/Default/Auto/Accept edits/Bypass permissions | unchanged | |
| {Runner} runners take no model or reasoning effort. **shared** | {Runner} takes no model or effort. | |
| …Model and effort apply to {runner}. Project settings can override these preferences. **shared** | Model and effort apply to {runner}. A project's settings can override them. | |
| Workflow assignments | Assignments | |
| This agent runs when a task enters the assigned status. **shared** | Runs when a task enters one of these statuses. | |
| Open the {wf} workflow (tooltip) | unchanged | |
| Not assigned to any workflow status. | Empty: "Not assigned" / "Assign agents to statuses in Workflows." | |
| Manage assignments in [Workflows]. | Manage in [Workflows]. | |
| Changes apply to new agent sessions. Existing sessions keep their current instructions and settings. | Changes apply to new agent sessions. | |
| Save changes to {name}? / Your edits to this agent haven't been saved. / Cancel, Discard, Save | Save changes to {name}? / Your edits haven't been saved. / Cancel, Don't save, Save | "Don't save" is the macOS verb for discard. |
| Delete {name}? / Its instructions and skills are deleted with it. This can't be undone. / Cancel, Delete | … / Cancel, Delete agent | |
| Loading… | Skeleton | |

### Workspaces (project)

```
 My project                                                    ✓ Saved   ⋯
 Workspaces                                             [+ New workspace]
 Where agents work: a worktree each, on this Mac or another machine.

 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Workspace ↑                         Machine        Tags            Slot  │
 │ alpha                               This Mac       rust  gpu         0   │
 │ ~/Workspaces/shelbi/…/wt/alpha      Local                                │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ delta                               devbox         rust             2 ✎ ⋮│
 │ /home/john/…/wt/delta               SSH                                  │
 └──────────────────────────────────────────────────────────────────────────┘
 Tags let workflows route tasks to the right workspace.

 Machines                                                  [+ Add machine]
 Remote machines connect over SSH with your SSH config.
 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Machine                  Directory                     Workspaces  Status│
 │ This Mac                 ~/Workspaces/shelbi                     3 ● Local│
 │ devbox                   /home/john/shelbi                       1 ● Reachable
 │ devbox.tail…             (mono host as secondary line)                   │
 └──────────────────────────────────────────────────────────────────────────┘
```

- The machines list becomes the table component (headings, aligned
  columns, the status as a dot + label, the reason for Unreachable as the
  secondary line in `error`).
- Tags render as pills; an inherited tag's pill is outlined (1px `divider`,
  no fill) with the tooltip "From {machine}".
- The workspace and machine dialogs share one dialog shape: 560 wide, 32
  padding, Heading title, `Base` `muted` description, fields stacked with
  `BaseMedium` labels and `Small` `muted` helpers, 20 between fields, the
  footer's destructive action left and Cancel + primary right, the shadow
  on (today the workspace dialog has none).

| Setting / data | Where | Control |
|---|---|---|
| Workspace pool (`workspaces:`) | Workspaces table | Table; dialog on click |
| Name, Machine, Tags, Worktree location (read-only), Slot | Workspace dialog | Text, Select, Text, Path (read-only), Number |
| Remove workspace | Row ⋮ and dialog footer | Confirm dialog |
| Machines (`machines:`) | Machines table | Table; dialog on click |
| Name, SSH host, Project directory, Machine tags, readiness check, Install CLI | Machine dialog | Text, Text mono, Path (Choose… locally), Text, Check panel |

| Before | After | Why |
|---|---|---|
| Workspaces | Workspaces (Title) | |
| Give agents their own place to work, on this Mac or another machine. | Where agents work: a worktree each, on this Mac or another machine. | Says what a workspace is. |
| New workspace | New workspace | |
| Workspace / Machine / Tags / Slot | unchanged | |
| Local / SSH / Not declared (machine kind) | Local / SSH / Not declared | |
| No tags | None | |
| From {machine} (tooltip) | unchanged | |
| Set for this workspace / Automatic: its place among {machine}'s workspaces, from 0 **shared** | Set for this workspace / Automatic | The rule is an implementation detail. |
| Edit workspace / More (tooltips, aria "Edit {name}") | unchanged | |
| ⋮: Edit workspace, Remove workspace… | ⋮: Remove workspace… | Edit is the row click and the pencil; not repeated in the menu. |
| Loading workspaces… | Skeleton rows | |
| No workspaces yet. New workspace adds one. | Empty: "No workspaces yet" / "Workspaces give each agent its own worktree." / New workspace | |
| Couldn't read this project's workspaces + {e} + Retry / Couldn't read the workspaces again: {e} | Callout "Couldn't read this project's workspaces." + {e} + Retry | |
| Each workspace has its own worktree. Tags help Shelbi route tasks to the right workspace. | Tags let workflows route tasks to the right workspace. | The first sentence moved into the description. |
| Machines / Choose where this project's workspaces run. / Add machine | Machines / Remote machines connect over SSH with your SSH config. / Add machine | The old helper restated the title; the footnote was the useful line. |
| Remote machines connect over SSH using your existing SSH configuration. | (moved up as the description) | |
| N workspaces | Workspaces column, number | |
| Local / Checking… / Reachable / Unreachable **shared** | unchanged, with a dot | |
| SSH reached it. This doesn't check the Shelbi CLI, Git, or the project there. (tooltip) **shared** | unchanged | Prevents a real misreading. |
| Configure | ✎ (tooltip "Configure machine") | Same action as the row click. |
| **Workspace dialog** | | |
| New workspace / Add a workspace so another agent can work in parallel. **shared** | New workspace / Another agent can work in parallel in it. | |
| Edit workspace / Configure where {name} runs and how Shelbi assigns work to it. **shared** | Edit {name} / Where it runs and which work it gets. | The name in the title. |
| Name / Machine / "Choose a machine" | unchanged | |
| This Mac / SSH · {host} · {status} | unchanged | |
| Tags / "Optional tags" | Tags / "None" | |
| Tags help workflows find a workspace with the right capabilities. **shared** | Workflows use tags to pick a workspace. | |
| It also gets {tags} from {machine}. Change those in the machine's settings. **shared** | Also gets {tags} from {machine}. | The second sentence is obvious once you see where they come from. |
| Worktree location / Determined by the machine's project directory and workspace name. **shared** | Worktree / Set by the machine's directory and the name. | |
| Saving creates the worktree on {new} and then removes the one on {old}. Shelbi checks first that {name} has no active task or unpushed work. **shared** | unchanged | A consequence the user must know. |
| Saving moves the worktree here, keeping its files. … **shared** | unchanged | |
| Slot (optional) / "Automatic (N)" / Used by workflows for per-workspace ports. Leave empty for automatic numbering. **shared** | Slot / "Automatic (N)" / For per-workspace ports in workflows. | The placeholder says "automatic". |
| Enter a name for the workspace. **shared** | Name the workspace. | |
| Remove workspace / Cancel / Create workspace / Save changes | unchanged | |
| Remove {name}? / Shelbi stops {name}'s session, deletes its worktree at {path} on {machine}, and removes {name} from this project. Its branches stay in the repository. If {name} has an active task, or work in its worktree that isn't committed and pushed, Shelbi won't remove it. **shared** | Remove {name}? / Its session stops and its worktree at {path} on {machine} is deleted. Branches stay in the repository. / Shelbi won't remove it while it has an active task or unpushed work. | Two short paragraphs instead of one long one. |
| {ws} is working on {task}. Finish or stop that task first; nothing was removed. / {error}. Nothing was removed. **shared** | unchanged | |
| **Machine dialog** | | |
| Add machine / Connect another machine to run workspaces over SSH. **shared** | Add machine / Run workspaces on another machine over SSH. | |
| Configure machine / {name} runs N workspaces for this project. **shared** | Configure {name} / Runs N workspaces for this project. | |
| Name ("Machine name") / SSH host ("Hostname or SSH alias") | unchanged | |
| Use a hostname or an alias from your SSH config. Your existing SSH keys and settings are observed. **shared** | Uses your SSH config and keys. | The placeholder already says "hostname or alias". |
| Project directory ("Path on the machine") / The root project directory on this machine. **shared** | Project directory / "Path on the machine" / (helper cut) | Restates the label. |
| Choose… | unchanged | |
| Machine tags ("Comma-separated tags") / Inherited by every workspace on this machine. **shared** | Tags / "Comma-separated" / Every workspace on it gets these. | |
| Not checked yet / Test the connection to check SSH, the Shelbi CLI, Git, and the project directory. **shared** | Not checked / Checks SSH, the Shelbi CLI, Git and the directory. | |
| Checking… / Connecting to {host} over SSH. / Installing the Shelbi CLI… **shared** | unchanged | |
| The 13 result titles and details **shared** | unchanged | Already short and specific. |
| Install CLI / Test connection / Test again | unchanged | |
| Enter the SSH host to test. / `x` isn't a host SSH can connect to. / Enter the project's directory on the machine to test it. / `x` isn't an absolute path. Write the remote home directory out in full. **shared** | unchanged | |
| Shelbi checks the remote CLI and offers to install a compatible version when needed. | (cut) | The Install CLI button appears exactly when that's true. |
| Add machine / Save changes / Cancel | unchanged | |
| {m}. Cancel and open the machine again to see the change. **shared** | unchanged | |

### Workflows (project)

```
 My project                                                    ✓ Saved   ⋯
 Workflows                                               [+ New workflow]
 The statuses, agents and transitions for each kind of work.

 ┌──────────────────────────────────────────────────────────────────────────┐
 │ Workflow ↑                                       Statuses   Transitions  │
 │ task  Default                                           6             5  │
 │ The standard path from backlog to done.                                  │
 │╶────────────────────────────────────────────────────────────────────────╴│
 │ subtask                                                 4          3 ✎ ⋮ │
 │ A piece of a larger task.                                                │
 └──────────────────────────────────────────────────────────────────────────┘

 Statuses                                       [Edit YAML] [+ New status]
 Every workflow picks from these. Renaming keeps the ID.
 ┌──────────────────────────────────────────────────────────────────────────┐
 │    Name                   ID               Category        Used in       │
 │ ≡ ◌ Backlog               backlog          ◌ Backlog       task  subtask │
 │ ≡ ○ To do                 todo             ○ Ready  ⇅      task       🗑 │  ← hovered: quiet
 │                                                                          │    controls show
 └──────────────────────────────────────────────────────────────────────────┘
   ┌─ ◒ Backlog   Waiting to be triaged.     ◑ Handoff  Waiting for another… ┐  (legend, flat,
   │  ○ Ready     Ready for the owner…       ● Done     Accepted or shipped. │   2 columns,
   └─ ◐ Active    Work is in progress.       ⊘ Archived Closed without ship… ┘   no frame)
```

- Linear-managed: the callout ("Statuses are managed by Linear …") sits
  between the section head and the table; Edit YAML and New status give
  way to Sync now (unchanged behavior).
- Name and Category use the quiet variant: plain text and a glyph at
  rest, the field and the Select on hover or focus (rename on Return or
  blur, as today).
- Delete workflow confirms (Decision 2), using the shared
  `confirmation()` copy.
- The legend gets a `BaseSemibold` "Categories" mini-heading and becomes a
  real two-column grid with the glyphs (today: text only).

| Before | After | Why |
|---|---|---|
| Workflows / Configure the statuses, agents, and transitions for each kind of work. | Workflows / The statuses, agents and transitions for each kind of work. | |
| New workflow | New workflow | |
| Workflow / Statuses / Transitions | unchanged | |
| Default (badge) | unchanged | |
| Edit workflow (tooltip) | unchanged; ⋮ gets "More" | |
| Edit YAML / Duplicate / Set as default / Delete | … / Delete workflow | |
| Already the default / The default workflow can't be deleted. Make another the default first. / The only workflow can't be deleted. | unchanged | |
| (no confirm) | Dialog from `workflows::confirmation()`: "Delete {name}?" + its text / Cancel, Delete workflow | Decision 2. |
| Workflow name / hints | as Agents' draft row | |
| Statuses **shared** | Statuses | |
| Work transitions through statuses in workflows. Configure the statuses, agents, and transitions for each kind of work. **shared** | Every workflow picks from these. Renaming keeps the ID. | The old second sentence repeated the page description; the rename note moves up from below the table. |
| Edit YAML / New status / Sync now / Syncing… | unchanged | |
| Statuses are managed by Linear (team X). Rename, reorder, add or remove them in Linear; Shelbi syncs automatically. Each status's category is still yours to set. **shared** | Callout: "Linear manages these statuses (team X)." / "Rename, reorder, add or remove them in Linear. Categories are still yours to set." | |
| Synced: … / Nothing to sync: the project isn't on Linear. / Couldn't sync the statuses: … **shared** | unchanged, as callouts | |
| Name / ID / Category / Used in | unchanged | |
| Backlog/Ready/Active/Handoff/Done/Archived | unchanged | |
| Delete status / Used in X. Remove it from them first. / Delete it in Linear. | unchanged | |
| Status name / Enter to add, Esc to cancel. | Status name / ↵ esc caps | |
| Renaming a status keeps its ID, so existing workflow references stay intact. | (moved into the section description) | |
| Status categories | Categories | |
| The six category descriptions **shared** | unchanged | Already one line each. |
| Couldn't read the workflows: {e} / Couldn't write statuses.yaml: … / Couldn't find {name}.yaml. | Callouts | |

### Workflow editor (Form and Builder)

Both are full-window editors with today's titlebar, kept. The Form adopts
the page scaffold inside: a centered 960 column (wider than pages, because
its tables have six columns), `Title`-less (the titlebar holds the name),
sections at 40, the Statuses and Transitions tables on the table
component (no sort: their order is the workflow's). The Builder keeps its
canvas; its toolbar buttons drop to Small to match the Form, and its
inspector panel uses the inline row pattern at 320 wide (label above
control, since the panel is narrow: the stacked pattern).

```
 ←  task  Default            [ Builder │ Form ]       Discard changes [Save changes] ⋮
 ─────────────────────────────────────────────────────────────────────────────────────
          Details
          ┌──────────────────────────────────────────────────────────────────┐
          │ Name                                       [ task              ] │
          │ Description                                [ The standard path…] │
          │ Initial status                             [ ◌ Backlog       ⇅ ] │
          └──────────────────────────────────────────────────────────────────┘

          Statuses  6                        [Manage statuses] [+ Add status]
          ┌──────────────────────────────────────────────────────────────────┐
          │    Status            Owner        Agent          Workspace tags  │
          │ ≡ ◌ Backlog          [User   ⇅]   [None      ⇅]  [Any         ]  │
          │      Backlog                                                     │
          └──────────────────────────────────────────────────────────────────┘
          Owner applies when Zen is off. Tags limit which workspaces qualify.

          Transitions  5                                    [+ Add transition]
          Actions run in order when a task moves between these statuses.
          ┌──────────────────────────────────────────────────────────────────┐
          │ From              To                Actions                      │
          │ [In progress ⇅] → [Review     ⇅]    (Push branch)(Open PR) +  ⋯ 🗑│
          └──────────────────────────────────────────────────────────────────┘

          Git / Review / Automation   (cards of inline rows, as below)

          Danger zone
          ┌──────────────────────────────────────────────────────────────────┐
          │ Delete workflow                                  [Delete workflow]│
          │ The default workflow can't be deleted.  (when blocked)           │
          └──────────────────────────────────────────────────────────────────┘
```

| Before | After | Why |
|---|---|---|
| (identity fields, no section) | Details | Every group has a heading. |
| Name / Description ("What this workflow is for") / Initial status | unchanged | |
| Statuses / Manage project statuses / Add status | Statuses / Manage statuses / Add status | |
| Every project status is in this workflow. Manage project statuses adds more. **shared** | Every project status is already here. | The button is right there. |
| Status / Owner / Agent / Workspace tags / "Any workspace" | … / "Any" | |
| User / Agent / None | unchanged | |
| Remove from this workflow / A workflow needs at least one status | unchanged | |
| Owner applies when Zen is off. Agent selects automation; tags limit eligible workspaces. | Owner applies when Zen is off. Tags limit which workspaces qualify. | "Agent selects automation" restates the column. |
| Transitions / Add transition / Run these actions in order when a task moves between statuses. Other moves have no actions. | Transitions / Add transition / Actions run in order when a task moves between these statuses. | The second sentence is implied. |
| From / To / Actions / Details / Delete transition / Add an action | unchanged | |
| Push branch, Open PR, Merge, Close PR, Delete branch, Restack, Run earlier, Run later, Remove | unchanged | |
| Target branch ("The workflow's base branch") / URL ("http://localhost:$PORT") | unchanged | |
| Commands run in order, in the task's worktree, after the other actions. The task must be assigned to a workspace: on an unassigned task the move fails. | Commands run in order in the task's worktree, after the other actions. The task must have a workspace, or the move fails. | |
| A shell command / Add command / Ready check ("Polled until it exits 0") / Ready timeout (seconds) ("90") / Done | … / Ready timeout ("90", "sec" in field) | |
| Git: Base branch / Branch name / Merge strategy (Squash, Merge, Rebase) / Use these settings when creating and merging branches for this workflow. | Git: unchanged labels; footnote cut | The section title says it. |
| Review mode: Diff only / Run the branch (+ each help) / Serve command / URL / Setup / Ready check / Working directory | unchanged; option list for the mode | |
| Enter the command that starts the server, or choose Diff only. | unchanged | |
| Zen settings: Use project settings ("Inherit checks, CI timeout, and protected paths from this project.") / Custom | unchanged, option list | |
| Required task fields ("None") / Require these fields before a task can use this workflow. | Required fields / "None" / Tasks need these before they can use this workflow. | |
| Delete workflow (Danger button) | Danger zone section + confirm dialog | Decision 2. |
| Save changes to {name}? / Your edits to this workflow haven't been saved. / Cancel, Discard, Save | … / Your edits haven't been saved. / Cancel, Don't save, Save | |
| Builder: Add status / Add transition (Base) | Small | Match the Form. |
| Hover over a status, then drag a handle to add a transition. / Choose a destination for the new transition. | Drag from a status's handle to add a transition. / Choose where the transition goes. | |
| Fit / {N}% | unchanged | |
| Inspector: Status, Transition, Draw transition, New transition; Category, Owner, Agent, Workspace tags ("Only workspaces with these tags."), Set as initial, Outgoing transitions ("None yet. Click or drop on a status."), Remove from workflow, Actions ("Run in this order when a task moves from X to Y."), Add action, Delete transition, "Transition added. Save changes to apply it to this project." | unchanged except: "Only workspaces with these tags." → (cut, placeholder "Any"); "Transition added. Save changes to apply it to this project." → "Added. Save changes to keep it." | |

## Every setting, mapped

Each line is a setting or action that exists today, where it lands, and
its control. "Same" in the last column means the same field, file and
save behavior. A reviewer of each page chunk checks its lines off.

### Global: `~/.shelbi/config.yaml`

- [ ] `theme` → General ▸ Appearance ▸ Theme · Segmented · Same (on change)
- [ ] `desktop.contrast` → General ▸ Appearance ▸ Contrast · Slider · Same (live, saves on release)
- [ ] `desktop.window_opacity` → General ▸ Appearance ▸ Window transparency · Slider · Same
- [ ] `desktop.window_blur` → General ▸ Appearance ▸ Background blur · Slider · Same (shown only where adjustable)
- [ ] `desktop.app_icon` → General ▸ Appearance ▸ App icon · Icon tiles · Same
- [ ] `desktop.cli_path` → General ▸ Tools ▸ Shelbi CLI · Path field + Choose… + reset · Same (next launch)
- [ ] `editor` → General ▸ Tools ▸ Editor · Select (ToolSelect menu, incl. Browse… and Other command…) · Same (single-key write, pending until it lands)
- [ ] `diff_tool` → General ▸ Tools ▸ Diff tool · Select · Same
- [ ] `desktop.notifications.workspace_blocked` → General ▸ Notifications ▸ A workspace needs you · **Switch** (was checkbox) · Same
- [ ] `desktop.notifications.review_ready` → General ▸ Notifications ▸ A task is ready for review · Switch · Same
- [ ] `desktop.notifications.orchestrator_waiting` → General ▸ Notifications ▸ The orchestrator has a question · Switch · Same
- [ ] `desktop.terminal_font_family` → Terminal ▸ Font ▸ Family · Font Select · Same (default not written)
- [ ] `desktop.terminal_font_size` → Terminal ▸ Font ▸ Size · Stepper · Same (8-32 via UI, ↑↓, commit on Return/blur)
- [ ] `desktop.option_as_meta` (macOS) → Terminal ▸ Behavior ▸ Option key · **Select** (was segmented) · Same values
- [ ] `desktop.terminal_scrollbar` → Terminal ▸ Behavior ▸ Scrollbar · Segmented · Same
- [ ] `desktop.terminal_colors` (16 slots) → Terminal ▸ Colors table · Color fields · Same (valid hex saves at once; theme-equal not written)
- [ ] Reset ANSI colors → Terminal ▸ Colors section action "Reset colors" · Same

### Global: `~/.shelbi/keys.yaml`

- [ ] Every context's bindings → Keybindings ▸ one table per context · Chord recorder · Same (writes on capture)
- [ ] Add a shortcut / Reset to default (per action) → row actions, inside the row · Same
- [ ] Conflict "press again to move it" → row secondary line · Same
- [ ] Search, context filter → sticky toolbar · Same
- [ ] Reset all → header button · Same (no confirm, as today)
- [ ] Open keys.yaml (creates a stub when missing) → header ⋯ · Same
- [ ] App (built-in) shortcuts, read-only → App table · Same

### Project YAML (or `local.yaml` where it applies today)

- [ ] `name` (removes legacy `display_name`) → Properties ▸ Project ▸ Name · Text · Same (commit on Return/blur, validated)
- [ ] `github_url` → Properties ▸ Project ▸ Repository · Text mono · Same
- [ ] `default_branch` → Properties ▸ Project ▸ Default branch · Text mono · Same
- [ ] `default_workflow` → Properties ▸ Project ▸ Default workflow · Select · Same
- [ ] `workspace_poll_interval_secs` → Properties ▸ Polling ▸ Check workspaces every · Number · Same (1-3600)
- [ ] `github_reconcile_interval_secs` → Properties ▸ Polling ▸ Check GitHub for merged pull requests every · Number · Same (0 or 60-86400)
- [ ] `editor:` in the project YAML stays untouched by Properties' saves · Same
- [ ] `orchestrator.awareness` → Orchestrator ▸ Event delivery · Option list · Same (pending until written; reverts on failure)
- [ ] Restart orchestrator → Orchestrator ▸ Event delivery footnote action · Same
- [ ] `issue_tracker.backend` → Issues ▸ Tracker · Option cards · Same (draft until the form bar's action)
- [ ] `issue_tracker.github.repo` → Issues ▸ Connection ▸ Repository · Text mono · Same (Return runs Connect)
- [ ] Linear API key (machine store, not YAML) → Issues ▸ Connection ▸ Account · Status / masked field + Verify · Same
- [ ] `issue_tracker.linear.team` → Issues ▸ Connection ▸ Team · Select · Same
- [ ] `issue_tracker.linear.project` / `.label` / `.assignee` → Issues ▸ Connection · three Selects · Same
- [ ] `issue_tracker.agent_rules.require_review` → Issues ▸ Agent rules · **Switch** (was checkbox) · Same (draft until Save)
- [ ] `issue_tracker.agent_rules.assigned_only` → Issues ▸ Agent rules · Switch · Same
- [ ] Save / Connect / Use local board / Cancel / Switch anyway (one `TrackerService` operation; Linear syncs statuses) → Issues form bar · Same
- [ ] `docs.source` → Documentation ▸ Storage · Option list · Same
- [ ] `docs.branch` / `docs.path` → Documentation ▸ Storage · Text mono · Same
- [ ] `docs.sync` → Documentation ▸ Sync ▸ Auto-sync · **Switch** (was checkbox) · Same
- [ ] Sync now / Set up docs (draft until set up) → Documentation ▸ Sync / empty state · Same
- [ ] `workspaces:` entries (name, machine, tags, slot; worktree derived) → Workspaces table + workspace dialog · Same (create, edit, move, remove with refusals)
- [ ] Remove workspace → row ⋮ and dialog · Same (confirm dialog, as today)
- [ ] `machines:` entries (name, SSH host, project directory, tags) → Machines table + machine dialog · Same
- [ ] Test connection / Install CLI → machine dialog's check panel · Same
- [ ] Reachability probe (250ms polling) → Machines table Status column · Same

### Agents: `agents/<name>/` and `agents/_shared/preamble.md`

- [ ] Agent list (shipped order, then yours by name) → Agents table · Same order by default; sort is view-only
- [ ] New agent / Duplicate (`-copy`, `-copy-2` suggestions) → draft row at the table's top · Same
- [ ] Edit YAML (far editor on a remote project) → row ⋮, editor ⋮ · Same
- [ ] Reset to default → row ⋮, editor ⋮ · Same, confirm moves from inline to dialog
- [ ] Delete → row ⋮, editor ⋮ · Same, confirm moves from inline to dialog
- [ ] Name, description → agent editor · Same (rename guard kept)
- [ ] `instructions.md` → agent editor ▸ Instructions · Same
- [ ] Skills (add with Import…, open SKILL.md, remove) → agent editor ▸ Skills table · Same
- [ ] Runner, model (incl. Custom model…), effort, permissions (`agent.yaml`) → agent editor ▸ Runner card · Same
- [ ] Workflow assignments (read-only, links) → agent editor ▸ Assignments · Same
- [ ] Save / Discard / leave prompt / conflict prompt → agent editor titlebar and dialogs · Same
- [ ] `_shared/preamble.md` → Agents ▸ Shared instructions · Same (Edit, Cancel, Save)

### Workflows: `workflows/<name>.yaml` and `workflows/statuses.yaml`

- [ ] Workflow list → Workflows table · Same
- [ ] New workflow / Duplicate / Edit YAML / Set as default → row ⋮ and draft row · Same
- [ ] Delete workflow (blocked for the default and the only one) → row ⋮, editor ⋮, editor Danger zone · Same, **plus a confirm** (Decision 2)
- [ ] Status catalog: name (inline rename on Return/blur), ID (generated, read-only), category, order (drag), delete (blocked when used or Linear-managed) → Statuses table · Same
- [ ] New status / Edit YAML / Sync now (Linear-managed) → Statuses section actions · Same
- [ ] Workflow editor Form: name, description, initial status, statuses (owner, agent, tags, order, remove), transitions (from, to, actions and their order, details: target branch, URL, run script commands, ready check, ready timeout), Git (base branch, branch name, merge strategy), Review (mode, serve command, URL, setup, ready check, working directory), Automation (Zen settings, required fields) → Form sections · Same
- [ ] Workflow Builder: canvas, statuses, transitions, inspector, fit, zoom → Builder · Same
- [ ] Save / Discard / leave prompt → editor titlebar · Same

Nothing in this list is dropped. Two controls change type (checkboxes to
switches, Option key's segments to a Select), one action gains a confirm
(Delete workflow), and two menu entries are added (Open {file}, Guided
setup…).

## Shared model and TUI impact

**`SECTIONS`, `SettingsPage`, `PageSet`, `SettingsNav`, shortcuts:
unchanged.** No TUI navigation changes.

What does touch `shelbi-app` (and so the TUI):

1. **Copy constants.** Strings marked **shared** in the copy tables live in
   `crates/shelbi-app/src/settings/{general,properties,orchestrator,tracker,docs,agents,agent_editor,workflows,workspaces,workspace_form,machine_form,machine_check}.rs`,
   `crates/shelbi-app/src/new_project.rs` and
   `crates/shelbi-core/src/model.rs` (the agent rules). Recommended: change
   them in place, so both clients speak with one voice. The TUI then shows
   the new copy; its snapshot and copy-pinning tests need the new strings,
   and the TUI's narrower columns get shorter text, which helps it. The
   markers are from a grep while writing this plan; each page chunk
   re-greps its strings before editing. Where the TUI needs different
   wording (a key hint in place of a button), it keeps its own string as it
   does today.
2. **`SaveStatus::message()`** (`settings/general.rs`) and the
   `Saved to {path}` strings in `properties.rs` / `docs.rs` /
   `orchestrator.rs`. The desktop stops calling `message()` for Saved
   (it shows the indicator instead). Recommended: add
   `SaveStatus::is_saved()` / `is_saving()` accessors for the indicator
   and leave `message()` as the TUI's. Additive; no TUI change.
3. **A new module `shelbi_app::settings::table`**: the sort model
   (`SortKey`, `SortDir`, `Sort { key, dir } | Default`, `cycle()`,
   `sorted(rows, key_fn)` with a stable sort that falls back to default
   order). Toolkit-free, unit-tested there, used by the desktop's table
   component. Additive; the TUI may adopt it later.
4. **`workflows::confirmation()`** starts being used by the desktop
   (Decision 2). It already exists; no change.
5. **No new public fields on `shelbi_app::view` models**, so
   `desktop/docs/parity.md` needs no new rows. If a worker finds they
   need one (a sort key on a view model), they add its parity row
   (`crates/shelbi-app/tests/parity_doc.rs` enforces it).

No `CommandKind` is added. No config file, key, default or template
changes, so **no config-upgrade sniffer is needed**.

## Implementation breakdown

Ordered and independently mergeable, each about one worker for 2-4 hours.
Chunks 0-4 are the shared foundation and land first (0, 1 and 3 can run
in parallel; 2 and 4 need 1). Chunks 5-15 are page migrations that run in
parallel once 1-4 are in; their file lists don't overlap. Chunk 16 cleans
up after them.

Every chunk: `cargo build`, `cargo clippy --all-targets -- -D warnings`
and `cargo test` in `desktop/`, plus the root suite when it touches
`shelbi-app`. Each page chunk updates its `--visual-figma` frames
(`settings-*`, `state-*`) and attaches before/after captures to its PR.
The Figma references for Settings stop being the target; `figma-diff.sh`
results for `settings-*` are expected to diverge (note it in each PR).
Keep every `debug_selector` a test uses; add new ones as `settings-…`.

| # | Chunk | Files | Depends on |
|---|---|---|---|
| 0 | **Split `settings.rs`** (pure move, no visual change): General's and Terminal's render code into `views/settings_general.rs` and `views/settings_terminal.rs`, leaving `settings.rs` as the page router. Lets chunks 5 and 6 run in parallel. | `desktop/src/views/settings.rs`, new `settings_general.rs`, `settings_terminal.rs`, `views/mod.rs` | none |
| 1 | **Scaffold**: `views/settings_ui/` with `page()` (column, eyebrow, title, description, header actions, save indicator, ⋯ menu), `section()`, `card()`, `row_inline()`, `row_stacked()`, `footnote()`, `callout()`, `empty_state()`, `skeleton()`, and the layout constants. A test page in `visual_figma` (`state-settings-scaffold`) exercising each. | new `desktop/src/views/settings_ui/{mod,page,section,row,callout,empty}.rs`, `desktop/src/visual_figma.rs` (one new frame fn) | none |
| 2 | **Controls**: Select (trigger + popover menu with groups, search, check, pending spinner) as `elements/select.rs`; Switch row wiring and states; number field with unit; path field with middle truncation (`elements/middle_truncate.rs`); option list (radio cards); color field; chord keycap. Migrate `ToolSelect`'s trigger and `FontPicker` to the Select. | `desktop/src/elements/controls.rs`, new `elements/select.rs`, `elements/middle_truncate.rs`, `elements/option_list.rs`, `views/tool_select.rs`, `views/font_picker.rs`, `theme/style.rs` (menu row shape only) | 1 |
| 3 | **Table component**: `shelbi_app::settings::table` (sort model + tests) and `views/settings_ui/table.rs` (frame, header with sort, typed cells, hover, selection, row actions, keyboard, narrow wrap, loading/empty/failed, draft row). A `state-settings-table` visual frame with every cell type. | new `crates/shelbi-app/src/settings/table.rs`, `crates/shelbi-app/src/settings.rs` (mod line), new `desktop/src/views/settings_ui/table.rs`, `desktop/src/visual_figma.rs` | none (takes 1's layout constants; whichever lands second rebases) |
| 4 | **Save feedback and dialogs**: `SaveStatus` accessors; the header indicator; the shared confirm dialog and form dialog shape (`views/settings_ui/dialog.rs`), the form bar. | `crates/shelbi-app/src/settings/general.rs` (accessors), new `desktop/src/views/settings_ui/{dialog,form_bar}.rs` | 1 |
| 5 | **General** page on the scaffold, its copy. | `views/settings_general.rs`, `views/settings.rs` (router only if needed), `shelbi-app/.../general.rs` (copy) | 0-4 |
| 6 | **Terminal** page: preview on top (sticky), Font / Behavior / Colors. | `views/settings_terminal.rs`, `views/terminal_preview.rs` | 0-4 |
| 7 | **Keybindings**: per-context tables, sticky toolbar, in-row actions, callouts. | `views/keybindings.rs`, `shelbi-app/.../settings/keybindings.rs` (copy only) | 1-4 |
| 8 | **Properties + Orchestrator** (two small pages). | `views/properties.rs`, `views/orchestrator.rs`, `shelbi-app/.../settings/{properties,orchestrator}.rs` (copy) | 1-4 |
| 9 | **Issues**: option cards, Connection card (GitHub, Linear), Agent rules switches, form bar, Guided setup… | `views/issues_settings.rs`, `views/tracker_section.rs`, `views/linear_fields.rs`, `shelbi-app/.../settings/tracker.rs`, `shelbi-app/src/new_project.rs`, `shelbi-core/src/model.rs` (rule copy only) | 1-4 |
| 10 | **Documentation**: Sync first, Storage, empty state for not set up. | `views/docs_settings.rs`, `shelbi-app/.../settings/docs.rs` (copy) | 1-4 |
| 11 | **Agents page**: table, shared instructions, confirm dialogs. Stops importing `workflows.rs`'s table helpers. | `views/agents.rs`, `views/agents_state.rs`, `shelbi-app/.../settings/agents.rs` (copy) | 1-4 |
| 12 | **Agent editor**: max width, Runner card, Skills table, dialogs. | `views/agent_editor.rs`, `shelbi-app/.../settings/agent_editor*` (copy) | 1-4 |
| 13 | **Workspaces**: both tables, the workspace and machine dialogs on the shared dialog shape. | `views/workspaces.rs`, `views/workspace_dialog.rs`, `views/machine_form.rs`, `shelbi-app/.../settings/{workspaces,workspace_form,machine_form,machine_check}.rs` (copy) | 1-4 |
| 14 | **Workflows page**: workflows and statuses tables, Linear callout, legend, delete confirm. Moves the page off its own `table()` helpers but **doesn't delete them** (the editors still use some until 15). | `views/workflows.rs`, `views/workflows_state.rs`, `shelbi-app/.../settings/workflows.rs` (copy) | 1-4 |
| 15 | **Workflow editor Form + Builder chrome**: Form sections and tables, Danger zone, Builder toolbar sizes and inspector rows. | `views/workflow_editor.rs`, `views/workflow_builder.rs`, `shelbi-app/.../settings/workflow_editor.rs` (copy) | 1-4 |
| 16 | **Nav and cleanup**: settings sidebar section headers, icon, module docs; delete the old table helpers in `workflows.rs` and the parallel kit in `workflow_editor.rs` once nothing uses them; remove the dead `ISSUE_TRACKER_LABEL` / `issue_tracker()` in Properties; update `desktop/docs/theme.md` (a Settings section pointing here) and the status docs index. | `views/settings_nav.rs`, `assets.rs` + the vendored icon, `views/workflows.rs`, `views/workflow_editor.rs`, `views/properties.rs`, `desktop/docs/theme.md`, `desktop/docs/README.md` | 5-15 |

Parallelism after the foundation: up to eleven workers at once (5-15),
touching disjoint files. The only shared file among them is
`visual_figma.rs`, where each adds or edits its own frame functions;
merge conflicts there are mechanical (keep both).

## Out of scope

- **Removing a machine.** There is no UI for it today; the table leaves
  room for a ⋮ when one is designed.
- **A confirm on Reset all keybindings.** Today it resets at once; adding
  a step is a behavior change worth its own issue.
- **Unrendered shared copy.** The shared model has copy the desktop never
  draws: the machine check's per-stage list, `probe_note()`,
  `work_dir_help()`, `TAGS_HELP`, and the workspace success notices
  ("Created X."). Wiring them up is new UI, not a redesign; each is worth a
  look in a follow-up.
- **The Connect to Issue Tracker window's layout** and the onboarding
  wizard's tracker screens (`tracker_steps.rs`). They share copy with
  Settings ▸ Issues (above) but keep their own step layout.
- **The TUI's Settings layout.** It shares the model and some copy, and
  nothing else in this plan.
