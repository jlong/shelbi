# Icon dot nudge pictures

Renders for the icon-dot-nudge task: the working dot on a project's tab icon moves 2pt right and 2pt down. From `SHELBI_VISUAL_ONLY=tab-icons cargo run --features visual-check -- --visual-views <dir>` in `desktop/`, scaled up 2x.

## Before and after

Each row: main on the left, this change on the right. Light, dark, light on glass, dark on glass. The dot at its brightest.

![Tabs before and after, light, dark and glass](images/icon-dot-nudge-before-after.png)

## Through a breath

After the change: the dot at its brightest, halfway, and gone (the whole icon shows), light and dark.

![A breath: full, half, gone](images/icon-dot-nudge-breath.png)

## While dragged

The tab's drag ghost, main on the left, this change on the right: the dot isn't clipped.

![The drag ghost before and after](images/icon-dot-nudge-ghost.png)
