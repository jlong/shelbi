# larger-project-tabs: a taller title bar and larger tabs

## What landed

The project tabs and the title bar are the size Figma now draws them
(`Orchestrator · Dark`, title bar node 2977:33622). Only sizes and spacing
changed. The two-pane frame (2980:34541) still shows the old ones.

```text
        4 |                                                          52pt title bar
 ( )( )( )     * Shelbi     * ChartMe   (  * ContextStore  )   * Website    [ + ]
                                        '--- 40pt pill ----'               32pt button
                                         12 dot 8 name 16
```

- **The title bar** is 52pt (was 46): 4pt of room, then a 48pt row
  (`sidebar::TITLEBAR_*`). Every window with a title bar works its own out from
  those: the tab bar, the workflow and agent editors, the Acknowledgements,
  the remote file and remote session windows, and the window buttons on
  Windows.
- **The traffic lights** center 28pt from the left and from the top. Figma
  draws its circles 1pt higher; they stay centered on the tabs.
- **A tab** is a 40pt pill in a 48pt slot, 12pt before its dot and 16pt after
  its name. The first slot starts 20pt past the lights. The widest tab and the
  narrowest one being renamed grew by the same 8pt as the padding, so a name
  has the room it had.
- **The shortcut** shown while ⌘ is held still ends 4pt into the padding after
  the name.
- **The `+`** is a 32pt toolbar button with 8pt corners in the middle of a 48pt
  slot. It hovers and presses in the button alone, as the bar's other toolbar
  button does. As it turns into the New tab the button grows into a tab's pill
  (`PlusShape` in `views/tab_bar.rs`) on the turn's own curve; the New tab then
  takes a press anywhere in its slot, as a project's tab does.

## Checking it

`SHELBI_VISUAL_ONLY=sidebar` with `--visual-figma` draws the window with the
sidebar shown and hidden, the machine switcher, the `+` under the pointer
(`state-plus-hovered`) and turning (`state-plus-morph-*`).
`SHELBI_VISUAL_ONLY=tab-hotkeys` with `--visual-views` draws the tabs at rest,
hovered, under ⌘ and squeezed.
