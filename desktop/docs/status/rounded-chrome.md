# rounded-chrome: one window background, pill tabs, the focused region as a card

## What landed

The window's look from Figma (`Orchestrator · Dark`: `2977:33621` with one
pane, `2980:34541` and `2980:34799` with two; the rows from `2163:10`,
`2195:5490` and `2196:6809`). [The window](../theme.md#the-window) has the
measurements. Which region has the focus, and every key, click and drag, are
as they were.

- **One background** (`Palette::sidebar`, `#333948` in Dark, unchanged
  `#f3f4f8` in Light) under the title bar, the resting sidebar, unfocused
  panes and the gaps. The title bar's own fill and every rule between them
  are gone.
- **The card** (`src/theme/card.rs`): the region with the focus, 12pt
  corners and the raised card's drops. Regions keep their places, so moving
  the focus resizes no terminal and shifts no text.
- **Tabs** (`views/tab_bar.rs`) are 34pt pills in 42pt slots. The press, the
  drag and the drop gaps belong to the slot, so there is no dead space
  between two pills. The dragged tab's ghost is the pill, and grows into the
  tear-off card as before.
- **The gaps resize**: `Metrics::points` in `shelbi_app::panes` has one 8pt
  gap (`GAP_PT`) for a divider and its grab area, and the sidebar's edge the
  same. A 2pt line shows in a gap while it is dragged.
- **Rows**: nav, workspace, settings, docs and panel rows are fully rounded,
  review rows 12pt. The sliding chip works its corners out from its height
  (`style::row_radius`), so it changes shape on the way.
  `sidebar-row-padding` then set their insets for round ends (Figma
  `2164:4`): the main sidebar's rows start 8pt from its edges, nav items hold
  their icon 8pt and their hotkey 12pt in, workspace and review rows 12pt on
  both sides. The task panels and Settings keep their frames' 12pt outside the
  rows.
- **Full-window editors** and the three separate windows with a title bar
  (Acknowledgements, a remote file, a remote session) have the same 46pt
  title bar over one card.
- **The New tab** has its welcome panel on the background, where the sidebar
  would be, and its lists on the card.
- **Notice bands** are part of the main area's card. Under a split tab's
  panes, and across the window's foot (the relaunch bar), each is a rounded
  bar of its own, since there is no one region there for it to belong to.

- **Dialogs inside a region** dim it with its own corners
  (`settings_ui::region_scrim`); those over the whole window stay square.
- **Contrast.** The lighter Dark background lowers what sits on it: the
  exceptions in [theme.md](../theme.md#exceptions) have the new worst ratios,
  and three new rows (`red`, `error` and `danger_focus_ring` on the sidebar).
  In an unfocused main area the selected row's and the pressed button's tints
  thin (`Palette::thinned`) so loud text reads on them as it does on the card.

## How the corners are drawn

gpui 0.3.9 clips to rectangles only, so `overflow_hidden` with rounded corners
lets a header band, a scrolled row or a scrollbar square the corner off.

- **Opaque windows**: `card::corners` paints the background over the four
  wedges after the regions and before anything that floats over them.
- **Translucent windows**: nothing can be painted back over glass. The
  background is painted *around* the card, as the border of a box far larger
  than the window whose inner edge is the card's, so every point has one coat
  at the chosen opacity. The bands and panels that sit at a corner round
  their own fill (`card::Rounded`).

## Known limits

- In a translucent window, content scrolled right into a card's corner (a
  selected full-width row, an opaque terminal cell) can show up to 3.5pt past
  the curve. The bands and panels there don't.
- In a translucent window the card's drops show only below it: beside and
  above it they would thicken the glass. In an opaque one they are missing
  from the corner wedges alone.
- The Workspace view's agent and shell are one region, as before: they split
  the card between them with their own divider.

## Checking it

- Tests: `the_focused_region_is_the_card_at_its_distances`,
  `the_background_shows_past_the_cards_corners` (opaque and on glass),
  `a_gaps_line_lights_only_while_it_is_dragged`,
  `no_region_is_painted_twice_on_the_glass` (`app_pane_tests.rs`),
  `the_tab_bar_spans_the_window_over_the_sidebar` (`app_tabs_tests.rs`),
  `a_chip_takes_the_shape_of_its_row` (`theme/style.rs`).
- Renders: `SHELBI_VISUAL_ONLY=focus` draws the scenes above in either theme
  (`focus-one-hidden` with the sidebar hidden); `SHELBI_VISUAL_OPACITY=85`
  draws them on glass.
