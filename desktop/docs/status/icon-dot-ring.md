# icon-dot-ring: the whole icon shows when the working dot has faded

A working project's icon had a round piece cut out behind its dot for as long
as an agent worked, so at the bottom of each breath the icon was left with a
bite in it and nothing there.

## What landed

- **The piece fades back in.** Each icon is drawn three ways
  (`project_icons::DrawnIcon`): whole, notched, and the piece that was cut.
  While the project works the tab shows the notched one, the piece over it at
  one minus the dot's opacity, and the dot. At the dot's peak that is the
  notched icon and the dot, as before; with the dot gone it is the whole icon.
- **Not a disc in the tab's color.** Behind an icon there may be the selected
  tab's chip (sliding, too), a hover fill on its way in, nothing, or a
  see-through window. Fading the icon's own pixels looks as such a disc would
  over each of them, and nothing shows past the icon's edge.
- **Even at the cut's soft edge.** Two half-covered pixels drawn over each
  other don't add up to a whole one, so a piece that was just the icon times
  the hole would leave a faint ring. `draw::piece` gives each pixel the alpha
  that restores the whole icon's exactly.
- **The same on both sides (macOS).** `breathing(..).behind(..)` takes the
  piece along to CoreAnimation: a layer of its own under the dot's, with one
  start time and the opposite opacity. The window still draws nothing.
- **No jump when one takes over from the other.** Both are on screen for a
  frame. gpui hands a dot over at the end of a breath in or out, when the dot
  and the piece are each all there or not at all, so two of them look like one.
  That is up to 0.6 s later than before. Taken back, the layers stay until
  gpui has painted the dot, so neither is ever missing.
- **macOS corners.** `draw::rounded` masks an icon to Apple's continuous
  corner (185.4 on 824), filling the box. It takes the smaller of the mask and
  the icon's own alpha, so an icon already that shape, or round, isn't thinned
  at its edge.
- **The dot on the corner, not inside it** (`icon-dot-nudge`). Its middle is
  `BADGE_CENTER` of the icon's side across and down: 18.25pt of 20, so the
  7.5pt dot reaches 2pt past the icon's bottom right. The room and the piece
  are cut round the same middle, so the gap stays even and the piece still
  fills it exactly. Past the icon's box the dot still has 8pt of the pill
  below it and 6pt of the gap before the name. The drag ghost's icon box
  clips, so it is as tall as the pill.
- **20pt in a tab**, from 16. The `x` and the closing spinner sit in the middle
  of the same 20pt, so the name doesn't move. A tab with only a dot is as it
  was.

## Pictures

`SHELBI_VISUAL_ONLY=tab-icons cargo run --features visual-check --
--visual-views <dir>` draws `tab-breath-{full,half,gone,idle}` in both modes, `-glass`
too, and checks that `gone` is `idle`, an icon whose project isn't
working.
