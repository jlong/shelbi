# Shelbi Remote design

Designs for Shelbi Remote's main screens, made for review before the app is built (task `rm-design`, plan [Shelbi Remote](shelbi-remote.md)). They follow the plan as approved: `rm-spike-core` had no findings in the docs when this was written (2026-12-29), so nothing here changes because of it.

## Where to see them

All 35 frames, each in dark and light side by side, are on one self-contained page, `index.html`, handed off with the `rm-design` task (the images are inlined, so the file opens anywhere). Every frame there has a label; the sections below use the same labels. The PNGs (2x, 70 files) and the HTML they were rendered from travel with it.

| Page section | Frames |
|---|---|
| iPhone screens | Add Machine: scan, Add Machine: confirm, Needs You, Projects, Project: Chat, Project: Issues, Project: Agents, Project: Jobs, Session, Issue detail, New issue, Review, Review: Accept, Review: Send Back |
| Connection states and app lock | Connection: connecting, Connection: asleep, Connection: too old, Connection: removed, App lock |
| Empty, loading, error and long content | Needs You, Issues and Session, each as empty, loading, error and long content |
| Android | Android: Needs You, Android: Session |
| iPad | iPad: Needs You, iPad: Session |

Sizes: iPhone 402 × 874 pt (iPhone 16 Pro), Android 412 × 915 dp (Pixel 8 class), iPad 1180 × 820 pt (11 inch, landscape).

Every machine, project and person in them is made up: machines `studio` (a Mac mini), `devbox` and `buildbox`; projects Fernwood, Marlin, Tidepool and Docs site; the user `sam`.

## Foundations

**Colors are the desktop's.** The screens use the desktop app's roles from `desktop/src/theme/palette.rs` (the Figma "03 Desktop" collection), with the terminal hues from `crates/shelbi-app/src/theme.rs`:

- Surfaces: the canvas (`#1e2330` dark, white light) behind terminals and full-screen states; the sidebar tint (`#f3f4f8` light) as the light screen background; the raised surface (`#2c3140` dark) for grouped rows; the board card (`#020303` dark, white light) for issue cards, so the Issues list reads as the desktop board.
- Text: loud, foreground and muted, at the desktop's opacities.
- Accent (`icon/select`): cyan `#62cdf6` in dark and pink `#f21478` in light, as on the desktop. It marks the selected tab, the cursor, progress and the send button.
- Buttons: the desktop's tinted styles. Primary (cyan tint) for the main action of a screen, Success (green tint) for Accept and Yes, Danger (pink tint) for Send Back, No and Remove. Only a confirmation that merges gets a solid green button.
- Status: the board's glyphs and colors. In Progress in the accent, Review purple, Done green, Ready and Backlog gray.

**Type is the desktop's, a size up for touch.** Geist and Geist Mono, the fonts the desktop bundles, with its weights. Body 16 pt (desktop 14), metadata 14 (13), section headers 12 pt semibold capitals like the desktop's status headings, large titles 32 pt bold. Terminals use Geist Mono at 11.5 pt, which fits 54 columns on a 402 pt phone and still reads.

**Icons are the desktop's.** Its Heroicons outline set, its status glyphs and its robot glyph for agents. The few icons the desktop doesn't ship (bell, microphone, moon, QR code, Face ID, fit) are drawn in the same 1.5 pt stroke.

**Navigation and controls are each platform's own.**

- iPhone: the current floating tab bar and round glass buttons, large titles, sheets with a grabber, and a centered alert for the one destructive confirmation.
- Android: Material 3's top app bar, a navigation bar with the pill indicator, tonal buttons, a tab row in a project and the gesture bar.
- iPad: a sidebar listing Needs You and each machine's projects, with the content beside it.

## Navigation

- **Three tabs**, as in the plan: Needs You, Projects and You. Needs You carries a badge with its count.
- **A project is pushed** from Projects, or from a Needs You row, and shows **Chat, Issues, Agents and Jobs as a segmented control under its title** (a tab row on Android). The plan's text mockup drew them as a second bottom tab bar. The control moved to the top because Chat and every session need the bottom edge for the key row and the message box, where the thumb and the keyboard are, and two bottom bars stacked would leave no room.
- **A session is pushed full screen**, without the tab bar.

## The screens

**Add Machine: scan.** A camera view with the code framed, the two ways to show the code (Settings ▸ Phones ▸ Add Phone, or `shelbi remote pair`, with a copy button), then Enter Details Instead and On Tailscale SSH, the two ways in without a code.

**Add Machine: confirm.** After the scan, before anything is written: the machine and user, then three facts in plain words. The host key matches the code, so there is no fingerprint question. The phone's key is made in the Secure Enclave and never leaves it. The key can run only `shelbi relay`. Under them, the plan's warning that a paired phone has the same power as you on that machine, and where to remove it.

**Add Machine: enter details.** Not drawn; decided in review of `rm-ios-shell`. One text box for the pairing link, with a Paste button, and no separate fields for host, user, port and key: nobody can type a one-time key, and the link carries the host key. It says where the link comes from (run `shelbi remote pair --url` on the machine) and leads to the same confirm screen as a scan. It says plainly when the link has expired, isn't a pairing link, or comes from a newer Shelbi. The same box takes a Tailscale SSH machine's link (`t=1`), which also carries the host key, so there is no fingerprint question there either. The link holds a one-time key: the app keeps it in memory only, never logs it, and clears the box after use.

**Add Machine: on Tailscale SSH.** Not drawn; decided in review of `rm-ios-shell`. It suggests scanning the code or pasting the link first, and offers the machine's address and user as the fallback. In the fallback the app reads the host key before signing in or sending anything, and shows its type and its fingerprint in OpenSSH's `SHA256:` form, says to compare it with the one on the machine (with the `ssh-keygen -lf` command to run there), and makes the user confirm. Cancel is the default. Once confirmed the key is pinned, and a changed one stops the connection as on any other machine, with no "trust the new key" button there.

**Connection: host key changed.** Not drawn. The machine presented another key than the one it paired with, so the app stopped before signing in. It shows both fingerprints and the address that answered, says that this happens when a machine is set up again and also when something else answers in its place, and offers only removing the machine from the phone (then pairing again) or Try Again. There is no button that trusts the new key.

**Needs You.** The home screen. Items are grouped by project, with the machine beside it, newest first. Each row says who (the orchestrator, a workspace, a job), the issue, the question or result, and how long ago. Kinds have their own glyph: a question, a permission dialog, a review (the Review status glyph) and a failure. A permission can be answered in place with Yes or No; anything longer opens the session. The footer says which projects are quiet and which machines are asleep, so a short list is never mistaken for a missing one.

**Projects.** Projects under their machines. Each machine's header shows its connection (Connected, Asleep) and how it is reached (Tailscale, Tailscale SSH, home Wi-Fi); each project shows what needs you and what is working, and a Zen pill when Zen Mode is on. An asleep machine's projects are dimmed with when it last answered. Add Machine is here and in the navigation bar.

**Project: Chat.** The orchestrator's own session, the same terminal as any session. When the orchestrator offers numbered choices they also appear as buttons above the key row.

**Project: Issues.** One column at a time: status chips across the top with their counts (In Progress, Review, Ready, Backlog, Done), and the column's cards below in the desktop board's card style: title, slug, workflow badge, workspace, time, and whether the agent is working or needs you. **+** adds an issue.

**Project: Agents.** Zen Mode's switch first, then the orchestrator, the workspaces (with their issue and state: working, asks permission, in review, free) and shells, with New Shell.

**Project: Jobs.** Running jobs with a progress bar against their estimate. Finished jobs with their result, and for a failure its last lines of output.

**Session.** The real terminal, with a proper text box under it (dictation and multi-line editing; the message goes in as one paste) and a scrollable key row (esc, tab, ctrl, arrows, `|`, `/`, `~`). A banner says the session is fitted to the phone, how many columns the other side sees, and offers Give Back. A permission dialog the terminal shows is also offered as buttons: Yes, Always for npm, No.

**Issue detail.** An issue that is ready to start: status, workflow, title and slug, its fields (workspace, agent, creator, dependencies), the body and the acceptance criteria. Move and Start are fixed at the bottom.

**New issue.** A sheet over the board: title, description (with dictation), Backlog or Ready, workflow, and Start now on the next free workspace.

**Review.** The agent's summary first (its result's first line in bold), then the checks, then the changed files with their line counts and View Diff (read-only in the first release). Send Back and Accept are fixed at the bottom, side by side, Danger and Success.

**Review: Accept.** Accepting merges, so it asks once and says what will happen: it squash-merges the pull request into main on that machine and moves the issue to Done, and it can't be undone from the phone.

**Review: Send Back.** A sheet for the note the agent gets, which says that the issue moves back to In Progress and that the branch and pull request stay.

**Connection: connecting.** Reopening the app shows the last summary at once, dimmed, under a banner that says which machine it is reaching and where it is in signing in. The plan doesn't keep the phone connected in the background, so this is the screen people see most often after Needs You.

**Connection: asleep.** A machine that doesn't answer says so plainly and says when it last did (the plan's answer to "the hub is asleep"). For a Mac it says that it must be awake with Remote Login on.

**Connection: too old.** The plan's message: "Shelbi on buildbox needs 0.19 or later", the version it runs, and the update command with a copy button.

**Connection: removed.** The phone's key was removed on the machine: it says where that happened, that nothing from the machine is kept on the phone, and offers Pair Again or removing the machine from the phone.

**App lock.** The app's icon over a blurred screen, why it locks (a paired phone can type into your shells), Unlock with Face ID and Enter Passcode. On by default, as the plan says.

## States

**Needs You**

- *Empty*: "Nothing needs you", with each machine and its connection and a count of what is working, so the empty list can be trusted.
- *Loading*: placeholder rows under a banner naming the machines being reached.
- *Error*: per machine, in place. The items from machines that answered stay; the one that didn't gets a row with the reason ("didn't answer at devbox.tail4e2a.ts.net:22 within 10 seconds. Is Tailscale on for this phone?"), Try Again and Details.
- *Long content*: questions clamp to three lines, long project names wrap in the header, issue slugs truncate, the badge counts past 9, and a project with many items ends in "9 more in Tidepool · Show All".

**Issues**

- *Empty*: per column ("Nothing in review"), with a way to the column that has work.
- *Loading*: placeholder chips and cards.
- *Error*: tells a machine that didn't answer apart from a tracker that didn't ("studio answered, but its issue tracker didn't"), with Try Again.
- *Long content*: titles clamp to two lines, slugs truncate, counts shorten (1.2k).

**Session**

- *Empty*: a new shell with only its prompt, and a hint about the two ways to type (the message box, or tapping the terminal to send keys straight in).
- *Loading*: reconnecting shows the last screen, dimmed, with when it is from, so the phone catches up from where it was.
- *Error*: the session ended. It shows the exit code and time, that the workspace and branch are still there, and offers Start Again and Show Last Output.
- *Long content*: someone else has the session open, so the phone follows their 132 × 40 size: a banner offers zoom, pan and Fit to Phone, and the message box grows to several lines.

## Android and iPad

**Android: Needs You** and **Android: Session** are the same content in Material 3: a large top title, cards with Material's larger corners, the navigation bar with its pill indicator, an app bar with back arrow and overflow menu in the session, and Fit to Phone as an app bar action.

**iPad: Needs You** has three columns: the sidebar, the list, and the selected item's session beside it, so a question can be answered without leaving the list. **iPad: Session** fits about 96 columns, keeps the project's segmented control in the toolbar and notes that a hardware keyboard types into the terminal. The full iPad split layout with keyboard shortcuts stays in phase 5, as the plan says; this is what a sidebar gives for free in the first release.

## Questions for review

1. **The light accent is pink**, as on the desktop (the selected tab, the send button, the cursor). Keep it, or use cyan in both modes on phones?
2. **Project sections at the top** (a segmented control) instead of the plan's bottom tab bar. Agreed?
3. **Answering a permission from Needs You** (Yes or No without opening the session) is quick, but it allows a command without seeing the terminal. Keep it, or always open the session?
4. **Choices as buttons** (the orchestrator's numbered options, a permission dialog's choices) depend on recognizing the agent's dialog. Where Shelbi can't, only the key row and the message box are there. The designs assume Claude Code's dialogs are recognized in the first release.
5. **Geist in the app** keeps the desktop's look but has to be bundled (it is under the OFL, as on the desktop). The other choice is the system font for text and Geist Mono only for terminals.

## What the designs need from the hub

For the API work (`rm-api`, `rm-session-size`), the screens read:

- For a Needs You item: its kind (question, permission, review, failure), project, machine, workspace, issue, a short excerpt, its time, and for a permission dialog its choices.
- For a machine: connection state, how it is reached, when it last answered, and its Shelbi version.
- For a session: its size, whether someone else is attached, and the additive input that doesn't claim the size.
- For a job: its estimate, elapsed time, result and last lines of output.
- For a review: the result summary, the checks and the changed files with line counts.

## How these were made

Plain HTML and CSS built from the theme values above, rendered at 2x by headless Chrome in a throwaway profile. The source, the render script and the page builder travel with the page (`src/`: `app.js` holds the screens, `render.sh` renders the PNGs, `build-index.mjs` builds the page). Nothing in the repository was changed.
