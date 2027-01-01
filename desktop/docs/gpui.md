# The gpui channel

gpui has no stable release channel. The crates.io `gpui` release (0.2.2,
October 2025) is a year old, and Zed's main branch has split gpui into
platform crates it doesn't publish. This file records what the desktop app
pins, why, and every breakage an upgrade causes. Every gpui version choice
lives in `desktop/Cargo.toml` and here, so switching channels is one commit.

## What is pinned

| Crate | Version | Renamed to | Role |
|---|---|---|---|
| `gpui-pre` | `=0.3.9` | `gpui` | gpui itself, a weekly snapshot of Zed's gpui (this one is `zed@93d7456`, published 2026-10-12) |
| `gpui-pre-platform` | `=0.3.9` | `gpui_platform` | `application()`: picks the macOS (or Linux) platform |
| `gpui-kit` | `=0.7.3` | | the widget layer (gpui-base, gpui-component, gpui-kit-assets): dock, lists, inputs, markdown, dialogs |
| Rust | `1.99.0` | | `rust-toolchain.toml`; recent snapshots track recent stable |

The two `gpui-pre` crates are renamed back to their upstream names in
`Cargo.toml`, so the source says `gpui::` and `gpui_platform::` exactly as it
would against a pinned Zed git dependency. A channel switch is then a
`Cargo.toml` edit, not a source rewrite.

`gpui-kit` pins `gpui-pre` to one exact snapshot (0.7.3 requires
`gpui-pre =0.3.9`), so the two always move together: pick the `gpui-kit`
release you want, then set `gpui-pre` to the snapshot it requires
(`cargo tree -i gpui-pre` shows it).

## Why this channel

The plan weighs two live options:

| Channel | For | Against |
|---|---|---|
| `gpui-pre` snapshots + `gpui-kit` | Fast start; dock, lists, inputs, markdown ready-made; on crates.io | Weekly churn; depends on one outside maintainer |
| Zed git dependency at a pinned revision | Authoritative; upgrade on our own schedule | No widget library; heavy checkout; can't publish |

The foundation starts on `gpui-pre` + `gpui-kit`, the plan's default if both
work. `dt-spike-terminal` evaluated both (below) and **the terminal element is
built on `gpui-pre` + `gpui-kit` today**. The orchestrator makes the final
call; a switch records its reason in this file.

### The channel evaluation (`dt-spike-terminal`, 2026-10-14)

Both channels were built from the same sources (`desktop/` with the terminal
element) against **the same gpui code**: the git channel pins
`zed-industries/zed@93d745668805029476e6d7fbb19652116fed51de`, the commit
`gpui-pre 0.3.9` was cut from. So the difference is the channel, not gpui.

```toml
# The git channel, as built:
gpui = { git = "https://github.com/zed-industries/zed", rev = "93d745668805029476e6d7fbb19652116fed51de" }
gpui_platform = { git = "https://github.com/zed-industries/zed", rev = "93d745668805029476e6d7fbb19652116fed51de", features = ["font-kit"] }
```

**Does it build?** Both do, with Rust 1.99.0 and no change to the terminal
element. What the switch needed:

- **`gpui_platform`'s `font-kit` feature, explicitly.** `gpui-pre` turns it on
  by default; Zed's crate doesn't (Zed's own workspace enables it). Without it
  the app builds and runs but logs `gpui_macos was compiled without the
  font-kit feature, so no text will be rendered` and draws no text at all.
- **Dropping `gpui-kit`**, which pins `gpui-pre` and can't sit beside a git
  gpui. Six lines change: `gpui_kit::init` and its theme call in `main.rs`, and
  the gpui-kit asset fallback in `assets.rs`.
- The visual check's `gpui_platform/test-support` feature exists in both.

**Numbers.** Apple M4, 10 cores, Rust 1.99.0. Each is a clean build into a
fresh target dir, run back to back on a shared hub whose load average was
50–90 from other workers' builds, so treat wall times as rough and compare
within a row. The one-time Zed git fetch took 5m32s and keeps a 397 MB git db
plus a 492 MB checkout in `~/.cargo/git`.

| | `gpui-pre` + `gpui-kit` | Zed git (no widget library) |
|---|---|---|
| Debug, clean | 618 s (load ≈57) | 455 s (load ≈62–78) |
| Debug, warm (touch `element.rs`) | 18 s | 8 s |
| Debug binary | 92 MB | 46 MB |
| Release, clean (`lto = "thin"`, `codegen-units = 1`) | 1307 s (load ≈53–61) | 977 s (load ≈54–71) |
| Release binary (stripped) | 13.7 MB | 7.8 MB |
| `target/` after both | 4.0 GB | 2.5 GB |

The size and time gap is almost all `gpui-kit` (gpui-component, gpui-base,
their tree-sitter grammars, markdown, charts), not the channel: the gpui code
is identical. A git-channel app that grows its own widgets would close much
of that gap.

**What `gpui-kit` gives us** (longbridge's gpui-component, Apache-2.0):

- *Lists*: `List`/`ListState` over a `ListDelegate`, virtualized
  (`v_virtual_list`), with sections, loading state, and a `searchable_list`.
  That covers the palette, the issues list, activity, and machines.
- *Inputs*: single-line `Input` (search, number, OTP, clear button), `textarea`,
  and a code `editor` with tree-sitter highlighting. That covers the palette
  query, task edit forms, and settings.
- *Menus*: context, dropdown, and popup menus, an app menu bar, and native
  menus.
- *Markdown and rich text*: `gpui-base`'s text layer (the `markdown` crate),
  with frontmatter and code highlighting. That covers task bodies and the
  review panel.
- Also: dock and resizable panels, dialogs, sheets, notifications, tabs,
  tables, tooltips, a sidebar, and a status bar.

**What `gpui-pre` couldn't do for the element: nothing.** Every gpui API the
element uses (custom `Element`, `shape_line` with `force_width`, `paint_quad`,
`window.on_mouse_event`, `Window::handle_input` + `EntityInputHandler`,
`FocusHandle`, `VisualTestAppContext` + `render_to_image`) is the same in
both, because it is the same code.

**Recommendation: stay on `gpui-pre` + `gpui-kit`.** The element gives no
reason to switch, and the widget library is worth the extra build time for
the views the remaining subtasks build. The git channel stays a one-commit
fallback (`Cargo.toml` + the six `gpui-kit` lines) if the snapshot publisher
goes quiet. Watch out for `font-kit` if it's ever taken.

### How the app uses gpui-kit today

- `gpui_kit::init(cx)` installs the component layer (its theme plus inputs,
  lists, dialogs, notifications), ready for the subtasks that adopt its
  widgets. `src/theme.rs` keeps gpui-kit's light/dark mode in step with
  Shelbi's resolved theme (`gpui_kit::component::Theme::change`).
- `src/assets.rs` falls back to gpui-kit's assets so its components' internal
  glyphs resolve. Shelbi's own icons are Heroicons, not gpui-kit's Lucide set.
- The Issues board (`dt-issues-board`) uses gpui-kit's `Input` (the
  new-issue title, the task pane's link prompt). The task pane's title and
  body are Shelbi's own editor (`views/doc_editor`, `dt-task-wysiwyg-editor`):
  gpui-kit's `TextView` renders but doesn't edit, and its `Textarea` edits
  only plain text, so neither can be a WYSIWYG Markdown editor. It is a
  custom element over gpui's text shaping (`shape_text`, `WrappedLine`) and
  its input handler (`EntityInputHandler`). These work without gpui-kit's
  `Root`; the window is still not wrapped in it. The first subtask that uses a dialog or notification opens the
  window through `gpui_kit::open_window` (or wraps it in `Root`).
- The `markdown` crate is a direct dependency pinned to the version
  gpui-base resolves (`=1.0.0`), so the license text's tests read the same
  parse the `TextView` renders. Bump it with gpui-kit.
- Focus listeners (`on_focus_in` / `on_focus_out`) only see focus paths in
  the active window: a test that needs them calls
  `window.activate_window()` first. Two editors trading focus fire the newly
  focused one's focus-in before the old one's focus-out when the new one was
  subscribed first.

### Linux and Wayland (`dl-spike`, 2026-11-24)

First step of the Omarchy port (`desktop-linux`): does the app build and run
on Linux on the pinned channel, or do we need Zed's git gpui?

**Decision: stay on `gpui-pre 0.3.9` + `gpui-kit 0.7.3` for Linux.** The
snapshot ships Zed's Linux platform as `gpui-pre-linux` (Wayland and X11 over
`gpui-pre-wgpu`, Vulkan through wgpu), the same code a Zed git pin at
`93d7456` would give us. It built and ran unchanged, so there is no reason to
switch, and the reasons above for staying (gpui-kit's widgets) still hold.
The git channel stays the one-commit fallback.

What it took:

- **The Wayland backend, stated in `Cargo.toml`.** `gpui-pre-platform`
  depends on `gpui-pre-linux` with `default-features = false`, which on its
  own leaves only the headless platform: the app would start and never open a
  window. `gpui-kit` turns on `gpui_platform`'s `wayland` and `x11` features
  today, so it works without us, but a channel switch that drops gpui-kit
  would lose it silently. A `[target.'cfg(target_os = "linux")']` entry turns
  on `wayland` ourselves (features unify; the version pin stays in one place).
- **gpui picks Wayland when `WAYLAND_DISPLAY` is set** (`select_backend` in
  `gpui-pre-linux`), before X11, so under Hyprland the window is native.
  `hyprctl clients` reports `xwayland: false` for `co.32pixels.shelbi` (the
  `app_id` the app already sets). X11 support is still compiled in through
  gpui-kit, so the binary links `libxcb` and `libxkbcommon-x11`.
- **No source changes for the platform layer.** The macOS-only modules were
  already `cfg(target_os = "macos")` with no-op Linux stubs (`platform::blur`,
  `dock_icon`, `font_smoothing`, `metal_blend`, `motion`, `open_panel`,
  `scrollers`, `screen`, `app_icons`, `drops::macos`/`pasteboard`, the
  CoreText font code, `held_option_sides`), and the `objc2*` deps are
  target-gated. The only breakage was five dead-code warnings (fatal under
  `clippy -D warnings`): items only the macOS code reads (`SMOOTH_FONTS`,
  `GPUI_PIPELINES`, `appkit_point`, `drops::land`, `drops::test_receiver`)
  and `screen`'s stub `Handle = ()`, which clippy flags as a unit `clone`
  (now a unit struct).

What was checked on Arch (Omarchy, Hyprland, Intel GPU via Mesa's Vulkan
driver):

- `cargo build` and `cargo clippy --all-targets -- -D warnings` in `desktop/`
  pass, on stable 1.100 and on the pinned 1.99.0, without changing
  `Cargo.lock`.
- The launch window, then a project window on a local project in a sandboxed
  `SHELBI_ROOT`: the tab bar, the sidebar (Orchestrator, Issues, Changelog,
  Settings, Zen mode), and the Orchestrator's terminal pane drawing a live
  Claude Code session through the session protocol. Keys typed in the window
  reach the session (an arrow key moved Claude Code's selection).
- The window's transparent background works (the Hyprland wallpaper shows
  through the glass), and text renders with the bundled faces.

Not checked yet (later `desktop-linux` subtasks): mouse input, IME, the
clipboard, file drops, notifications, menus, multiple windows and tab
tear-off, HiDPI scaling, and `cargo test` on Linux.

#### What the port still has to do

Seen while running it; none of these block the build:

- ~~**Mac-specific copy and shortcuts.**~~ Done: the hints in `dl-input`,
  the copy ("this computer", the file manager, the Settings help lines) and
  the last `⌘`/`⌥` hints in `dl-parity`.
- ~~**The traffic-light gap.**~~ Done in `dl-parity`:
  `sidebar::TRAFFIC_LIGHTS_RIGHT` is 0 off macOS, so the tabs and the
  collapsed sidebar's toggle start at the window's edge.
- ~~**No blur.**~~ Done in `dl-windowing` (below): Hyprland blurs, and
  Background blur turns it on or off for the app's windows.
- **Fonts.** The bundled faces load through gpui (`assets::load_fonts`), but
  the CoreText fallback registration is macOS-only. (The installed-font list,
  `terminal::fonts::installed`, reads fontconfig on Linux since `dl-parity`,
  so the picker lists Omarchy's font.) Before that the font picker showed only
  the bundled faces, and glyph fallback (Nerd symbols behind a configured
  family) is untested. gpui-kit logs that its default monospace face
  (`DejaVu Sans Mono`) isn't installed and uses `Noto Sans Mono`; the UI font
  resolves to Adwaita Sans.
- **`SHELBI_ROOT` doesn't reach the app's children.** `platform::env` pins
  `SHELBI_HOME` and the socket variables for the `shelbi` processes the app
  starts, but not `SHELBI_ROOT`, so a child takes whatever the login shell
  has. It's not Linux-specific; it matters for sandboxed runs, where setting
  both is the workaround.
- **`rust-toolchain.toml` lists only `aarch64-apple-darwin`** as an extra
  target. Linux builds the host target anyway, so nothing breaks, but a
  `RUSTUP_TOOLCHAIN` set in the environment (as on this machine) overrides
  the pin: build with `RUSTUP_TOOLCHAIN=1.99.0` to match CI.

#### Windows under Hyprland (`dl-windowing`, 2026-11-24)

- **Translucency is right as drawn.** `gpui-pre-wgpu` asks the surface for
  `CompositeAlphaMode::PreMultiplied` (Mesa and NVIDIA both offer it on
  Wayland) and blends every pipeline with `PREMULTIPLIED_ALPHA_BLENDING`,
  premultiplied "over" on alpha too. So the Metal bug `platform::metal_blend`
  works around (alphas adding up to opaque) doesn't exist here: a fill over
  the glass tints it. Should a surface offer no premultiplied mode, gpui falls
  back to `Inherit`, then whatever is first.
- **Hyprland blurs; the app turns it on or off, not the radius.** Hyprland
  blurs whatever shows through a translucent window by its global
  `decoration:blur` settings. gpui's `WindowBackgroundAppearance::Blurred`
  asks through `org_kde_kwin_blur`, which Hyprland doesn't implement, and no
  protocol carries a radius. What Hyprland 0.56 offers one window (checked
  in its source, v0.56.2):
  - `no_blur`, a window property settable at run time over the instance
    socket (`hl.dsp.window.set_prop` under a Lua config, `setprop` under
    hyprlang), with `unset` handing it back to the user's window rules.
  - No per-window size or passes: `decoration:blur:size` and `passes` are
    global only.
  - No per-window "on": `IHyprRenderer::shouldBlur` returns false for every
    window while `decoration:blur:enabled` is off, before it looks at the
    window's rules. That includes `ext-background-effect-v1`, which Hyprland
    implements, but which only marks a region to blur (no radius) and sits
    behind the same switch.

  So under Hyprland (`HYPRLAND_INSTANCE_SIGNATURE`) Settings shows
  Background blur, and `platform::hyprland` maps it onto `no_blur` for the
  app's own windows (the clients whose `pid` is the app's): 0 sets
  `no_blur`, anything above leaves Hyprland's blur on at Hyprland's size,
  so the slider is on/off, not a strength. A worker thread does the IPC and
  follows the event socket (`openwindow`, `configreloaded`), so windows
  opened later get the setting too. It never touches the global settings or
  another app's windows. **Limit:** with `decoration:blur:enabled` off
  (Omarchy's stock `looknfeel.lua`; Omarchy's "glassy" mode,
  `omarchy hyprland window transparency glassy`, turns it on) nothing
  blurs, so Settings shows Background blur disabled, with a helper saying
  the global setting is off and how to turn it on
  (`WindowLook::compositor_blur_off`). The app reads the switch
  (`j/getoption decoration:blur:enabled`) at start and again on every
  `configreloaded`, so the control follows the user's config, but never
  sets it. On another compositor the slider stays hidden
  (`blur::radius_adjustable`): it blurs by its own rules.
- **Opaque when it can't be translucent.** Reduce Transparency on Linux is
  the desktop asking for high contrast (the settings portal's
  `org.freedesktop.appearance` `contrast` = 1, or GNOME's `high-contrast`),
  or a session that isn't Wayland (X11 promises no compositor). Settings
  names which (`blur::opaque_note`).
- **App id `dev.shelbi.Desktop`** on every window (`platform::os::APP_ID`;
  it was `co.32pixels.shelbi`). The package installs the matching desktop
  entry and hicolor icons (`packaging/linux/`). An icon picked in Settings
  goes into `~/.local/share/icons/hicolor` at every size, which the icon
  theme looks up first (`platform::dock_icon`).
- **No global positions.** Wayland tells a window neither where it is nor
  where another is (gpui reports every window's origin as 0,0) and won't
  place one. So a tab drag keeps to its own window
  (`platform::screen::global_positions`): no other window's bar takes the
  tab, no floating ghost opens (the card is drawn in the source window), and
  a tab dropped away from its bar opens in a new window the compositor
  places (Hyprland tiles it). The compositor's implicit grab keeps sending
  the source window the press's moves past its edges, so tearing off itself
  works. The tab menu's **Move to Window** (other windows by title, then New
  Window) moves a tab into another window, on both OSes.
- **File ▸ New Window is Ctrl+Shift+N, New Tab Ctrl+Shift+T**
  (`keys::new_window_chord`, `keys::new_tab_chord`): Hyprland binds the
  Super chords, and a terminal keeps plain Ctrl+N and Ctrl+T.
- **Tool pickers.** On Linux an editor or diff app is a desktop entry
  (`shelbi_state::tools`: each `KnownApp`'s `desktop_ids`, found in the XDG
  `applications` folders, opened by its `Exec` line), and its picker icon is
  its `Icon` from the icon theme (`platform::icon_theme`: the GTK icon theme,
  what it inherits, then hicolor; SVG first).
- **Font smoothing** is a macOS setting only (`platform::font_smoothing`).
  gpui's Linux text (swash, grayscale antialiasing, no stem darkening) draws
  close to macOS with smoothing off, which the app already uses, so the
  frames' weights hold without a Linux counterpart. Light-on-dark text reads
  a touch lighter than on a Retina Mac at 1x scale, as any grayscale-AA
  renderer does.

#### System libraries (for the PKGBUILD)

Build: `pkg-config` and the development headers of `wayland`,
`libxkbcommon` (with `libxkbcommon-x11`), `libxcb`, `vulkan-icd-loader`,
`fontconfig` and `freetype2` (on Arch the headers come with the runtime
packages), plus `base-devel` for the build scripts' C compiler. Checked
versions: wayland 1.26.0, libxkbcommon 1.13.2, vulkan-icd-loader 1.4.363,
fontconfig 2.18.3, freetype2 2.15.0, libxcb 1.17.0.

Runtime, from `ldd` and the running process's mapped libraries:

| Package | Why |
|---|---|
| `wayland` | `libwayland-client`, the window |
| `libxkbcommon`, `libxkbcommon-x11` | keymaps (linked) |
| `libxcb`, `libx11`, `xcb-util-keysyms` | linked through gpui's X11 backend |
| `vulkan-icd-loader` + a Vulkan driver (`vulkan-intel`, `vulkan-radeon` or `nvidia-utils`) | wgpu renders through Vulkan |
| `mesa` / `libglvnd` | loaded by the Vulkan driver |
| `zstd`, `zlib`, `expat` | loaded at runtime |

`fontconfig` and `freetype2` were not loaded by the running app (gpui's Linux
text system finds fonts itself), but they are cheap and common enough to list
as dependencies until the fonts work is done. Plus `git` and the `shelbi` CLI
at run time, as on macOS.

## Upgrading

1. Pick the new `gpui-kit` release and read its changelog.
2. Set `gpui-kit`, then `gpui-pre` and `gpui-pre-platform` to the snapshot
   it requires. Bump `rust-toolchain.toml` if the snapshot needs it.
3. From `desktop/`: `cargo update`, then build, clippy, test, and
   `cargo run` to look at the window.
4. Add a row to the breakage log below, even when nothing broke.

## Breakage log

| Date | From | To | What broke | Fix |
|---|---|---|---|---|
| 2026-10-14 | | `gpui-pre 0.3.9`, `gpui-kit 0.7.3` | Initial pin. | |
| 2026-10-14 | `gpui-pre 0.3.9` | (no upgrade) Zed git @`93d7456`, evaluated in a scratch copy | No text rendered: `gpui_macos` without `font-kit`. `gpui-kit` can't coexist with a git gpui. | `features = ["font-kit"]` on `gpui_platform`; drop `gpui-kit` (6 lines). Not switched. |
| 2026-10-30 | | `gpui-pre 0.3.9` (no upgrade) | Fills over a translucent window read solid: `gpui_apple::metal_renderer` builds its pipelines with the destination alpha factor `One`, so alphas add (18% over 85% glass = 1.03, clamped to opaque). | `platform::metal_blend` wraps the Metal device's `newRenderPipelineStateWithDescriptor:error:` and sets `OneMinusSourceAlpha` on gpui's labeled pipelines (`quads`, `shadows`, `underlines`, `monochrome_sprites`, `polychrome_sprites`, `surfaces`, `path_sprites`); no fork, color factors untouched, opaque windows unchanged. Coupled to those labels: `--visual-check`'s blend check fails if an upgrade renames them. |
| 2026-11-24 | | `gpui-pre 0.3.9` (no upgrade), first Linux build (Arch, Hyprland) | Nothing in gpui. Five dead-code warnings in our macOS-only code; `gpui-pre-platform` pulls `gpui-pre-linux` with no backend features. | `cfg_attr(not(macos), allow(dead_code))` on the macOS-only items; `wayland` stated on `gpui_platform` for Linux. See "Linux and Wayland". |

### Tests

`[dev-dependencies]` repeats `gpui-pre` with its `test-support` feature, for
`#[gpui::test]` and `VisualTestContext` (view tests open a headless test window
and find elements by `debug_selector`). Same version, so the pin is unchanged.

### Known quirks

- **Unbundled builds and the bundle identifier.** `cargo run` runs a bare
  binary, which macOS names in the menu bar after the executable
  (`shelbi-desktop`). `build.rs` embeds `macos/Info.plist` with
  `CFBundleName = Shelbi` to fix that. That plist must **not** carry a
  `CFBundleIdentifier`: with one, gpui's notification setup (run by
  `gpui_kit::init`) believes it is in a real bundle, calls
  `UNUserNotificationCenter`, and the app aborts with
  `bundleProxyForCurrentProcess is nil`. `dt-packaging`'s real `.app` has
  both (its own plist, `macos/Shelbi.app.plist`, with
  `CFBundleIdentifier = dev.shelbi.desktop`): launched from the bundle with
  `open`, `gpui_kit::init` runs without the abort (checked 2026-10-14, macOS
  26, Developer ID signed with the hardened runtime and no entitlements).
  `dt-menus-notifications` should expect system notifications to work only
  from the bundle (`scripts/bundle.sh`).
- **`NSProcessInfo.setProcessName` does not rename the menu bar app** for an
  unbundled binary; the embedded plist is the fix that works.
- **Window appearance.** `Window::appearance()` and
  `Context::observe_window_appearance` report and follow the system's
  light/dark switch live (checked 2026-10-14 by flipping macOS dark mode under
  `cargo run`). `App::set_window_appearance(Some(..))` pins the window chrome
  for the `theme: dark` / `light` overrides; while pinned, the window stops
  tracking the system, so `auto` passes `None`.
- **Flex items size to their content.** A `flex_1` child of a flex row
  defaults to `min-width: auto`, so a wide child (the board's columns) widens
  the whole main area instead of scrolling inside it, and absolutely
  positioned overlays then center on the oversized box. Give the container
  `min_w_0()` (and `overflow_hidden()`); the main area and the board both do.
- `cargo` reports a future-incompatibility warning for `block 0.1.6`, pulled
  in by gpui's macOS platform crates. Upstream's to fix; harmless today.
- **Font metrics report the descent signed** (negative, below the baseline):
  `text_system().descent(..)` is negative for Geist Mono, so a line height is
  `ascent + descent.abs()`. Shaped `LineLayout`s report it positive.
- **`Window::resize` on an offscreen `VisualTestAppContext` window does nothing
  synchronously**: it dispatches `setContentSize` to the real main queue, which
  never drains without a run loop. The visual check resizes a wrapper view
  instead.
- `VisualTestAppContext::capture_screenshot` renders the *last* drawn scene;
  call `window.draw(cx).clear(cx)` first to render a fresh frame.
- **Key dispatch runs capture (root to focused) then bubble (focused to
  root).** A focused terminal encodes and `stop_propagation`s every control
  key in its bubble handler, so a window-level chord the terminal must never
  see (Ctrl+H, Ctrl+Space) has to be taken in the window's
  `capture_key_down`. `dt-chat-view` does that only while the chat's terminal
  holds focus, so the board's text inputs keep their own Ctrl chords.
- **Focus listeners (`on_focus_in` / `on_focus_out`) fire when the window next
  draws**, not when `window.focus(..)` is called; a `TestAppContext` that only
  runs `run_until_parked` never sees them. And `Window::focused` keeps
  reporting a dropped entity's focus handle until that draw. To know whether a
  view held focus at some event, read `handle.is_focused(window)` at the event
  (`cx.subscribe_in` hands the subscriber the window), and compare
  `window.focused(cx)` against the old handle rather than `None`.
- Drag and drop (`dt-board-dnd`, gpui-pre 0.3.9): `on_drag(value, ctor)`
  starts after a 2px move and draws the constructor's view at the pointer
  minus the grab offset, so a ghost the card's width lines up with the card.
  `drag_over::<T>` styles apply only while `can_drop` passes, but a drop on an
  element whose `can_drop` is false is *consumed* (the active drag is taken and
  no listener runs), so a refusal can't explain itself there; the board keeps
  `can_drop` unset and refuses in its own `on_drop`. Drop listeners fire child
  first, and a child's `can_drop: false` would also swallow the drop before its
  parent sees it, so only attach `on_drop` to children that should take it.
  The drag constructor gets `&mut App`, not the view: reach the view through a
  `WeakEntity` (`cx.weak_entity()`). A drag released off every target never
  reaches a drop handler; poll `cx.has_active_drag()` to clear drag state.
- **Background-executor timers don't fire on an offscreen
  `VisualTestAppContext`** (no run loop): a view whose data arrives through a
  `cx.spawn` loop on `background_executor().timer(..)` never polls. The
  `--visual-views` check calls the views' `poll` (feature `visual-check`)
  between frames instead.
- **`gpui::list` re-anchors to the top on a full splice.** `ListState::splice`
  over a range containing the scroll anchor moves the anchor to the range
  start, and `reset` drops it. A feed that grows at the top every refresh
  (Activity) therefore uses a plain `overflow_y_scroll` container, whose
  pixel offset survives re-renders.
- **File drops** (`dt-workspace-view`). `on_drop::<ExternalPaths>` on an
  element receives Finder drops; a test drives one with
  `simulate_event(FileDropEvent::Entered { .. })` then `Submit`. gpui-pre
  0.3.9's macOS platform delivers only file drags (`ExternalPaths`), so
  dragging plain text from another app onto a terminal does nothing.
- **Image and file-promise drops** (`dt-drop-images-terminal`, `src/drops/`).
  gpui-pre 0.3.9's `NSWindow` registers one dragged type,
  `NSFilenamesPboardType`, and is itself the drag destination (its
  `draggingEntered:` and friends live on the `GPUIWindow` class, which reads
  only that type), so a screenshot thumbnail, a browser or Preview image, or
  any file promise is refused before gpui sees it. Without forking gpui, the
  app:
  1. re-registers each window that holds a terminal pane for
     `NSFilePromiseReceiver.readableDraggedTypes`, `public.png`,
     `public.tiff`, `public.jpeg` and `public.file-url` (plus gpui's
     `NSFilenamesPboardType`), from `TerminalPane::new`, through the window's
     raw handle (`HasWindowHandle` gives the content `NSView`; its `window`
     is the `NSWindow`);
  2. replaces `GPUIWindow`'s `draggingEntered:`, `draggingUpdated:` and
     `performDragOperation:` at startup (`method_setImplementation`, keeping
     gpui's originals). A drag carrying `NSFilenamesPboardType` goes to gpui's
     original untouched (a Finder drop is exactly what it was). Any other drag
     the pasteboard can satisfy is answered Copy; on the drop its items become
     files (file URLs as they are, image data as a PNG in
     `~/Library/Caches/<bundle id>/drops/`, a promise received into a fresh
     directory there, delivered only once every promised file exists);
  3. replays the paths into the window as the event sequence gpui's own drop
     sends (`Window::dispatch_event` with `FileDropEvent::Entered`, `Submit`,
     `Exited`, at the drop point flipped by the content view's height), so
     gpui's hit test finds the pane and the same `on_drop` listener pastes
     them. A point on no pane takes nothing, and `Exited` clears the drag.

  Coupling to watch on a gpui upgrade: the class name `GPUIWindow`, that the
  window (not its view) is the destination, those three selectors' signatures,
  and the content-view flip. A renamed class only logs a warning: Finder drops
  keep working and the rest stay refused. `concludeDragOperation:` and
  `draggingExited:` stay gpui's (they send `Exited`, harmless for our drags).
  objc2's typed `NSFilePromiseReceiver::fileNames` panics on the nil AppKit
  returns before a modern promise is received, so it's read untyped; every
  hook runs under `catch_unwind` (a panic in an `extern "C"` hook would abort
  the app).
- **File drops on Linux (Wayland)** (`dl-input`, gpui-pre-linux 0.3.9). The
  Wayland client (`linux/wayland/client.rs`, `wl_data_device::Event::Enter`)
  asks every drag offer for `text/uri-list` alone, keeps the entries that are
  `file://` paths, and destroys the offer when none is: so a file manager's
  or a screenshot tool's drag (image files included) reaches
  `on_drop::<ExternalPaths>` as on the Mac, while a drag carrying only image
  data (`image/png` ...) or a web URL (a browser's image) never reaches the
  app. The Wayland connection and its data device are gpui's, and a second
  connection can't see drags on gpui's surfaces, so there is no AppKit-style
  hook to install (`drops::install` and `accept_in` do nothing on Linux).
  Taking image data would need a patched `gpui-pre-linux` (read the offer's
  `image/*` when the URI list is empty, write it under the drops folder, hand
  the path on as `ExternalPaths`). The clipboard side works without one:
  `read_from_clipboard` returns `ClipboardEntry::Image` for an `image/*`
  selection, which the terminal pastes as a file (`drops::files`), and
  `write_to_primary` / `read_from_primary` are the primary selection.
- **Keys on Linux** (`dl-input`). gpui's Linux keyboard
  (`keystroke_from_xkb`) drops Shift from a symbol key: Ctrl+Shift+1 arrives
  as `ctrl-!`, Ctrl+Shift+, as `ctrl-<`, Ctrl+Shift+= as `ctrl-+`. A binding
  spelled `ctrl-shift-,` never matches, so `menus::tree::keystroke` spells a
  Linux binding the way the key arrives (`ctrl-<`), and `keys::normalized`
  turns a key-down back into the key it was pressed on (US layout) before a
  chord table reads it. Letters keep Shift (`ctrl-shift-n`). gpui-kit's
  inputs bind the platform's `ctrl-` text keys (`secondary-` in Zed terms);
  the app adds `ctrl-shift-c/v/x/a` to the `Input` context
  (`menus::linux_text_bindings`).
- **Measuring an element for a drag** (the Workspace view's split divider): a
  `canvas(prepaint, paint)` child with `absolute().size_full()` reports its
  bounds in prepaint; store them in the view and `cx.notify()` only when they
  change. `on_mouse_up_out` catches a release outside the element.
- **`Window::is_action_available` needs a drawn frame** (`dt-parity-audit`,
  gpui-pre 0.3.9). It answers from the *last rendered* frame's dispatch tree,
  and on a window's first frame that tree is empty: `root_node_id`'s
  `debug_assert!(!self.nodes.is_empty())` panics (debug builds only; release
  answers from an empty tree). A window that renders its shell on its very
  first frame (one opened after bootstrap is already done, or a test window)
  hits it; ask only once the view has drawn (`ShelbiWindow::drawn_once`).
- **A headless window test with `TestAppContext`** (`src/app_smoke.rs`): build
  the root view without its live side effects, `window.draw(cx).clear(cx)`
  once so the dispatch tree exists, focus the view's handle, then
  `simulate_keystrokes` reaches its `on_key_down` and `dispatch_action` its
  `on_action` listeners (the menu bar's `MenuInvoke`), with no screen.
- **`VisualTestAppContext` has no `debug_bounds`** (only the test contexts
  do: the rendered frame is crate-private), so the offscreen harnesses check
  view state rather than drawn selectors.
- **`text_system().add_fonts` fonts can't be fallbacks.** gpui keeps added
  fonts in a font-kit memory source, which resolves a *primary* family, but a
  `Font`'s `fallbacks` become a CoreText cascade list that CoreText resolves by
  name among the fonts *it* knows. An embedded font named there is skipped and
  the glyph falls to LastResort (a box). `assets::load_fonts` also registers
  the terminal's fallbacks with `CTFontManagerRegisterGraphicsFont`
  (process scope). The visual check catches a regression: LastResort draws
  every private-use icon with one shared glyph id. (`get_font_for_id` can't
  name a font CoreText picked during fallback; it returns `None`.)
- **Modifier changes travel the focus path only.** A `ModifiersChangedEvent`
  goes from the focused node up to the root, so a listener registered in a
  custom element's paint (a child of the focused view's div) never hears it.
  The terminal registers `on_modifiers_changed` on the pane's own div.
- **Modifiers don't say which side.** `Modifiers::alt` is either Option key;
  `desktop.option_as_meta: left|right` reads the device-dependent bits
  (`NX_DEVICELALTKEYMASK` 0x20, `NX_DEVICERALTKEYMASK` 0x40) from
  `CGEventSourceFlagsState` at key-down instead.
- **The Option key and dead keys.** A key-down the element leaves unhandled
  goes to the platform input handler, which is where macOS composes dead keys
  (`setMarkedText("´")`, then `insertText("é")`) and IME text. So the terminal
  encodes a character key itself only when it has a control meaning (Ctrl, or
  Option while Option is Meta); everything else must stay unhandled. Option
  with a named key (Enter, arrows, Backspace, Delete) has no dead-key meaning
  and is always encoded as Meta, whatever `desktop.option_as_meta` says.
- **AccessKit is live only while an assistive technology is connected.**
  `Window::is_a11y_active()` gates the work; a node needs both an id and a
  role; `div().a11y_synthetic_children(..)` adds text runs under a node that
  has real keyboard focus (its `track_focus` registers it as focusable). The
  test platform never activates AccessKit, so the visual check can't see the
  tree.
- `simulate_keystrokes("alt-b")` in a `VisualTestAppContext` runs no input
  method: a key the app leaves unhandled types nothing. The visual check
  drives IME and dead-key text through the `EntityInputHandler` methods
  directly, which is the path macOS calls.
- **`cx.listener` borrows the context** (`dt-review-view`): a closure that
  builds rows with `cx.listener(..)` holds `cx` immutably for as long as the
  closure lives, so render any child that needs `&mut cx` (another
  `render_*` helper) before defining the closure.
- **A clamped paragraph needs an explicit ellipsis.** `line_clamp(n)` alone
  cuts the last line mid-word with no marker; add `text_ellipsis()` beside it.
  For a path, `text_ellipsis_start()` with `overflow_hidden().whitespace_nowrap()`
  keeps the end visible (the TUI's left-truncated worktree).
- **`on_hover` remembers hover per element id, not per control**
  (`dt-sidebar-hover-stuck`). The listener fires when its element's own
  "was hovered" changes, and an element that stops painting never reports a
  leave. Give rows that can move a stable id (not their index), and don't
  keep hover state keyed elsewhere on `on_hover` alone: `motion::fill_layer`
  settles it against a hitbox's `is_hovered` at paint, which reflects the
  frame being painted. `Window::refresh` is ignored while drawing; defer it.

### Menus and system notifications (`dt-menus-notifications`, gpui-pre 0.3.9)

- **System notifications are in the pinned snapshot**: `App::show_system_notification`,
  `dismiss_system_notification` and `on_system_notification_response` (a
  `SystemNotification { tag, title, body, actions }`), over
  `UNUserNotificationCenter` in `gpui_macos::system_notifications`. No
  `objc2` bridge of our own was needed. The center is created lazily, and
  only when the main bundle has an identifier: under `cargo run` (no
  `CFBundleIdentifier`, see "Unbundled builds" above) posting is a logged
  no-op, so notifications only appear from `scripts/bundle.sh`'s `Shelbi.app`.
  Authorization is requested on the first post, not at launch. gpui's
  delegate presents banners even while the app is frontmost
  (`willPresentNotification` returns Banner | List), so suppressing a notice
  for what is on screen is the app's job (`src/notify.rs`). A notification's
  tag is its request identifier: posting the same tag replaces it.
- **Menu items are enabled by action availability, not by `disabled`.**
  AppKit autoenables menu items through `validateMenuItem:`, which gpui
  answers with `App::is_action_available` (a handler for the item's action
  on the active window's focused path, or a global one). `MenuItem::disabled`
  sets `setEnabled:`, which autoenabling overrides. So a disabled item gets an
  action nothing handles (`menus::MenuUnavailable`), and an item that should
  gray out with its target (Edit ▸ Copy without a terminal selection) has its
  handler registered conditionally (`.when(..., |d| d.on_action(...))`).
  Availability reads the last rendered frame.
- **Key equivalents come from the keymap.** `set_menus` takes each item's key
  equivalent from `Keymap::bindings_for_action`: the *earliest* binding whose
  context predicate matches a fixed Workspace/Pane/Editor context, else the
  earliest binding at all. A binding in a context no element declares is
  therefore a pure menu label: it never fires from the keyboard but still
  shows on the item. The desktop binds its `keys.yaml` shortcuts that way
  (context `ShelbiMenuLabel`) and keeps handling the keys itself. gpui has no
  way to remove one binding (`clear_key_bindings` drops gpui-kit's too), and
  data actions compare by value, so each new shortcut set is bound under a
  fresh `MenuInvoke::generation`; stale bindings match no item. Only one-
  keystroke bindings become key equivalents.
- **Key bindings dispatch before key listeners.** A keystroke matching a
  binding on the focused path runs its action first; `on_key_down` /
  `capture_key_down` only see it if no binding handled it. The Edit keys
  (⌘C ⌘V ⌘A) are bound in the terminal's `Terminal` key context, so they run
  the terminal's Edit actions there and fall through to the overlays' and
  gpui-kit inputs' own handling elsewhere.
- **A key the window handles never reaches the menu.** For a key-down with
  modifiers, AppKit offers the event to the key window's
  `performKeyEquivalent:` first and to the main menu only if gpui reports it
  unhandled, so a chord both the window and a menu item carry fires once.
- **The menu named "Window" is AppKit's Windows menu** (gpui calls
  `setWindowsMenu:` for it): AppKit appends the open windows by title, the key
  one checked, so the project windows are listed without our own items.
- `window.dispatch_action(..)` defers to the next effect cycle, so an action
  handler can forward a different action to the focused element (the window
  forwards Edit ▸ Copy to a focused gpui-kit input as
  `gpui_kit::base::input::Copy`).

- **`TextSystem::all_font_names()` is slow** (`dt-terminal-perf-multiclient`):
  it enumerates every installed font through CoreText, about 125 ms on the
  dev machine. The terminal checked its configured family against it on every
  new pane's first frame, so every session shown (a workspace switched to)
  stalled the UI thread that long. `CellMetrics::cached` measures once per
  family and size.
- **`cx.notify()` only repaints windows that rendered the entity last
  frame** (`App::notify` filters through `tracked_entities`). A terminal pane
  that is alive but not in the tree (hidden) can keep notifying for free; it
  costs no frames. The flip side: anything that *is* in the tree and notifies
  repaints the whole window (views aren't cached unless `.cached()`), so a
  feed that notifies on every unchanged read repaints the window on its timer.
- **Inactive windows are throttled to 30 fps** (`WindowOptions::
  inactive_frame_interval`, default 33 ms), but only frames forced by
  `on_next_frame` / animation requests; plain `notify` frames in an inactive
  window still run at the display rate. The terminal never uses
  `on_next_frame`, so a background window streams output at full rate.
- **`Window::dispatch_keystroke` inside `WindowHandle::update`** panics with
  "cannot update <root> while it is already being updated" when dispatch
  reaches the root view's listeners. Dispatch through
  `AsyncApp::update_window` (the window, not the root entity) instead (the
  bench's `--bench-client`).
- **Profiling a release build**: the release profile strips symbols, so
  `sample` shows addresses only. Build a symbolized copy in its own target
  directory: `CARGO_PROFILE_RELEASE_STRIP=none
  CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_LTO=false
  cargo build --release --features bench --target-dir target/prof`, then
  `sample <pid> <seconds>` while it runs (the main thread is
  `Thread_<n>: main`).

## Build time and binary size

The foundation window (sidebar/main split, no views). Clean builds of the
whole dependency graph on the machine below; `debug = false` for
dependencies, release is `lto = "thin"`, `codegen-units = 1`, symbols
stripped.

Measured 2026-10-14 on an Apple M4 (10 cores), macOS 26.6.2, Rust 1.99.0,
`gpui-pre 0.3.9` / `gpui-kit 0.7.3`, after `cargo clean`:

| Profile | Clean build (wall) | CPU (user + sys) | Binary size |
|---|---|---|---|
| debug (`cargo build`) | 3m 14s | 408s + 45s | 85 MB (88,974,784 bytes) |
| release (`cargo build --release`) | 6m 17s | 887s + 54s | 12 MB (13,046,144 bytes) |

An incremental debug rebuild after touching `src/main.rs` takes about 4s.
`desktop/target` is about 3.9 GB after both clean builds.

Re-measure after a gpui upgrade or a channel switch, and add a row here
rather than replacing these.

**2026-10-14, with the terminal element (`dt-spike-terminal`).** Measured on
a shared hub at load average 50–90, so not comparable to the quiet-machine
row above. Clean `gpui-pre` + `gpui-kit`: debug 618 s / 92 MB, release
1307 s / 13.7 MB, warm debug rebuild after touching `element.rs` 18 s. The
Zed-git comparison is in "The channel evaluation" above.

#### Found in the parity walk (`dl-parity`, 2026-11-24)

- **No native alert.** `window.prompt` falls back to gpui's own renderer on
  Linux (`fallback_prompt_renderer`): a white box with unstyled text that
  clips a long detail. `main` installs `views::prompt::build` with
  `App::set_prompt_builder` off macOS, so the confirmations are the app's
  dialog. The Mac keeps its `NSAlert` sheet.
- **`visual-check`'s offscreen modes are macOS-only.** gpui-pre 0.3.9
  exports `VisualTestAppContext` (the offscreen render-to-image) only on
  macOS. The feature builds on Linux, but `main` compiles the modes that
  render through it only on macOS; off macOS each exits 2 with a line
  saying so. Since `desktop-the-visual-check-feature-doesn-t-build-on-linux`:

  | Mode | macOS | Linux |
  | --- | --- | --- |
  | `--visual-figma-fixtures <root>` (`visual_fixtures`) | yes | yes: it only writes files |
  | `--bench-push` (a real window, or `--offscreen`'s hidden one) | yes | yes |
  | `--visual-check` | yes | no |
  | `--visual-views`, `--visual-workspace`, `--visual-review` | yes | no |
  | `--visual-figma` (the offscreen Figma QA) | yes | no |
  | `--bench-board`, `--bench-builder`, `--bench-activity`, `--bench-slide`, `--bench-docs` | yes | no |

  The run's theme helpers (`visual_theme`) and the fixture project
  (`visual_fixtures`) moved out of `visual_check` and `visual_figma` so the
  two cross-platform modes don't pull the offscreen modules in. The views'
  `visual-check` hooks mostly serve the offscreen modes, so the Linux
  feature build allows dead code (`main.rs`). `scripts/figma-window-walk.sh`
  itself still captures with `screencapture` (macOS); on Linux the seeded
  sandbox is opened by hand.
- **Keysyms with Shift.** Hyprland and `wtype` deliver Ctrl+Shift+1 as the
  keysym `exclam`, Ctrl+Shift+, as `less`; gpui maps them back, so the
  Ctrl+Shift chords work from a real keyboard.
