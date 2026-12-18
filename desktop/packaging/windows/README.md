# Windows packaging files

| File | What it is |
|---|---|
| `Shelbi.svg` | Command Grille drawn for Windows, the source of the icon |
| `Shelbi.ico` | that icon at 16, 20, 24, 32, 40, 48, 64 and 256 px |

`build.rs` embeds `Shelbi.ico` in `shelbi-desktop.exe` as its icon (group
icon resource 1). Explorer, the Start menu and shortcuts show the `.exe`'s
icon, and gpui loads that same resource as the icon of every window it makes,
so the taskbar, Alt+Tab and the title bar show it too. A shortcut needs no
`.ico` of its own: point it at `shelbi-desktop.exe,0`.

## Why it isn't the macOS picture

macOS draws an app icon inside a margin of its own (the icon grid puts the
tile at about 80% of the square) and adds a drop shadow, so the
`assets/icon/command-grille-*.png` renditions fill only 82% of their frame.
Windows adds no margin: Claude, Chrome and Explorer draw to the edge of the
square, and a picture with the macOS margin looks a size smaller beside them
on the taskbar.

`Shelbi.svg` is the four layers of `assets/icon/Shelbi.icon` (base,
stripes, grille, prompt), flattened with their own colors and opacities, in a
rounded square (corner radius 20% of the side) that fills the whole frame.
macOS's glass and shadows are left out: Windows icons are flat. The
macOS icon itself is untouched.

## Making the icon

Each frame is rendered from the SVG at its own size, not cut down from a
larger picture, so the small ones stay sharp. With
[resvg](https://github.com/linebender/resvg) (the renderer gpui uses) and
ImageMagick:

```sh
for n in 16 20 24 32 40 48 64 256; do
  resvg -w $n -h $n Shelbi.svg icon-$n.png
done
magick icon-16.png icon-20.png icon-24.png icon-32.png icon-40.png \
  icon-48.png icon-64.png icon-256.png Shelbi.ico
rm icon-*.png
```

Keep every size. Windows asks for a small icon (the title bar, the Start
menu's list) of 16, 20 and 24 px at 100%, 125% and 150% scaling; a large one
(Alt+Tab, the desktop) of 32, 40 and 48 px; 24 to 36 px on the taskbar; and
64 and 256 px in Explorer's bigger views. A size the file lacks is scaled
from another, which blurs it.

When Command Grille's layers change (`assets/icon/README.md`), copy the
changed shapes into `Shelbi.svg` and remake the icon.
