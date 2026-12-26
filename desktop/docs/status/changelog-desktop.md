# changelog-desktop: the Changelog page

Part of the `changelog` feature. The foundation (`feature/changelog`) put the
entry model, link resolution and the shared `ChangelogModel` in place and
routed `View::Changelog` with an empty main area; this draws the page.

## The page

```
 Changelog  October 2026                               [🔍 Search      ]
 ────────────────────────────────────────────────────────────────────────
                Settings polish pass
                October 17, 2026
                Every settings page, dialog and editor now matches ...
                  • General and Terminal, with live previews
                [▤ tui-settings-polish] [⇄ #1942] [◍ shelbi.dev/docs/settings]
                ──────────────────────────────────────────────────────
                Contact Us feedback dialog
                ...
                That's the whole changelog: 5 entries
 ────────────────────────────────────────────────────────────────────────
 ↑/↓ scroll  space page  j/k or ⌥↓/⌥↑ next/previous entry  home/end ...
```

The Figma file draws the sidebar row (the Navigation component's
`rocket-launch`, ⌘L) but no page, so the page follows the app's other views
(`src/views/changelog.rs`):

- The band is the Issues Header's (52pt, `toolbar` fill, the canvas edge on
  its left) with the Searchbox at the right. Its subtitle is the month of the
  entry at the top of the view (a sticky date that fits the band), or
  "N of M entries" while a search is up.
- One centered column, at most 680pt wide (about 75 characters of
  `Desktop/Base`), 32pt either side. Each entry: the title in
  `Desktop/Heading`, loud; the date in `Desktop/Small`, muted; the
  description through the app's Markdown renderer (`markdown::body_with_state`,
  the issue detail's styles); a chip per link; a divider under every entry
  but the last.
- Chips are the Button at Small, Secondary, with the link kind's icon: the
  Issues stack for an issue, `arrows-right-left` for a PR, the globe for any
  other URL. An issue chip opens the issue's detail on the board (the window's
  `open_task`, as an Activity row does); PR and URL chips open the browser.
  A PR number with no known GitHub repository is drawn disabled, with a
  tooltip.
- Empty: the app's `empty_state` ("Nothing has shipped yet. ..."). A search
  that matches nothing says so with a Clear search button.

## Decisions

- **Every link is a chip, and the description is drawn without the
  template's link list.** The shipped `changelog-template.md` ends each
  description with `{{links}}`, a list of bare `issue:<id>` / `#<n>` / URL
  items. Drawing that list and chips would show every link twice, and the
  list's `issue:` items aren't clickable. `ChangelogEntryView::prose`
  (shared, in `shelbi-app`) is the description without a trailing list whose
  every item is one bare link, set apart by a blank line; anything else is
  left whole. Display only; the files are untouched.
- **Search highlights** use the shared `changelog::match_ranges` (the same
  words `set_query` matches, case-insensitive, overlaps merged): the title
  through `StyledText` highlights, the description through the text view's
  range highlights (`TextViewState::set_range_highlights`, re-run when the
  view's parse lands or the query changes), both in `search_match`. A chip
  whose label holds a searched word draws in the Select style.
- **Keys** (listed in the page's footer): ↑/↓ scroll 40pt, Space / ⇧Space
  and PgDn/PgUp a page (keeping 48pt of the last one), Home/End and ⌘↑/⌘↓
  the ends, J/K and ⌥↓/⌥↑ the next and previous entry (to its top; back
  goes to the start of the entry the top is in first), ⌘F and `/` search,
  Esc clears a search (and passes through when there is none). In the search
  field Esc clears and leaves, Enter keeps the query and leaves, as on the
  board.
- **Scrolling and paging**: the entries are a `gpui::list` (only those in
  view are built), wheel lines stepped as Activity's are
  (`board_scroll::wheel_list`). The model shows 50 entries at a time; when
  the row under the last one is laid out, the next page is shown on the
  following frame.
- **Live**: a background worker checks the changelog directory's stamp
  (`ChangelogWatch`) every 750ms and reads only when it changed, so nothing
  touches disk on the UI thread and an entry the orchestrator adds appears on
  its own.
- **Icons**: Changelog takes the Figma's rocket (vendored Heroicons v2.2.0
  `rocket-launch`) in the sidebar and the palette; palette-only Activity gets
  back the bolt the Figma Activity frame draws.

## Verification

- `cargo test` (desktop): the key map, next/previous entry targets, and a
  window test over a sandboxed `SHELBI_HOME` (entries newest first, an issue
  chip emitting `OpenIssue`, an entry added on disk appearing live, ⌘F into
  the search, narrowing, the no-match state, Esc clearing) and the empty
  state. `shelbi-app`: `match_ranges` and `prose`.
- `SHELBI_VISUAL_ONLY=changelog shelbi-desktop --visual-figma <dir>` renders
  the page through the real window in both themes: `changelog-empty`,
  `changelog` (the fixture entries added after the page opened, read live),
  `state-changelog-search` ("board") and `state-changelog-next` (J twice),
  with checks for each. The captures are in
  `~/.shelbi/projects/shelbi/design-refs/changelog-desktop/`.

## The image lightbox (`changelog-lightbox`)

An image the column scaled down (drawn narrower than its own width) is a
zoom target: a pointing hand over it, and a click opens it in a lightbox
over the window (`src/views/overlay/lightbox.rs`). An image already at its
own size, and a placeholder, stay inert.

- The figure measures itself as it lays out (a canvas over its frame in
  `views/markdown.rs`), so the cursor and the click follow the column's
  width as the window resizes. The click goes out as
  `ChangelogEvent::OpenImage`, and the window opens
  `ActiveOverlay::Lightbox` (`nav::Overlay::Lightbox`) on the overlay layer.
- The image is drawn at its own size, or scaled down uniformly to fit the
  window less 32pt on each side and its footer (`lightbox::fit`), centered
  on the dimmed scrim. The footer holds the caption (the alt text) and a
  close button. It is fitted against the window every frame, so a resize
  re-fits it.
- Esc, or a click on the scrim, the image or the close button, closes it;
  the keys go back to the Changelog, which keeps its scroll. Its entrance is
  the overlay layer's slide-and-fade, drawn in place under Reduce Motion.

## Downloading an image (`changelog-image-download`)

A right-click on any image the Changelog draws (a figure in the column,
scaled down or not, a local file or a web image, or the lightbox's image)
opens the image menu at the pointer (`src/views/image_menu.rs`). A
placeholder (a missing file, a remote window's image that hasn't arrived) has no
menu.

- The window owns the menu (`ShelbiWindow::image_menu`), so the column and
  the lightbox share it: a figure sends `ChangelogEvent::ImageMenu`, the
  lightbox calls `OverlayHost::open_image_menu`. It follows the tab bar's
  context menu: anchored at the pointer, drawn `deferred` (over the
  lightbox), a press outside closes it and goes no further, Esc closes it
  (and only it: the lightbox under it stays). A right-click never opens the
  lightbox or moves the page; a left-click is still the lightbox's.
- Its one row, "Download Image…", opens gpui's save panel
  (`prompt_for_new_path`) in `~/Downloads` with the image's file name (from
  its path, or the last part of its URL, unescaped; `image.png` when there
  is none). Saving writes the bytes unchanged, off the UI thread: a copy of
  a local file, or the body of a fresh download of a web image through the
  app's HTTP client (the one gpui loads web images through). Cancel does
  nothing; a failure is an error toast.
- An image whose bytes aren't on this machine (`image_menu::refusal`) shows
  the row dimmed, with why on hover. No figure reaches it today, since those
  draw as placeholders, which have no menu.
- Tests: `src/app_image_menu_tests.rs` (the window: at the pointer, over the
  lightbox, Esc and a press outside, the save flow with the panel stubbed
  through `ShelbiWindow::save_panel`, a fake HTTP client for web images),
  `views/markdown.rs` (right-click on a drawn figure, none on a
  placeholder), `views/changelog.rs` (a real figure's right-click).

## Opening a file (`changelog-attachment-open`)

Both clients follow `shelbi_app::changelog_files`:

- **Inside the changelog.** An attachment opens, and an image or a video in a
  description draws, only when it's in the changelog's folder once every link
  is followed. Another says why beside its button, or in its place (the TUI: on
  the status line, and an image as its placeholder).
- **Named as it is.** `ChangelogAttachment::name` is the file's own name, not
  the `name` in the entry's frontmatter. A long one loses its middle
  (`short_name`), so the extension always shows.
- **Programs are shown, not opened.** `Opening::of` tells a program, a script, an
  installer or a shortcut by its extension and, when that names nothing known, by
  its permissions and first bytes. Those are revealed in the file manager.
- **A copy from another machine** is asked for by the path in the entry, shown and
  saved under that path's file name, and refused when the file that comes has
  another name. macOS marks it as downloaded
  (`shelbi_core::platform::mark_downloaded`).

## A remote project's images and attachments (`remote-changelog-images`)

In a remote window the page's images and files, and the Documentation's images,
are on the project's machine. `shelbi_app::far_files` copies them here:

- **What's asked.** A request names the entry or document and the reference as
  it's written there (`far_files::FileRef`), never a path. The far side
  (`far_files::answer`) checks that the entry or document has it, resolves it as
  a window there would, and refuses one that ends up outside the changelog's or
  docs' folder once every link is followed.
- **How it travels.** The app request a diff's images use (`far::Request`), with
  their `ImageBytes` and 10 MB limit (an attachment's is 50 MB, what can be
  attached), 128 KB at a time, each piece asked for when the last one is here. A
  file that changes partway is started over.
- **When.** `src/far_files.rs` asks for an image as it's drawn, three at a time.
  One that waits draws again when another lands, so one scrolled past is never
  copied. A page opened again, a changed entry, and a changed document ask about
  each image again; only one that changed is copied.
- **What shows.** The copy is drawn as a local file is, so its size, caption,
  lightbox and menu are the same. Until then its place says "Loading…", or why
  it can't be shown. After a dropped connection the images that didn't arrive
  are asked for again on their own.
- **Where copies are.** A private folder under the temp directory. Images go when
  the app quits; opened attachments stay, since another app may have them open.

## Videos (`changelog-video`)

`![caption](assets/<entry>/demo.mp4)`, what `shelbi changelog add --video` and
`attach --video` write, is a video: `mp4`, `m4v` or `mov`, told from an image by
its extension (`shelbi_state::changelog::has_video_extension`). Its frontmatter
`kind` is `file`, since a version of Shelbi from before this reads only `image`
and `file`; that version lists it under the entry, where a click opens it.

```
 at rest                            playing, the pointer over it
 ┌─────────────────────────────┐    ┌─────────────────────────────┐
 │                             │    │                             │
 │             ( ▶ )           │    │                             │
 │                       0:12  │    │ ❚❚ ━━━━━●──────  0:05 / 0:12│
 └─────────────────────────────┘    └─────────────────────────────┘
 The highlight sliding              The highlight sliding
```

- **On macOS it plays in its place** (`src/views/changelog_video.rs`), at its own
  size or scaled down to the column, as an image is. A click plays it and another
  pauses it; so does Space right after a click, until another key or a press
  elsewhere, when Space is a page down again. The controls show while the pointer
  is over it or it's paused partway. The bar seeks as it's dragged. At the end it
  goes back to its first frame.
- **Elsewhere, and for a codec macOS doesn't have**, it's a card (a play button,
  the name, the size) that opens the system's player. The TUI writes
  `[video: caption]` where it sits and keeps its chip under Attachments.
- **Damaged or missing**, it's the placeholder an image has, with why.
- **What stops it.** Starting another video, in any window; scrolling it out of
  view; another page or tab, or a zoomed pane over the page; closing the window.
  Leaving the page lets go of its players, so it's at rest when you come back.
- **Never in a gallery or the lightbox.** A video between images splits them.

How it works:

- **Frames are drawn by gpui, not by a view over the window**
  (`src/platform/video.rs`). AVFoundation hands over pixel buffers
  (`AVPlayerItemVideoOutput`) and `Window::paint_surface` draws them in gpui's own
  scene, so they scroll, clip and stack with the page. An `AVPlayerLayer` would
  draw over menus and out of its pane. gpui 0.3.9's surfaces take one format
  (`420f`) and one matrix (BT.601) and have no corner radius; the module's docs
  say how each is met. No new crate: `objc2` message sends, and the frameworks
  linked by the module.
- **Cost.** A first frame is read off the UI thread, two at a time, once its place
  is within 200pt of the view, at no more than twice the size it can be drawn.
  Up to 24 are kept, and every size, so scrolling back doesn't move the page. A
  player exists only from a click to the end of the video or of the visit. Only a
  video that's playing asks for frames; with none, the page isn't drawn again.
- **A remote project's video** is the card, and nothing is copied until it's
  clicked: then `far_files` copies it as an attachment (50 MB), the card says
  "Downloading…" or why it failed, and it plays in place when it's here, unless
  the reader moved on. Another click tries again.
- **Tests**: `views/changelog_video_tests.rs` (over a fake reader and player, on
  every system), `app_changelog_video_tests.rs` (pages, tabs, windows, splits),
  `app_far_files_tests.rs` (the copy), and `platform/video.rs`, which reads a
  2 KB clip (`tests/fixtures/clip.mp4`) with AVFoundation itself. It was made
  with ffmpeg: four color quarters, one second, a silent sound track.
- **Real playback** needs the main thread, which no test has:
  `SHELBI_VISUAL_ONLY=changelog-video shelbi-desktop --visual-figma <dir>` plays
  the same clip, or the file `SHELBI_VISUAL_VIDEO` names, checks play, pause,
  seek and end, and saves a picture of each, and one under the lightbox.
