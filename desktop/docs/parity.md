# TUI parity

The TUI (`crates/shelbi-tui`) and the desktop app (`desktop/`) are two clients
over one model (`crates/shelbi-app`): the same command registry, the same
view models, the same daemon. This page is the parity record: the hand walk of
every command in both clients, the differences that are platform-specific by
design, the known gaps still open, and where each client displays every
field of every `shelbi_app::view` model.

How parity is kept is in [`../README.md`](../README.md#parity-with-the-tui):
exhaustive matches with no wildcard arm, a headless scenario test per command
(`crates/shelbi-app/tests/command_scenarios.rs`), a smoke test per front end
(the TUI's `every_registry_command_runs_from_the_palette`, the desktop's
`src/app_smoke.rs`), and the field tables below, which
`crates/shelbi-app/tests/parity_doc.rs` checks against the source: a new
public field fails that test until it has a row here.

## Command walk

Walked again on Omarchy on 2026-11-24 (`dl-parity`), the Omarchy column
below: the AUR packages `shelbi-bin` and `shelbi-desktop-bin` built with
`makepkg` from the `desktop-linux` branch, the app run from the packaged
files against a sandboxed Shelbi root (its own daemon and sessions, the
hub's socket variables unset), on Hyprland 0.56 with Omarchy's theme. The
sandbox had projects `pa` and `pb`, each with a local bare `origin`, a `dev`
workspace and a `review-1` slot, a fake `claude` agent, a task in review on a
pushed branch, and `editor: nvim`. The app was driven with real Wayland
input: `wtype` for keys and a `zwlr_virtual_pointer_v1` client for the
mouse, screenshots by `grim`. The keys are Linux's (`../README.md`, Keys,
clipboard and drops on Linux): Ctrl+Shift+K for the palette, Alt+N for the
sidebar rows. What it fixed and filed is in
[`status/dl-parity.md`](status/dl-parity.md).

Walked by hand on 2026-10-14 (`dt-parity-audit`) in both clients built from
this branch, against a sandboxed Shelbi root (its own daemon and sessions, the
hub's socket variables unset): projects `pa` and `pb`, a fake orchestrator
agent, a `dev` workspace and a `review-1` slot, a task in review on a real
branch, and the `editor` setting pointed at a script that records the path it
was handed. The TUI ran in a private tmux server and was driven through its
palette (Ctrl+Space, type, Enter); the desktop app was driven through its
native menus (AX presses), with the palette checked by hand too (Ctrl+Space,
"Activity", Enter). The smoke tests run every registry command through both
paths on every `cargo test`.

| Command | Registry id | TUI | Desktop | Omarchy |
|---|---|---|---|---|
| Orchestrator | `view:orch` | Chat attaches to the orchestrator session | Same (Go ▸ Orchestrator) | ✓ (Ctrl+Shift+O) |
| Issues | `view:tasks` | Board | Board (Go ▸ Issues) | ✓ (Ctrl+Shift+I) |
| Changelog | `view:changelog` | Added after this walk: the sidebar's Changelog row (its page is `changelog-tui`'s), with the desktop's timeline minimap at the page's left edge (`tui-changelog-minimap`, replacing `changelog-timeline`'s gutter): a tick a row per match (every page), the current entry's `━━`, a cyan tick and name per release the project's `releases:` tag glob matches; it slides with the reader, the ticks grow toward the pointer by whole cells, a one-line label names the nearest entry (title, then its day; none nearest a release), a click brings a tick's entry (a release's: its version header) to the top, loading pages, the wheel over its column scrolls it, and it holds until the pointer is 20 columns away; hidden under 60 columns. Version headers between entries: a rule, a `◀ v0.16.0` tag on a cyan tint and the date spelled out | The Changelog page (`changelog-desktop`: Go ▸ Changelog, ⌘L, the sidebar's Changelog; the timeline strip at the page's left edge, `changelog-tick-timeline` and after: a tick per match and a named link-colored one per release, magnified under the pointer with a hover label, click to jump, wheel and hold; a version header with a tag and the date between entries where a release falls; issue chips open the issue's detail, PR and URL chips the browser; an image scaled down to fit the column opens in a lightbox over the window, `changelog-lightbox`, and a right-click on any drawn image offers Download Image…, `changelog-image-download`, where the TUI draws images as their alt text; in a remote window images and attachments are copied from the project's machine, `remote-changelog-images`, where the TUI only opens a project on its own) | ✓ (Ctrl+Shift+L); the footer named ⌥↓/⌥↑ and ⌘F, fixed here to Alt+Down/Alt+Up and Ctrl+Shift+F |
| Documentation | `view:docs` | Added after this walk: the sidebar's Documentation row after Issues (📖); its tree, document view and keys are `docs-tui`'s | The Documentation (`docs-desktop-tree`, [`status/docs-desktop-tree.md`](status/docs-desktop-tree.md)): the sidebar's Documentation row after Issues (Heroicons `book-open`) pushes a VS Code style tree into the leading column (chevrons, indent guides, titles, folder emoji; arrows, Enter, F2 rename in place, Delete with Undo, ⌘N / ⇧⌘N, drag to move and to reorder folders, a context menu, a filter, the open folders kept per project) and the open document beside it, edited in place (`docs-desktop-document`, [`status/docs-desktop-document.md`](status/docs-desktop-document.md): saves through the hub, live reload and the changed-elsewhere bar, the toolbar's updated-by line and ⋯; headings in ContextStore's six sizes, the format toolbar's Heading menu and ⌥⌘0–6 setting a block's level, `docs-heading-levels`); the TUI tells the six levels apart by style (`markdown.rs` `heading_style`); a project without docs gets a one-click set-up. Both clients' palettes search the docs (a Documentation group and chip) and open a result in the Documentation (`CommandKind::OpenDoc`) | ✓ palette |
| Activity | `view:activity` | Feed, palette-only since the Changelog took its row | Feed, palette-only since the Changelog took its row | ✓ palette |
| Machines | `view:machines` | Machines view, palette-only | Machines view (Go ▸ Machines) | ✓ palette |
| Jobs | `view:jobs` | Added after this walk (`jobs-screen`, history in `job-history`): the project's awareness jobs, palette-only, in a five-column table (Description, Command, Status, Duration, Finished; `jobs.rs`): running jobs first, then the finished ones from the job history under a `Finished` row, a failed Status in bold red; the selected row's whole command under it. Enter opens the job's sheet over the table in the issue detail's centered box (`job-shell`, `job-sheet-pane`): `id · label` in its border, status and elapsed time, the running command's live terminal (attached read-only) or a finished one's saved output; ↑/↓ move the sheet to the next job, `c` cancels, Esc closes. A running job with an `--estimate` (`job-estimates`) draws a one-row block bar in its Duration cell (`4m 12s / 10m`), full in the overdue tone with Status `Overdue` past it; a finished one shows its duration against the estimate as text | Same table and `Finished` row (`views/jobs.rs`), a failed Status in red medium; the whole command in the Command cell's tooltip. Clicking a row opens the same sheet floating over the full-width table, drawn as the issue pane (`views/floating_pane.rs`: inset, width, resizable left edge, slide in and out), Header `id · label`, Status / Duration (with the estimate bar) / Command properties over the terminal; another row's click shows that job, ✕ and Escape close, and a Cancel job button while it runs. The same estimate text and `Overdue` status, with the bar as a thin line along the bottom of the row (`shelbi_app::estimate`'s fraction). A remote window says jobs aren't available yet | ✓ palette (empty: the sandbox ran no jobs, so the sheet wasn't opened) |
| Reminders | `view:reminders` | Added after this walk (`reminders-screen`): the project's `shelbi remind` reminders, palette-only and left out of the palette's default list until a query is typed (`rem` finds it), in a four-column table (Id, When, Reminder, Repeats; `reminders.rs`, drawn with the Jobs page's pieces in `list_screen.rs`): the pending ones soonest first under `Pending` (When in blue: `in 14m`, `tomorrow`), then the fired ones from the reminder history under `Fired` (`fired 20m ago`); the selected row's whole text under it. Enter opens the reminder's sheet over the table in the issue detail's centered box, as the job sheet does (`list_screen::render_sheet_frame`): `id · text` in its border, its status, its text, Due / Repeats / Created / Id; ↑/↓ move the sheet to the next reminder, `c` cancels a pending one, Esc closes | Same table and headings (`views/reminders.rs`, with the Jobs view's title, rows and list from `views/list_screen.rs`), the whole text in the Reminder cell's tooltip. Clicking a row opens the same facts floating over the full-width table in the shared floating pane the job sheet and the issue pane use (`views/floating_pane.rs`: inset, the window's resizable pane width, slide in and out), Header `id · text`, Status / Due / Repeats / Created / Id properties over the whole text; another row's click shows that reminder, ✕ and Escape close, and a Cancel reminder button while it is pending. A remote window says reminders aren't available yet | ✓ palette (`rem`; empty) |
| Workspace | `workspace:<name>` | Idle placeholder for an idle workspace; the agent when one runs | Same (Go ▸ Workspaces ▸ dev) | ✓ idle page and Shell; the sidebar's Alt+1 (⌃1 on the Mac) |
| Open review | `review:<id>` | Serving task: the review interface (panel, live server line, reviewer session) | Queued task: the "Load for review" slot dialog (Go ▸ Reviews ▸ … ▸ Open Review); a serving one opens the Review view | ✓ the slot loaded and served; Diff, Editor (the configured `nvim` in Ghostty) and Shell rows |
| Approve | `action:approve-review:<id>` | Reached the daemon; the sandbox's gated merge refused (no `origin` to push to) and the status line said so | Reached the daemon; refused (the slot never loaded the task) and the banner said so | ✓ reached the daemon; the gated merge refused (no `gh` PR for the local origin) and the notice said so |
| Reject | `action:reject-review:<id>` | Reason prompt; Ctrl+D sent it; the task went back to `todo` | Same (Reviews ▸ … ▸ Reject…) | ✓ reason prompt, Ctrl+D sent it, the task went back to `todo` and the review closed |
| Zen toggle | `action:toggle-zen` | First off-to-on shows the intro; confirm turned Zen on; again turned it off | Same; the View menu item relabels on/off | ✓ intro, then on; the sidebar pill relabels |
| New Issue | `action:new-issue` | Added after this walk (`new-task-dialog`), covered by both smoke tests: the New task overlay over the view (also the board's `n` and its `+ New issue`), Ctrl+Enter creates | The New task dialog over the window (`views/new_task.rs`; also the board's New issue and `n`, File ▸ New Issue…), ⌘Return creates; the window flashes the outcome | ✓ Ctrl+Enter created it; the footer said "⌘ Return to create", fixed here to "Ctrl+Enter to create" |
| Switch Orchestrator Provider | `action:switch-orchestrator` | Added after this walk (`orchestrator-provider-switch`), covered by both smoke tests and `overlay/orchestrator_switch_tests.rs`: palette-only and left out of the default list until a query is typed (`switch orch`); it shows the Orchestrator view with the Switch orchestrator dialog over it (`overlay/orchestrator_switch.rs`): "Now on" what runs, Harness and Model as the onboarding's pickers, the handoff sentence, the daemon's phase while it runs, and Cancel / Switch & reload (Keep <previous> / Try again after a failure). A landed switch closes it and the status line says so; the terminal reattaches to the new session | The chip at the Orchestrator view's top right (`Claude Code · Opus ▾`) and View ▸ Switch Orchestrator Provider… open the panel over the view (`views/orchestrator_switch.rs`, its pickers `views/harness_picker.rs`'s): the same fields, a spinner beside the phase, Cancel / Switch & reload; a landed switch closes it and the window flashes it (`app_orchestrator_switch_tests.rs`) | not walked: added after this walk |
| Switch Provider · <workspace> (<Agent>) | `action:switch-session:<workspace>` | Added after this walk (`session-switch-palette-key`), covered by both smoke tests and `the_palette_names_the_shown_sessions_switch_and_opens_its_dialog`: listed only while the main area shows a worker session (a working workspace's agent, a review's Review agent), found by typing (`switch`); it opens that session's Switch provider dialog, as its chip does. The global `switch_provider` key (Alt+S) opens the dialog of the session shown, the orchestrator's included, with no mouse; it is in Settings ▸ Keybindings' Global group | The same entry over a worker session, opening its panel (`open_worker_session_switch`); View ▸ Switch Provider… follows the session shown (the worker's, the orchestrator's over its view, gray elsewhere) beside Switch Orchestrator Provider…; Alt+S opens the shown session's panel (`app_orchestrator_switch_tests.rs`) | not walked: added after this walk |
| Error log | `action:error-log` | Overlay ("No errors logged.") | Same (View ▸ Error Log) | ✓ ("No errors logged.") |
| Settings | `action:settings` | Added after this walk (`tui-settings-shell`), covered by both smoke tests: Settings over the view, its sidebar in the sidebar's column (also `,` in the sidebar and the ⚙ beside the project title) | The existing Settings, on the page last used (Shelbi ▸ Settings…, ⌘,) | ✓ Ctrl+Shift+, (Shift+comma arrives as `<`); pages on Alt+1 to Alt+9 |
| Change Theme… | `action:change-theme` | Added after this walk (`themes-tui`, `themes-per-mode`): Settings over the view on Appearance, the theme list taking the keys on the active mode's section | Added after this walk (`themes-desktop`, `themes-per-mode`): Settings ▸ Appearance, its galleries taking the keys (an arrow previews, Return keeps, Esc puts the kept theme back); also View ▸ Change Theme… | Not walked |
| Switch Project | `action:switch-project` | Fixed here: was a switch to an empty project name; now the palette's Projects column, focused | The tab bar's `+` menu: the projects that aren't open, then Add project (File ▸ Switch Project…) | ✓ a New tab with the launch screen; it doesn't take keys until clicked (filed) |
| Switch to a project | `action:switch-project:<slug>` | The client moves to `pb`, and back | The window switches to `pb` in place, and back to where `pa` was left (File ▸ Open Project ▸ pb; `dt-switch-project-in-window`) | ✓ tab clicks and Ctrl+Shift+1 to 9 |
| New Window | `action:new-window` | Not offered: the registry lists it only for a multi-window client (`CommandModel::multi_window`); the TUI's arm says to run `shelbi` in another terminal | A second window whose only tab is a New tab on the launch screen, cascaded off the frontmost (File ▸ New Window, ⌘N, and the palette; `desktop-new-tab-window-shortcuts`). File ▸ New Tab (⌘T) adds the window's New tab, as the tab bar's `+` does | ✓ Ctrl+Shift+N; Hyprland tiles the second window. Close Window is Ctrl+Shift+W. New Tab is Ctrl+Shift+T |
| Switch Machine… | `action:switch-machine` | Not offered: the registry lists it only while a client's machine switcher shows (`CommandModel::switch_machine`, which the TUI never sets); the TUI's arm says the terminal client runs on one machine and names `shelbi remote connect` | Added after this walk (`ms-command`), covered by both smoke tests, `switch_machine_opens_the_switcher_only_on_the_desktop` and `the_palette_switches_and_disconnects_machines`: opens the machine switcher's menu at the tab bar's left, the window's machine lit (View ▸ Switch Machine…, ⇧⌘M, ⌘ tapped twice on macOS, the palette, which also lists Switch to <machine> for each other machine and Disconnect from <machine> for each held remote). All of it is there only while the switcher shows: a Mac with no remote sees no change, and ⇧⌘M goes on to the focused view | Not walked: Ctrl+Shift+M (free there: Linux has no Minimize). `ms-qa` had no Omarchy host; `desktop-linux-ci` builds, lints and tests it on Ubuntu (`status/machine-switcher.md`) |
| Simulators… | `action:simulators` | Added after this walk (`sim-pane`), covered by both smoke tests and `simulators_reach_the_host_with_or_without_a_project_here_or_remote`: the palette lists this machine's simulators, each with its system, id, state, project and who started it, and Stop stops one. The TUI doesn't draw simulators, so it has no Open in Pane | Same list, with Open in Pane, which splits the page and shows the simulator live (View ▸ Simulators…). In a remote project's window it lists that project's, on its host and its host's other machines (`sim-remote-window`), and a pick opens there. The load menu's Simulator › opens one in the new pane, iOS or Android (`sim-android`): an Android pane's header has Back, Home and Recents | Not walked: Linux has no iOS simulators, and Android's aren't supported there yet; a pane there shows screenshots |
| Print… | `action:print` | Not offered: the registry lists it only while a client says something printable has the focus (`CommandModel::print`, which the TUI never sets); its arm says to print from the Shelbi app | Added after this walk (`print-documents`), covered by `app_print_tests.rs` (the smoke fixture focuses a shell pane, which prints nothing): File ▸ Print… (⌘P), the palette's Print Document… / Print Issue… / Print Result… / Print Entry…, the document ⋮ menu and the task pane's More ▸ Print…, and Print… beside a Changelog HTML attachment. The system print dialog (macOS: a sheet over the window); gray while a terminal, the board, a diff or Settings has the focus | Not walked: Linux opens the page in the default browser, whose print dialog it opens |
| Split Right / Split Down | `pane:split-right`, `pane:split-down` | Added after this walk (`sp-commands`; the split itself is `sp-tui-split`'s), covered by the smoke test and `split_right_from_the_palette_reaches_the_pane_host`: listed while another pane fits (`PaneModel::can_split`, not over Settings, where the pane keys don't reach either); the pane host splits the focused pane and opens the palette on the load menu, as Alt+\\ and Alt+- do. Each pane row shows its key from the `pane` keymap | Added after this walk (`sp-commands`; the split is `sp-desktop-panes`'), covered by both smoke tests and `split_right_from_the_menu_and_palette_reaches_the_pane_host`: the same, through the tab's `PaneSet` (Window ▸ Panes ▸ Split Right ⌘\\, Split Down ⇧⌘\\, the palette). Listed for a project or shell tab, not the New tab, the chooser or a remote tab whose machine isn't up | Not walked (Ctrl+Shift+\\, Ctrl+Shift+Alt+\\) |
| Close Pane | `pane:close` | Added after this walk (`sp-commands`): listed while a session pane has focus; closes it (a busy one asks first, as Alt+w does), ending its session | Added after this walk (`sp-commands`): the same (Window ▸ Panes ▸ Close Pane, labeled ⌘W, which closes the focused pane before the window) | Not walked (Ctrl+Shift+W) |
| Focus Pane Left / Right / Up / Down, Focus Next / Previous Pane | `pane:focus-{left,right,up,down,next,previous}` | Added after this walk (`sp-commands`): listed with two panes or more; the shared `Layout::arrange` moves focus, as Alt+h/j/k/l and Alt+o / Alt+Shift+O do | Added after this walk (`sp-commands`): the same (Window ▸ Panes, ⌥⌘ arrows, ⌘] / ⌘[) | Not walked (Ctrl+Alt+arrows, Ctrl+Shift+] / [) |
| Resize Pane, Swap Pane (each Left / Right / Up / Down) | `pane:resize-*`, `pane:swap-*` | Added after this walk (`sp-commands`): listed with two panes or more, left out of the default list until a query is typed; 2 cells a step | Added after this walk (`sp-commands`): the same, 5% a step (Window ▸ Panes, ⌃⌘ arrows, ⌥⇧⌘ arrows) | Not walked |
| Zoom Pane / Unzoom Pane, Equalize Panes | `pane:zoom`, `pane:equalize` | Added after this walk (`sp-commands`): listed with two panes or more; Zoom reads Unzoom Pane while a pane is zoomed | Added after this walk (`sp-commands`): the same (Window ▸ Panes, ⇧⌘↵, ⌃⌘=) | Not walked |
| Add project | `action:add-project` | Form with detection and the derived id; cancelled before creating (submit would launch a real agent). Since `unify-project-create` the form is the four steps every front end shares (`shelbi_app::new_project::Step`; `overlay/add_project.rs` over `shelbi_app::overlay::add_project`): the folder (Continue runs `project_create::check_folder`, then shows its Git choice (Initialize Git here, the default, or Use it without Git; `GitSetup`, since `create-without-git`) and its pick-up offer before the next Continue takes them; initializing Git, that Continue reads what the first commit would hold, `shelbi_app::first_commit`, and lists files worth a look under a "Commit these files anyway" checkbox), Agent defaults (the detected runner preselected), Issues (GitHub preselected for a GitHub origin, its `gh` preflight on Continue), and where settings live (the recommendation and why), each "Step N of 4" (of 3 without Git, which has no Issues step) with Back and Continue / Create Project, by keys and mouse; Create Project hands `Form::plan` to `project_create::create_project` | The Add Project wizard's own window (`dt-add-project-wizard`): the same four steps over `shelbi_app::add_project_wizard` (the folder box with the same Git choice as radio rows, its pick-up checkbox and the first commit's list and checkbox, Agent defaults, the Issues cards with the repo field and an off-thread preflight, the settings cards with the recommendation line), then Create Project through the same `project_create::create_project`, its checklist, and the created workflows, whose Okay opens the project on its Orchestrator; also File ▸ Add Project…, the switcher and the chooser | ✓ all four steps; Browse is the portal's GTK folder chooser; cancelled before Create |
| Add project ▸ Agent defaults | (step 2 of `action:add-project`, and of the first-run flow that creates a project) | Default Harness and Default model as the onboarding's pickers (`picker.rs`: the box, its menu, ← →, "Custom model…"), over the form's shared `HarnessPicker`; the choice rides `Form::plan` into `project_create::create_project` (`shell/mod.rs` `submit_add_project`, `launch/mod.rs` `submit_project`) | The same two pickers (`views/harness_picker.rs`, shared with the onboarding) over the wizard's `HarnessPicker` (Figma 2720:33054); the choice rides `CreateRequest::plan` into `project_create::create_project`. Both clients refuse a generic default inline (a new project declares no generic runner) | ✓ (Claude Code preselected) |
| Connect to Remote Session… | `action:connect-remote` | Not offered until its dialog lands (`launch-tui`; the registry lists it only for a client with `CommandModel::remote_connect`) | Added after this walk (`launch-desktop`), covered by the smoke tests: the Connect to Remote Session dialog over the window (Shelbi ▸ Connect to Remote Session…, the palette); over the launch window with no project window. One press opens every project open there, where the TUI, whose far client shows one, picks it from a list first | ✓ the dialog (no SSH host in the sandbox to find sessions on) |
| Show Launch Screen | `action:launch-screen` | Not offered until its launch screen lands (`launch-tui`, `CommandModel::launch_screen`) | Added after this walk (`launch-desktop`): the launch window, or the open one to the front (File ▸ Show Launch Screen, the palette) | ✓ the launch window, tiled beside the project window |
| Open in Terminal View | `action:open-terminal-view` | Not offered: the registry lists it only in a native remote window (`CommandModel::remote_host`), and a remote project opens in the TUI over `ssh -t` already; the TUI's arm focuses the main area and says it is the terminal view (`rw-remote-cutover`) | Added after this walk (`rw-remote-cutover`), covered by the scenario and `app_remote_tests`: View ▸ Open in Terminal View and the palette open the far TUI over `ssh -t` in a window beside the native one; gray in a window on this machine | ✓ not listed for a local project, as on the Mac |
| Edit Project Settings | `edit:project` | Made real here: the editor ran on `projects/pa.yaml` with the terminal handed over (checked with `vi`), then the shell repainted | Made real here: the editor ran on the same path ("Opened pa.yaml in …") | ✓ `nvim` on `projects/pb.yaml` in a Ghostty window (`xdg-terminal-exec`) |
| Edit an agent | `edit:agent:<name>` | `agents/developer/instructions.md` | Same path | ✓ `agents/developer/instructions.md` |
| Edit Zen Mode | `edit:zenmode` | `zenmode.md` | Same path | ✓ `zenmode.md` |
| Edit Workflows | `edit:workflows` | The `workflows/` directory | Same path | ✓ the `workflows/` directory |
| Detach | `action:detach` | The TUI exits; every session keeps running | The app quits; every session keeps running | ✓ the app quit; the orchestrator session and the daemon kept running |
| Detach Other Clients | `action:detach-others` | Detached the desktop app ("Detached 1 other window.") | Detached the TUI | ✓ detached the TUI ("Detached 1 other window.") |
| Quit Project | `action:quit-project` | The TUI exits and the daemon closes the project (see Known gaps for the handoff) | Confirmation sheet, then the orchestrator's handoff, its session ends; the window stays and switches to the neighbor tab (else another open project, else the empty-state chooser), the project's tab going from every window; also a tab's `×` and File ▸ Close Project…; `pb` kept running | ✓ tab menu ▸ Close Project; the window went to the chooser after the 30s handoff wait. Its confirmation was gpui's unstyled fallback, clipping its text: replaced here by the app's dialog |
| Close All Other Projects | `action:close-other-projects` | Added after this walk (`tab-context-menu`), covered by both smoke tests and `close_other_projects_*` in `shell/mod.rs`: listed while another project is open (`CommandModel::open_others`); one confirmation dialog (`overlay/close_others.rs`) names them, then each quits through the daemon off the UI thread and the status line says how it went; the TUI stays on its project | Added after this walk (`tab-context-menu`): listed while the window has another tab; one confirmation sheet names them, then each quits through Close Project's path and its tab goes from every window, the window staying on its project; also File ▸ Close All Other Projects… and a tab's context menu (keeping that tab's project) | ✓ palette and tab menu; the other window moved to the remaining project, keeping its Settings page |
| Quit Shelbi | `action:quit-shelbi` | Every sandbox session ended and the sandbox daemon stopped | Not pressed in this walk: the TUI's Quit Shelbi had already stopped the sandbox. The smoke test runs it through the palette and the menu; its confirmation sheet is the one Quit Project showed (`confirm_quit_shelbi`) | ✓ every sandbox session ended and the daemon stopped. The palette also listed the menu's client quit as a second "Quit Shelbi": renamed here to "Quit (agents keep running)" |
| Open a searched issue | (palette search) `action:open-issue:<id>` | Added after this walk (`changelog-palette-search`): the board's detail popover over the view the palette opened from (read off the UI thread when the issue is past the board's first history page), as a Changelog issue link opens it | The issue's detail on the board, as a Changelog issue chip opens it | ✓ |
| Open a searched Changelog entry | (palette search) `action:open-changelog-entry:<id>` | Added after this walk: the Changelog page, its search cleared, the entry unfolded, focused and at the top | The Changelog page, its search cleared, the entry at the top of the list | ✓ |
| Move a card | (board) `MoveIssue` | ⇧L / ⇧H moved `backlog` ↔ `todo` | Same keys (and drag and drop); the task pane's Status picker (`dt-task-inline-properties`) | ✓ ⇧L; drag and drop with a real mouse (a synthetic drag didn't start one) |
| Reorder a card | (board) `PrioritizeIssue` | ⇧K moved a card to the top | Same keys (and drag within a column); the task pane's Priority picker, a 1-based place sent as its 0-based slot | ✓ ⇧K |
| Change workflow | (board) `SetIssueWorkflow` | Not on the TUI board (see Known gaps); a palette-less effect would reach `dispatch_effect`'s `EditIssue` arm | The task pane's Workflow picker; a workflow without the issue's status is offered disabled with why (`shelbi_app::task_properties`) | ✓ the pane's Workflow picker (Task → Subtask) |
| Assign | (board) `AssignIssue` | Not on the TUI board (see Known gaps) | `a`: workspace picker; `@dev` written | ✓ `a`, `@dev` |
| Start | (board) `StartIssue` | Not on the TUI board | `s`: dispatched to `dev`; the sandbox agent never confirmed, so the daemon rolled it back | ✓ `s` dispatched to `dev`. Start right after Assign was refused as changed elsewhere; the retry worked (filed) |
| Edit | (board) `EditIssue` | Not on the TUI board | `e`, More > Edit description, the palette: the pane's body editor takes the keys, caret at the end (no edit mode: the title and body are always editable in place, `dt-task-wysiwyg-editor`) over the shared draft (`shelbi_app::issue_edit`): saves itself after a pause, ⌘S saves at once, Esc hands the keys back saving | ✓ `e`, saved on Esc |
| New issue | (board) `AddIssue` | Not on the TUI board | `n`: form; the issue was created in `backlog` | ✓ `n` |

## Platform differences (by design)

- **Machine switcher** (`Plans/desktop-machine-switcher.md`): desktop only. A
  desktop window moves between this Mac and the remotes the app is connected
  to, each window on one machine with its own tabs there, through the switcher
  at the tab bar's left, View ▸ Switch Machine… (⇧⌘M, Ctrl+Shift+M on Linux),
  ⌘ tapped twice on its own (macOS only: Super is the window manager's
  elsewhere) and the palette's Switch to and Disconnect rows. The TUI is one machine per
  terminal: a remote project opens there over `ssh -t` (`shelbi remote
  connect`), so its registry model never offers Switch Machine…. With
  Tailscale, a machine that is offline says so there, on its screen, in the
  palette and on the New tab (`tn-switcher`).
- **Tailnet machines** (`Plans/tailnet-machines.md`). The same list
  (`shelbi_app::launch::tailnet_peers`), in the same order, from each client's own
  control: the desktop's Tailnet button in Add machine and Connect, and "On your
  tailnet" on its New tab (`tn-picker-desktop`); Ctrl+T in the same two fields in
  the TUI, which has no New tab (`tn-picker-tui`). Set Up, Install Shelbi and
  Update (`tn-setup-ui`), what a failed Test connection adds (`tn-ping`), and
  "devbox is offline · last seen 2h ago" before a failed connection's error
  (`tn-qa-ab`) are the same in both. The desktop's machine screen adds the
  ping's line too; the TUI has no machine screen.
- **Previous place, ⌘`** (`cmd-backtick-machines`): desktop only. The app
  keeps a most-recently-used list of places, a place being a window on a
  machine. ⌘` goes back to the last one (another window comes forward, or the
  same window switches machine as a switcher pick does); held, each ` walks
  further back and letting go of ⌘ commits; ⇧⌘` walks the other way; a quick
  double tap (300 ms) goes back to where the walk began and opens the machine
  switcher's menu there. Closed windows and red or disconnected remotes are
  skipped; with no remote in use it is most-recent window switching. Window ▸
  Previous Place and Next Place carry the chords; the window takes them ahead
  of a focused terminal. On Linux the chords are Ctrl+Shift+` and
  Ctrl+Shift+Alt+` (the ⌘ to Ctrl+Shift rule would fold ⇧⌘` into the first).
  The TUI has one machine and one window per terminal, so it has no places.
- **Pane keys** (`Plans/split-panes.md` 3.2): both clients run the same pane
  commands (`shelbi_app::panes::PaneCommand`) from the palette, and the
  desktop from Window ▸ Panes too (the TUI has no menu bar). The keys differ
  by design: the TUI's are Alt chords in its `pane` keymap context, rebindable
  in `keys.yaml`, shown beside each palette row; the desktop's are fixed app
  chords (⌘\\, ⌥⌘ arrows ...) with a Linux column of their own, shown on the
  menu items (its palette draws no key column).
- **Split panes belong to a page** (`splits-per-page`): both clients keep a
  layout for each item of the sidebar (`shelbi_app::panes::Page`), hide it
  when another page shows and bring it back as it was, and follow the same
  rules for a page that goes away. Settings has no splits in either. They
  differ on a result issue: the desktop's result card is a page, with a layout
  of its own, while the TUI draws the card over the page it was opened from,
  whose splits stay.
- **The focused region** (`focus-background`): the desktop puts the region
  that has the keyboard (the nav, the main area, or one pane of a split) on
  the `canvas` color and every other on `sidebar`, terminals' default
  background included (`theme.md`, "The focused region"). The TUI keeps its
  own cues, the focused pane's border and the sidebar's selection: its
  backgrounds are the user's terminal's, which it doesn't repaint.
- **Setting the docs up** (`docs-setup-progress`): both clients draw
  `shelbi_app::docs_setup::SetupProgress`, in the Documentation and in
  Settings ▸ Documentation: the hub's own steps (`DocsStatus.setup`, asked for
  twice a second), the slow note after 10 seconds, and a failure's step and
  reason over Back and Try Again. The desktop marks a waiting step with a
  ring; the TUI leaves it blank and spins the braille frames.
- **A document's file is named after its title** (`docs-filename-follows-title`):
  the hub renames it, so both clients only follow. The TUI's `n` asks for a
  title; the desktop makes `Untitled.md` and the name typed over its row is its
  title. The desktop's saves while typing (`SaveKind::Typing`) let the hub wait
  for the title to rest before it renames the file; ⌘S, leaving the document and
  the TUI's `$EDITOR` rename it at once (`SaveKind::Edited`). Both keep the
  open document, the selection and the open folders on what moved
  (`DocsTree::follow`), and open an old path (`docs:` link) where the document
  is now.
- **The document editor's keys** (`docs-contextstore-shortcuts`): the desktop
  edits a document in place (`views/doc_editor`, over
  `shelbi_app::markdown_edit`) and takes ContextStore's typed triggers and
  chords, so moving between the two needs nothing relearned. Typed at a
  line's start: `#` to `######` and a space for Heading 1 to 6 (also at the
  start of a heading's text, which takes that level), `> `, `- ` `+ ` `* `
  `• `, `1. ` (any number), `[ ] ` `[x] ` `[] ` (in a bullet item too),
  ```` ```lang ```` and a space or Return, `---` `*** ` `___ `, and `|3x4| `
  for a table; inline, closed `*` `_` `**` `__` `` ` `` `~` `~~` and image
  Markdown. Each is two undo steps: ⌘Z takes back the conversion and leaves
  the characters as typed (`markdown_edit::rules`). Chords: ⌘B ⌘I ⌘E, ⌥⌘X
  (and ⇧⌘X), ⌘K, ⌘F (a find field over the text: every match highlighted,
  the current one and the count, Return / ⇧Return or its arrows step through
  them, Esc or its ✕ closes), ⌥⌘0 to ⌥⌘6, ⇧⌘B, ⌥⌘C, ⌥⌘7 / ⌥⌘8 (and ⇧⌘7/8/9),
  ⇧Return, Tab / ⌘] and ⇧Tab / ⌘[ (list nesting, or the next and previous
  table cell, its text selected), Return or ⌘Return in a table to leave it, Backspace at a
  heading's start one level down, ⌘Z ⇧⌘Z ⌘Y. On Linux ⌘ is plain Ctrl in
  each (Ctrl+B, Ctrl+Alt+X, Ctrl+Shift+7, Ctrl+Y), as in GTK's text fields.
  While the editor has the keys it keeps ⌘K (the palette's elsewhere), ⌘I
  (Issues) and ⌘F (the tree's filter); on Linux, Ctrl+Shift+7 to 9 (the
  tab chords there) too. A table is edited in its grid
  (`docs-editable-tables`): a click or an arrow key puts the caret in a cell,
  ⇧Return is a line break in it (`<br>`), and a pipe typed there is escaped.
  The bar under the table adds a row above or below the cell or a column to
  its left or right, deletes its row or column, and shows the table as
  Markdown to edit instead. The TUI has no in-place editor: `e` hands the document to
  `$EDITOR`, whose keys apply there.
- **Orchestrator onboarding** (`orch-onboarding`): the same three steps,
  copy and saves in both clients (`shelbi_app::onboarding`). Default model
  ends with "Custom model…" (`shelbi_app::harness_picker::CUSTOM_MODEL`) in
  both, as both agent editors' Model does: the TUI types the name in the
  box, the desktop in a field under the picker (`views/harness_picker.rs`
  `CustomModel`; Return sets it, Esc closes it). The TUI walks the steps
  by keys (Tab, arrows, Enter, Esc for Back) as well as the mouse.
- **Agent defaults** in the new-project flow (`project-defaults-step`): the
  same step, copy, order and saves in both clients, on the onboarding's
  shared picker model (`shelbi_app::harness_picker`). As in the onboarding,
  Default model ends with "Custom model…" in both. The desktop wizard's
  three steps are screens of its own window; the TUI's are pages of its Add
  project dialog.
- **OpenCode's models** (`opencode-ui-detection`): every Default model and
  Model picker lists what the installed OpenCode reports
  (`shelbi_app::opencode_models`: a private `opencode serve` read once per
  process off the UI thread, 5 s deadline, `opencode models` as the
  fallback), with "Custom model…" the only way while it can't answer. The
  TUI redraws every frame, so its list appears when the probe answers; the
  desktop's views wait on it off the UI thread and redraw
  (`harness_picker::watch_opencode_models`).
- **Diff comments, sending and revert** (`native-diff-view`): shared state and
  workers, so the same keys, status line and refusals in both. `gY` in a review
  asks each client for its own Reject prompt (`DiffOut::Reject`,
  `DiffViewEvent::Reject`), and Reject from the panel or palette starts from the
  unsent comments: the TUI reads them as it opens the prompt, the desktop fills
  an already open prompt when its read comes back, since a project on another
  machine answers over a relay. A revert's question is the status line in both.
- **View Diff's wait** (`review-diff-loading-state`): both clients draw the
  shared `shelbi_app::review::diff_load::DiffLoad`, with the same "Loading
  diff…", 15s limit, cause and retries. The desktop's Retry is a button; the
  TUI's is a clickable row and the `r` key. Selecting View Diff again retries
  in both.
- **A task's PR in the diff view** (`native-diff-view`): both clients draw
  `DiffState::pr_row` (the description block), `DiffState::thread_tag` (where a
  GitHub thread stands) and `DiffState::pr_info_rows` (the `i` panel), in tones
  each maps to its own colors. GitHub's threads are ordinary `Row::Thread` rows.
  `gh` runs on the project's machine, through `DiffBackend`, so a window on a far
  project reads and writes through that machine's daemon.
- **Shelbi's own diff view** (`native-diff-view`): both clients draw
  `shelbi_app::diff::DiffState` and read keys from the `diff` keymap context,
  with the same modes, status line and help contents. Where they collide with
  a global, the diff wins while it has the keyboard (`DiffState::wants_key`). On
  the desktop that's `Ctrl-p` over the window's palette chord, whose Ctrl+Space
  and ⌘K still work. The desktop adds the mouse: a click places the cursor, a
  chevron folds, the wheel scrolls both ways, a file row jumps and its check marks
  viewed, palette rows and the `Commits: all ▾` button click, a click off an
  overlay closes it. Asking for the desktop's diff hands it the keyboard, and Esc
  with nothing held gives it back to the panel. The TUI (`shell/diff_view.rs`) does
  the same with its keyboard and Esc, and `Ctrl-h` also returns to the panel; there
  the diff takes `Ctrl-p` over Shelbi's palette, which stays on `Ctrl-Space`, and
  `Tab` is the hunk filter, not the panel's focus toggle. Its mouse places the
  cursor, scrolls, jumps from a file row, marks from its check, and opens
  `Commits: all ▾` (a dropdown on the desktop, the palette in the TUI); palette rows, fold chevrons and clicking off an overlay stay
  desktop only. Below 70 columns the TUI's file list starts hidden. `Ctrl-g` hands
  its terminal to the editor at the line, or says the file is on another machine.
- **The diff's base** (`diff-base-branch`): both clients draw
  `DiffState::base_header` along the top of the diff ("Compared with
  `<branch>`", why a pick failed) and the same base picker
  (`PaletteMode::Bases`, `g b`), whose branches the session lists on its loader
  thread. The desktop's is a dropdown in the pane's header
  (`diff-base-dropdown`): the picker's rows (`DiffState::base_items`) in a menu
  under it, which says which one is the default, and a spinner in the control
  while a pick is read. The TUI's is a row above its frames, shown once a base
  is known, which says what the default is and "reading…" itself; clicking it
  opens the picker in the palette. The desktop's search keeps the branches that
  contain what's typed, the TUI's palette ranks a looser match. The default (the open PR's base, else the
  workflow's merge target, else the project's base) is worked out in
  `shelbi_app::diff::base`, so the two can't disagree.
- **Changed images in the diff** (`image-diff-preview`): both clients draw
  `DiffState::image_preview` (`shelbi_app::diff::image`): the two versions side
  by side with their labels, or as an onion skin, in the `Row::Image` rows. The
  mode, the `O` key, Enter on a preview, the button's words, the layout and why
  something can't be shown are shared; a client passes an `ImageSetup` (its room
  and the formats it decodes) and draws. The desktop always has previews and
  adds WebP and BMP. The TUI has them where the terminal draws kitty graphics
  (`crate::kitty`), and otherwise passes no setup: nothing is read, the row says
  "Binary file", and no escape is written.
- **What the diff view decided, for both clients** (`native-diff-view`):
  - Asking for it hands it the keyboard. It has nothing to do without keys. Going
    to another view with it held, by a chord or a click, moves the keyboard to that
    view (`focus_off_hidden_diff`): a handle that isn't drawn gets no keys, and the
    window's chords stop with it.
  - A view keeps its place while another is up, and a workspace's reads rest while
    it's hidden. A new task on the workspace starts a fresh one.
  - Rows scroll sideways rather than wrap, so every row is one height and the row
    table stays the whole layout.
  - Revert is two steps, so the confirm is honest: `gr` asks the backend what it
    would do, since only git knows whose work it is, and the status line asks.
    Uncommitted work restores `HEAD`; committed work is undone as an uncommitted
    change, commits untouched. `git apply` lands whole or not at all, so only what
    the worktree can't take is refused, with the reason.
  - An agent's reply doesn't reopen a thread and a person's does, or `gY` would send
    the agent its own answer back. A reject's comments stay unsent until it lands.
  - GitHub's threads are `Comment`s with a `gh:` id, kept beside the task's and never
    saved. One is placed by the text of its diff hunk, nearest the line GitHub names,
    so a workspace ahead of its last push still shows it; text that's gone puts it at
    the top of its file, marked outdated.
  - A verdict is each reviewer's latest approval, request or dismissal. Neutral and
    skipped checks count as passed.
  - `gh` runs on the project's machine, where the token is. Reads are governed by
    `shelbi_state::graphql_read`, and a parked budget refuses writes up front. Words
    GitHub refuses aren't lost: a new comment stays local, and a reply or review goes
    back to its editor, or to the clipboard if the keyboard has moved on.
- **Drag and drop** on the board: desktop only. The TUI moves and reorders
  with the same ⇧H/⇧L/⇧K/⇧J keys the desktop also has.
- **Print** (`print-documents`): desktop only. The page is built by
  `shelbi_app::print` (Markdown or HTML, sanitized, black on white), so a
  terminal client could print the same page; the TUI has no print dialog.
- **Native menus** with `keys.yaml` key equivalents, and **system
  notifications**: desktop only. Every menu item runs a registry command
  through the same dispatch as the palette.
- **Windows** (`dt-switch-project-in-window`): both clients switch projects
  in place: the TUI its one screen, the desktop the current window (its
  frame, size and sidebar width stay; the outgoing project's views and
  sessions are torn down and the target's sidebar skeleton paints on the next
  frame, its main view attaching after that frame). The desktop also opens
  more windows (File ▸ New Window, ⌘N, each on a New tab), each switching on its own; two may
  show one project and share its feed (`crate::feeds`), the first of them
  posting its notifications. A notification goes to a window already showing
  its project, which keeps it; else a window on the project's machine with its
  tab, which switches to it; else a window holding the tab while it's on
  another machine, which switches back to the project's machine; else, for a
  project here, the frontmost window on this Mac, and for one on a remote, a
  new window on that machine (`ms-machine-scope`). A switch closes the
  dialogs open over the old project (New task, Connect, Contact Us). Window frames persist per window
  slot (`~/.shelbi/desktop-windows.json`), and a launch reopens the windows
  that were open, each on its last project (the first launch after the change
  migrates the old per-project frame to one window). Where a project was left
  (view, focus, sidebar selection and scroll, open review, board workflow
  filter) persists per project (`projects/<name>/desktop-view.json`) and is
  restored by a switch back in either window; the TUI's `ClientState`
  remembers only the view, in memory. Quitting the shown project keeps the
  window: it moves to another open project or the empty-state chooser. A
  bare "Switch Project" opens each client's switcher (the TUI's palette
  Projects column, the desktop's New tab and its launch screen).
- **A shell's foreground program** (`shell-app-titles`): the session pushes
  which program its shell has in front (`event-foreground`), and
  `shelbi_app::panes::program` turns it into a name and a mark. The desktop
  shows both in the shell pane's header and on the shell tab. The TUI has
  neither pane headers nor shell tabs, so it has nowhere to show them and
  ignores the event. No registry command or view model field is added.
- **Project tabs** (`project-tabs`, desktop only): a desktop window draws
  a tab per open project across its top (`views/tab_bar.rs`, over
  `crate::project_tabs`), in the order they were opened, saved with the
  window slot (another machine's are what is open in its own app, in its
  order, at each connect: `src/app_remote_match.rs`); a click or ⌘1 to ⌘9 switches (the same `SwitchProject` path),
  a tab's `×` (and File ▸ Close Project…) is Quit Project for that project,
  the window moving to the neighbor tab, and the `+` opens a New tab
  showing the launch screen (`new-tab-launch`), where a pick becomes that tab. Right-clicking a tab opens its context
  menu: Close Project (that tab's) and Close All Other Projects (the
  registry's `action:close-other-projects`, kept for that tab), then Rename
  Project (`rename-shell-tabs`; a shell tab's menu is Rename Tab alone), the
  same editing in place as a double click on the tab or on the sidebar
  header's project name. It writes the project's `name:`, which both clients
  also edit in Settings ▸ Project. The TUI shows one project per screen
  and switches through the palette's Projects column. No registry command or
  view model field is added: the tabs are the window's own chrome, like the
  sidebar width.
  The tab steps (`next-prev-tab-keys`, desktop only) select the next and
  previous tab, project and shell tabs alike, wrapping at the ends: Window ▸
  Show Next Tab / Show Previous Tab, ⇧⌘] and ⇧⌘[ on macOS, Ctrl+PageDown /
  Ctrl+PageUp and Ctrl+Tab / Ctrl+Shift+Tab on Linux and Windows (Ctrl+Shift+]
  and [ are the pane focus keys there). Unlike ⌘1 to ⌘9 they are `keys.yaml`
  bindings (`global.next_tab` / `previous_tab`), so both clients' Settings ▸
  Keybindings list them; the TUI, with no tabs, ignores them (its board
  swallows the chord, a session pane gets it).
- **The sidebar** (`dt-figma-sidebar`): the desktop draws Figma's
  Navigation component over the same rows (`SidebarModel::rows`, laid out by
  `views/sidebar.rs` `layout` in the shared order: Workspaces, then the review
  sections, as in the TUI), each section collapsible (remembered per project
  in `desktop-view.json`), the Changelog where Activity was (Activity is
  palette-only in both clients), fixed chords (⌘O Orchestrator, ⌘I Issues,
  ⌘L Changelog, ⌃1 to ⌃9 the working workspaces then the reviews, each
  hinted on its row and taken even from a focused terminal, unless the
  user's `keys.yaml` binds that ⌃ digit; ⌘1 to ⌘9 are the project tabs), a review's
  tracker number on its second line, the version line only on a mismatch (it
  is otherwise in the Settings button's tooltip), and a clickable Zen pill
  ("Zen mode on" / "off") in place of the band. Machines is in neither
  client's sidebar (the palette, and the desktop's Go menu).
- **Settings** (`tui-settings-shell`): both clients draw it in place of the
  sidebar over one model (`shelbi_app::settings`: the pages and numbers, the
  pages each client offers, the navigation, the leave prompt, the stale-load
  tickets). The desktop offers every page, under ⌘, and ⌘1 to ⌘6; the TUI
  offers a General summary of where the settings live, with the Open in
  editor paths, and Keybindings, Terminal, Workflows and Agents, under the palette,
  the sidebar's `,` and the page's digit, and adds pages as their follow-ups
  land. The TUI's switcher is the palette's Projects column, and a switch
  keeps Settings up for the new project. See [`status/tui-settings-shell.md`](status/tui-settings-shell.md).
- **Settings ▸ Appearance** (`themes-per-mode`), right under General in
  both clients (⌃2 / `2`; the pages after it moved down one, so Workflows
  lost its number): the mode switcher, a "Light mode theme" and a "Dark
  mode theme" section, and the App icon picker. Each client edits its own
  setting (`desktop:` / `tui:` `appearance`, `light_theme`, `dark_theme`;
  the legacy per-client `theme:` is read while neither slot is set and
  dropped by the first save) through `shelbi_app::theme::ClientTheme`. The
  modes are `resolve::modes` (Auto, Light, Dark, and Omarchy only where it
  runs); the sections are `shelbi_app::settings::theme_gallery::sections`
  (Roadster then that mode's palettes, alphabetical). The section the mode
  paints is tagged active (the resolver's `Resolved::section`);
  picking in the other section only moves its checkmark. Each theme's
  preview is drawn from its palette (`theme_gallery::Preview`), never an
  image: a sidebar down its left edge with one item in the selection color,
  then the content. The shared `Gallery` previews live in the card's own
  slot: hover or an arrow shows it everywhere when that slot is painted,
  leaving or Esc restores, a click or Return keeps it. The desktop draws the
  mode switcher (a segmented control on the page, no label or card) and two
  grids of cards under the resolver's notice (an unknown or wrong-mode id,
  the Omarchy mode off Omarchy); the TUI a
  Mode row (←/→ saves) and one field per mode that opens the list over the
  page (`themes-tui`). The TUI saves one narrow change (`general::Change`)
  through `update_user_config` and applies the theme once the write lands;
  the desktop applies it at once and writes its whole form. Auto follows
  the system in the desktop and is dark in the TUI (a terminal doesn't
  report its appearance).
- **Settings ▸ General** (`tui-settings-general`): Both edit `editor:` and
  `diff_tool:` (`editor-difftool-desktop`, `editor-difftool-tui`) from the
  shared `general::ToolPicker`: the default, the detected command-line tools
  and apps, the current setting, Browse… and Other command… (a typed command
  line, saved on Return), each pick saving its one key at once with the
  shared `SaveStatus`. The desktop draws them as Selects with the apps'
  icons (`views::tool_select`), Browse… opening a native open panel in
  `/Applications`, and refreshes the open Workspace and Review panels' Edit
  in … / View Diff when a save lands. The TUI keeps its summary of where the
  settings live; the desktop's General also edits the CLI path,
  notifications and window effects, which are the desktop's own.
  **Its Tailscale group** (`tn-setting`) is the same in both, over
  `shelbi_app::settings::tailscale`: "Use Tailscale for machine status" and
  the Shelbi tag, one line when Tailscale isn't found or isn't running, and a
  line under Settings ▸ Workspaces' machines that leads to it. In a desktop
  window with no project (the New tab, the chooser) Settings opens with the
  Global pages alone; the TUI always has a project.
  **Connect with Tailscale SSH** (`tn-ssh-ui`) is the same in both, over
  `shelbi_app::settings::tailscale_ssh`: the switch, the machines' table with its
  menu or Turn On…, and the dialog that asks first, then shows the approval's
  link, or the steps and the rule with Copy on each. The dialog counts the
  shells this client has open on the machine, which is always none in the TUI.
- **Settings ▸ Terminal**: the desktop edits its own terminals' font, size,
  Option key, scrollbar and ANSI colors (`desktop:` in `config.yaml`) and
  previews them. In the TUI the host terminal owns all of that, so its
  Terminal page explains so, shows the sixteen ANSI colors as sessions draw
  them (the host's palette) and the shared preview session
  (`shelbi_app::settings::terminal_preview`) drawn through the sessions' own
  cell mapping. It has no controls, never writes `desktop:` and never sends
  palette escape sequences to the host. See
  [`status/tui-settings-general.md`](status/tui-settings-general.md).
- **Settings ▸ Workflows** (`tui-settings-workflows`): both clients run one
  state (`shelbi_app::settings::workflows`: the edits, the one-at-a-time save
  queue, the guards, per-row errors). The TUI asks before a delete (the
  desktop's guards disable it up front and it deletes at once), reorders with
  Shift/Alt+arrows or its row menu (the desktop drags), keeps a new workflow
  selected rather than opening its editor, and draws a status as `●` in the
  board's category color. See
  [`status/tui-settings-workflows.md`](status/tui-settings-workflows.md).
- **Settings ▸ Keybindings** (`tui-settings-keybindings`): one editor state
  (`shelbi_app::settings::keybindings`: rows, search, context filter,
  capture, conflicts, the edits and their save), the same `keys.yaml`, and a
  change applies only once written. The desktop draws keycaps with hover
  buttons and a context picker; the TUI draws its display style with row
  keys (`a` add, `u` reset, Backspace remove), a stepping context control,
  and a `⚠` on chords the terminal can't send. See
  [`status/tui-settings-keybindings.md`](status/tui-settings-keybindings.md).
- **Settings ▸ Agents** (`tui-settings-agents`): both clients draw the page
  over one state (`shelbi_app::settings::agents`: the rows, the guards on
  Reset and Delete, the serialized save queue, the confirm copy, the
  preview), and both edit the shared instructions in place. A row's click
  or pencil (desktop) and Enter (TUI) open the agent details editor, and a
  new or duplicated agent opens in it in both. The desktop's ⋮ menu is the
  TUI's `m` (and the row's `⋮`); its table stacks under 72 columns. See
  [`status/tui-settings-agents.md`](status/tui-settings-agents.md).
- **Agent details** (`dt-agent-details`, `tui-agent-editor`): both editors
  run one draft (`shelbi_app::settings::agent_editor`: the changes and
  their fields, the pickers' choices, Save / Discard, the leave prompt, the
  rename / delete / reset guards, the conflict flag, what the project sets
  over the agent) and open the same files in the user's editor
  (`Leave::Open`: `agent.yaml`, `instructions.md`, a skill's `SKILL.md`).
  The desktop picks an import with the macOS chooser, the TUI types its
  path; both take a custom model name (Model ▸ Custom model…). The TUI
  also inspects a skill in place, confirms a skill's removal and shows each
  runner setting's value in effect under its picker (the desktop says it in
  the Runner preferences footnote). For an OpenCode agent both list
  OpenCode's models, offer only the efforts the model in effect reports a
  variant for and hide Reasoning effort when it reports none
  (`AgentEditorState::effort_shown`), and draw `runner_disclosure` under
  Runner preferences: what Shelbi adds (the `.shelbi/opencode/` layer and
  the environment it sets) and, with no permission ceiling, that OpenCode's
  own default allows edits and shell commands (TUI: muted lines after
  Permissions; desktop: footnotes after the Runner preferences footnote,
  `agent-runner-disclosure-<n>`). See
  [`status/tui-agent-editor.md`](status/tui-agent-editor.md).
- **Settings ▸ Orchestrator** (`awareness-setting`): both clients draw the
  page over one form (`shelbi_app::settings::orchestrator`: the Event
  delivery radio, "Heartbeat" and "Awareness" with their descriptions,
  Awareness's saying it is the default, the save status, "Takes effect when
  the orchestrator restarts." and Restart orchestrator). A pick saves
  `orchestrator.awareness:` at once through the project's `WorkflowConfig`
  (the hash-checked project-YAML write `default_workflow:` takes): Heartbeat
  as `awareness: heartbeat`, the default, Awareness, as no key. Restart
  orchestrator sends `StateWrite::RestartOrchestrator`, which the project's
  daemon runs as `shelbi reload` replaces the orchestrator (handoff, then a
  fresh session, workers left running). The TUI picks with Enter or ←/→ on
  a radio row and draws the note beside the button; the desktop clicks.
- **Settings ▸ Project** (`settings-properties-page`; named Properties
  until `settings-project-rename`): both clients draw
  the page over one form (`shelbi_app::settings::properties`: Name,
  Repository, Default branch, Default workflow, and Advanced's two
  intervals, with each field's help,
  placeholder and error). A field saves when it's committed and a picker
  when it changes, through the project's `WorkflowConfig` (the hash-checked
  project-YAML write, checked as `shelbi config lint` would). Neither shows
  the project's `editor:` (nothing reads it; `properties-drop-editor`), and
  a save keeps it as the file has it. The Code host's help line gives way to
  a warning when the project's Git or GitHub can't be used
  (`PropertiesForm::git_host_note`, over `CodeHost::read` on the project's
  machine): the TUI draws it yellow after ⚠ and `r` looks again, the desktop
  draws it in the warning color with a Check Again button. No Git is a choice
  only where the project file already says it. The desktop commits on Return or
  focus leaving a field; the TUI types a field after Enter (Esc puts it
  back) and steps the Default workflow with ←/→. Leaving the TUI page mid-typing asks to save or discard, as
  General's command field does.
- **Project icons** (`project-icons`) are the desktop's alone: the tab's icon
  (`desktop/src/project_icons/`) and the `Icon` and `Dark icon` rows of
  Settings ▸ Project. The TUI draws no images in its tabs or Settings, and a
  save there keeps the project's `icon:` as the file has it.
- **Settings ▸ Issues** (`settings-issues-page`): both clients draw the
  page over one form (`shelbi_app::settings::tracker::TrackerForm`): the
  three boards (Local board, GitHub Issues, Linear), the GitHub repo or the
  Linear key and team, the board rule a new connection starts with
  (everything, assigned to me, or a label; the desktop's guided flow asks it
  on its own screen, with a count for each), the agent rules for an external
  tracker, and Cancel / Connect (Switch anyway after a refusal). It sits between
  Agents and Documentation, so the project pages number Project ⌃5
  (Navigation ⌃6, right under it) through Issues ⌃9. Nothing is written until Connect; the page reads the
  project again on every visit and after a connection lands. The board's
  ⋮ ▸ Settings opens it in the desktop app; the TUI opens it for Connect to
  an Issue tracker (the desktop runs its guided flow instead).
- **Settings ▸ Changelog** and the Changelog's set-up screen
  (`changelog-storage`): both clients draw one form
  (`shelbi_app::changelog_storage::StorageForm`): a branch of the
  repository (`docs/changelog`), a folder in it (`changelog`) or Shelbi's
  project settings, the branch or folder's field, and what applying does
  ("42 entries will be moved to the new location.", then Switch without
  moving / Move; Set up the changelog before there is one). The page sits
  right after Documentation, so it has no number. A project with no
  changelog yet (no `changelog:` block and no entries in its state folder)
  shows the same options in place of the Changelog page's entries, with
  the branch picked. The hub does the work in both (`far::Request::Changelog`).
- **Settings ▸ Workspaces** (`tui-settings-workspaces`): both clients show
  the same rows (`shelbi_app::settings::workspaces`: each workspace's name,
  derived worktree, machine and Local or SSH, own and inherited tags, and
  effective slot; each machine's host or Local, root directory, workspace
  count and SSH-only reachability) and run the same New / Edit workspace
  form and removal confirmation (`shelbi_app::settings::workspace_form`)
  through the same service (`pool_admin::workspace_service`). The desktop
  draws the forms as a 600pt dialog over the window with a toolkit text
  input; the TUI draws them as a modal box over the main area and edits each
  field at its end (type, Backspace, Ctrl+U), and adds `n` / `e` / `d` on the
  page. The TUI says the automatic slot rule in full under the field
  (`SLOT_AUTOMATIC_HELP`); the desktop shows its number in the placeholder
  only. Add machine and Configure open the machine form in both
  (`tui-settings-machine-forms`): the same draft
  (`shelbi_app::settings::machine_form`) saved through the same service
  (`pool_admin::machine_service`). Both run the same connection check
  (`tui-settings-machine-readiness`: `shelbi_app::settings::machine_check`
  over `machine_readiness::service`): Test connection / Test again, Install
  CLI when it can help, the same panel titles and messages, the same
  binding of a result to the draft's host and directory, and the same
  records. The desktop adds Choose… for this Mac's directory and shows the
  check as the Figma region (icon, title, detail); the TUI types the
  directory as a terminal line, adds `m` / `c` on the page, lists the
  check's stages (`ReadinessForm::stages`: SSH, Platform, Shelbi CLI, Git,
  Project directory, each with its result) with the elapsed time while it
  runs, offers Stop check (the desktop's Test button is disabled while a
  check runs, and a check stops when its dialog closes), and says on the
  page what an install did to the machine when the form it ran for has
  closed. Both keep the status probe's last word on the saved host labeled
  as the probe's. See
  [`status/tui-settings-workspaces.md`](status/tui-settings-workspaces.md),
  [`status/tui-settings-machine-forms.md`](status/tui-settings-machine-forms.md)
  and [`status/tui-settings-machine-readiness.md`](status/tui-settings-machine-readiness.md).
- **The workflow editor** (`tui-workflow-editor-form`): both clients edit
  one draft (`shelbi_app::settings::workflow_editor`: the changes, the text
  form, Save, Discard, the leave prompt, the guards). The TUI's Form
  reaches a row's cells through its keys or menu (the desktop has a picker
  per cell and drags), asks before Delete,
  asks Reload or Keep editing on an on-disk conflict (the desktop points at
  Discard), and asks before a project switch. See
  [`status/tui-workflow-editor-form.md`](status/tui-workflow-editor-form.md).
- **Produces** (`result-workflow-field`): both clients show what a workflow's
  issues hand off (`produces:`: Changes or Result) under Initial status, with
  the same help, the same note while the file leaves it to the transitions, and
  the same refusal naming an edge that needs a branch. The desktop draws an
  option list, the TUI a picker. Choosing what is already picked writes the key
  in both while the note shows.
- **Run script** (`workflow-run-script-action`): both clients show a
  transition's `run` / `ready` / `ready_timeout` as a Run script action
  last in its Actions (the desktop's chip, the TUI's numbered row), offer it
  in Add action while the transition has none, and edit it in an editor
  under the row (and in the Builder's transition panel): a command per row,
  Add command, Ready check, Ready timeout, Done. The desktop's chip menu has
  Edit / Remove and its commands reorder by drag handle; the TUI's row opens
  the same menu on Enter (`e` edits, `x` removes) and its commands reorder
  with Shift/Alt+↑↓. Details hold only Target branch and URL in both. See
  [`status/workflow-run-script-action.md`](status/workflow-run-script-action.md).
- **The workflow Builder** (`tui-workflow-editor-builder`): both clients
  draw the same graph (`shelbi_app::settings::workflow_graph`'s columns and
  rows) and select, draw and step back the same way
  (`settings::workflow_builder`). The TUI's editor **opens on the Form**
  (`v` or the header's Builder | Form for the Builder) where the desktop's
  opens on the Builder: in a terminal the rows are the more usable start.
  The TUI lays the graph out in cells (no zoom or Fit; Shift+arrows, Home
  and the wheel scroll), reaches transitions with `]` / `[`, uses Tab for
  header / canvas / panel (the desktop's Tab walks nodes), edits a
  transition's Details in its panel too (the desktop's panel has Run script
  but no Details), reorders actions with
  Shift/Alt+↑↓ (no drag), and puts the panel in the canvas's place below
  104 columns (← Graph goes back). See
  [`status/tui-workflow-editor-builder.md`](status/tui-workflow-editor-builder.md).
- **Editors**: the TUI hands its terminal to the editor and waits; the desktop
  opens a terminal editor in Terminal.app and a GUI editor directly. Both
  open the same path (`shelbi_app::command_model::edit_target_path`) with the
  same `editor` setting.
- **Quit confirmation**: the desktop confirms Quit Project and Quit Shelbi
  with a sheet (⌘Q only closes the client); the TUI runs them from the
  palette directly, as it always has.
- **Color**: each client paints its own theme setting, resolved by the
  shared resolver (`shelbi_app::theme::resolve`), so the same keys mean
  the same thing in both. **Roadster** differs by design: the
  desktop's is its own palette, after the Figma design system
  ([`theme.md`](theme.md)), and its Auto follows the system; the TUI's is
  the shared tokens (`shelbi_app::theme`), its Dark painting through the
  terminal's own palette slots and its Auto following the terminal's
  background. **The 22 catalog palettes
  and the Omarchy mode** come from one engine (`shelbi_app::theme`: the
  `colors.toml` parser, `derive`, `meet_contrast`, the terminal colors) in
  both: the desktop lays the roles over its `Palette` and its terminals take
  the theme's sixteen colors; the TUI paints every token as exact RGB (on a
  terminal without truecolor, the nearest xterm-256 color with the contrast
  pass run again on it), fills the frame with the theme's background, and
  gives session panes its sixteen colors, cursor and selection. Both follow
  Omarchy's active theme live, checked four times a second
  (`omarchy::POLL`). Colors
  that carry meaning in both clients (a workspace's state glyph, a review's
  sub-state, the Zen band, the activity feed's tones) map onto the Figma
  color for the same meaning (`Theme::tone`, `Theme::decoration`). The TUI's
  other color-only cues (a column header in its category color, a task
  status colored by category, a dependency in green or red) have no color on
  the desktop; where the color carries information, the desktop says it
  another way (a done dependency gets a `✓`).
- **The first-run hint** ("Ctrl+P palette · type E to edit settings") is the
  TUI's onboarding copy in `SidebarModel.status_line`; it is claimed once per
  machine, so the desktop leaves it to the TUI and names its palette chord in
  the tooltip of the Search button in the sidebar's header row instead.
- **Links**: the desktop's review URLs are clickable; the TUI prints them.
- **A decision leaves the review at once** in both clients: Approve or Reject
  returns to the view the review was opened over (the Orchestrator if that was
  the review's own slot or a workspace that's gone), the sidebar holding the
  keys, while the daemon runs it. `shelbi_app::review::ReviewDecisions` tracks
  it: the review's row says Merging… or Rejecting… in place of its branch, and
  a running review takes no second decision. A review opened again meanwhile
  shows the merge gate, and Back still leaves it. On the desktop a notice over
  the main area carries the progress, then a failure with Reopen and dismiss
  actions. The TUI has one status line, so it shows both there, and the review's
  row is the reopen. Either way the reopened panel shows the error.
- **The review panel takes the sidebar's place** in both clients: with a
  review open the window is two columns, the panel then the session. The TUI
  swaps them in place. The desktop pushes between them like two levels of a
  navigation stack (`views/column_swap.rs`): going in, the sidebar slides out
  to the left and fades while the panel slides in from the right; Back,
  Close, a decision, or the task leaving review play the reverse. It
  takes about 220ms, ease-out, clipped to the column, which keeps its width
  so the session never moves; a second toggle mid-way turns it around from
  where it stands. Under macOS Reduce Motion it is a crossfade with no
  slide. The panel uses the user's sidebar width and the divider beside it
  resizes it; with the sidebar collapsed it still opens in that column, at
  the default width, and Back returns to the collapsed state. Leaving gives
  the sidebar back with its selection, scroll and keyboard focus where they
  were.
- **The workspace panel takes the sidebar's place** in both clients, as the
  review panel does, and both navigate it by the same rows and keys
  (`shelbi_app::workspace_panel`: Back, More, the folder, the view switch;
  ↑/↓ or j/k, Enter, `m`, Esc for Back, `q` to close the diff and editor and
  go back, Tab to the agent). The desktop's (`views/workspace.rs`
  `render_panel`, the Navigation component's State=Workspace,
  `dt-figma-task-panels`) pushes in with the review's motion, keeps the
  sidebar's titlebar and footer around it, and differs in what it shows:
  - **An idle workspace keeps the sidebar** and shows its page in the main
    area (the state, the name, where it lives, a Shell button), as the TUI
    keeps its sidebar for one.
  - **The status is the task's column** (IN PROGRESS), as in the TUI; the
    workspace name, its live state, the task's id and branch, and the
    machine are not in the panel (the sidebar row carries the live state).
  - **The description clamps to five lines** and More opens the task
    detail (the board's modal) over the screen, which stays as it is under
    it (`dt-more-opens-detail`); the TUI's More opens a description
    popover.
  - **The worktree row has an Open button** that reveals it in Finder.
  - **The views carry ⌃1 to ⌃N hints**, and those chords pick them while
    the panel holds the column (the sidebar's rows otherwise).
  - **A Shell row** opens a login shell in the worktree, in a pane beside the
    page, on the workspace's machine (the TUI has no
    user shell), and the active Diff or Editor row has a × that ends those
    sessions without leaving.
  - **A remote workspace** has the same rows as a local one (its sessions
    run on its machine, over the relay); the worktree row's Copy puts its
    `host:path` on the clipboard in place of Open, its machine in the path's
    tooltip. The TUI opens remote workspaces with the same panel, its
    folder row copying the same address.
  - **Back returns to the view the workspace was opened over**, as the TUI's
    does; going from a workspace to a review (or back) pops one panel to the
    sidebar and pushes the other.
  There is no header above the agent's terminal any more: it starts at the
  top of the main area.
- **Dropping files and images on a terminal pane** pastes the escaped paths
  followed by a space, in both clients, so Claude Code attaches a dropped
  image. The TUI gets that paste from its own terminal (Ghostty and
  Terminal.app turn a Finder file or a screenshot thumbnail into its path).
  The desktop app builds it itself (`shelbi_term::input::dropped_paths_text`):
  a Finder drop through gpui, and a screenshot thumbnail, browser, Preview or
  other image-data or file-promise drop through `src/drops/`, which first
  writes it to a file (`~/Library/Caches/<bundle id>/drops/`, PNG for raw
  image data) and pastes that path. Every terminal pane takes drops (chat,
  workspace agent and user shell, review).
  A pane whose session runs on another machine (any pane of a remote window,
  or a workspace on another of a local project's machines) has nothing at
  those paths, so the desktop app copies what was dropped there first, folders
  included, and pastes the paths it has there (`shelbi_app::drops`; the route
  comes from the pane's connector, `Connector::drop_route`). When it can't,
  a note over the pane says why and nothing is pasted. The TUI can't do this:
  its terminal hands it a dropped file as pasted text, the same as a path the
  user copied, so it pastes this machine's path.
- **A program's clipboard requests** (`shelbi clipboard`, OSC 52) follow the same
  rules and wording in both clients (`shelbi_app::clipboard`): only the pane in
  front gets anything, a copy says so, and a read waits for the user to paste in
  the pane (Esc denies it). The TUI copies through its own terminal (OSC 52, and
  `pbcopy` when it isn't over SSH) and reads what that terminal pastes
  (`shell/clipboard.rs`), so it warns where the terminal may not take a copy. The
  desktop app has the clipboard itself, and adds Allow and Deny buttons to the
  prompt (`elements/terminal/mod.rs` `render_read_prompt`).

### On Linux (Omarchy)

The differences above are the Mac app's against the TUI; on Linux the
desktop keeps all of them except where this list says otherwise (each
checked in the Omarchy walk):

- **Keys.** Every ⌘ chord is Ctrl+Shift+key, the sidebar's ⌃1 to ⌃9 are
  Alt+1 to Alt+9, and the hints say so (`keys::chord_label`). A terminal
  keeps the plain Ctrl keys; Super stays with Hyprland.
- **Menus.** There's no menu bar: its client actions are in the palette
  beside the registry's commands, the client's quit as "Quit (agents keep
  running)".
- **Confirmations.** Close Project, Close All Other Projects and Quit Shelbi
  confirm in the app's own dialog (`views/prompt.rs`), where the Mac shows a
  sheet.
- **Windows.** Hyprland places and tiles every window: New Window,
  the launch window and a torn-off tab open as tiles, and Move to Window in
  the tab menu is how a tab moves into another window (Wayland gives a drag
  no way to find one). The tab bar has no traffic lights to make room for.
- **Editors.** A terminal editor opens in the default terminal through
  `xdg-terminal-exec` (Ghostty on Omarchy), not Terminal.app; Open on a
  worktree row opens the file manager.
- **Folder pickers** are the XDG portal's (GTK's chooser on Omarchy).
- **Settings ▸ Terminal** lists fontconfig's monospaced families, and has no
  Option key setting (Alt is always Meta). Settings has no blur slider:
  Hyprland blurs.
- **Colors** follow the active Omarchy theme by default (`desktop.theme` unset or `omarchy`); any of the 22 palettes or Roadster can be kept instead, on any OS.

## Known gaps

Found by this audit and not closed by it; each is a follow-up.

- **The TUI board has no Start, Assign, Edit, New issue, or workflow
  change.** The desktop board does (`s`, `a`, `e`, `n`, the task pane's
  Workflow picker), and its pane sets Status and Priority in place too. The TUI's users do these through the
  orchestrator or `shelbi issue`. The commands exist in the registry; the TUI
  needs the board UI for them.
- **The TUI board sends no expected state** with a move or reorder, so it has
  no protection against overwriting a change another client just made; the
  desktop sends `(status, revision)` on every mutation.
- **Neither workspace panel shows the live state** (both read IN PROGRESS
  for a workspace waiting for input); the sidebar row shows it.
  `WorkspaceHeader` is unused by the TUI.
- **The TUI review panel** shows the live server state and location (added
  here) but not the health check or the sub-state detail, and always shows
  Diff and Editor (it has no remote flag for a review slot). The desktop's
  (State=Review, `dt-figma-task-panels`) has no server block: the Web
  Browser row stays inert with "loading…" until the slot serves, the
  sub-state, detail and health check in its tooltip, and the URL in its
  tooltip once serving. It also offers a user shell in the slot's worktree
  (Shell, ⌃5 when every view is listed), which the TUI does not: a view like
  the others, filling the main area and keeping its session while another view
  is up (`review-shell-main-area`). The workspace panel's Shell row opens
  a split pane of the page (`workspace-shell-pane`).
- **Board details shown in one client only**: the desktop shows a card's
  excerpt, workflow badge (even on a one-workflow board) and dependencies on
  the card, "Loading history…" in the done
  column, and the task's workflow in the detail; the TUI shows
  a board total ("N total") and resolves the detail's status and branch
  differently (stored column and raw branch, against the desktop's resolved
  status and templated branch).
- **Daemon (not a client gap, found during the walk):** quitting the last
  open project from the TUI marked it closed, but the sandbox daemon exited
  during the orchestrator handoff wait and left the orchestrator session
  running. Quit Shelbi cleaned it up. The daemon's idle exit should wait for
  an in-flight quit.

- **The diff view:**
  - The desktop's scrollbar is an indicator, with no dragging, and its rows have no
    accessibility tree yet (the terminal's do).
  - On a pull request: Skim's `e` and `d` on your own GitHub comment, `Ctrl-D` to
    discard a pending review and `gc` (the conversation view) aren't here. `d` on a
    GitHub thread says so. `gY` sends the task's own comments, not GitHub's threads.
    It reads the first 100 threads, 50 comments each, 100 reviews and 100 checks, and
    the panel says when there are more threads. The block's fold isn't remembered
    between views. A PR's host is ignored, so GitHub Enterprise isn't reached.
  - `shelbi diff comment` has no `add`: an agent can answer a thread but not start one.

- **Found in the Omarchy walk** (`dl-parity`, filed on the project's board):
  - A project still in orchestrator onboarding isn't in the daemon's open
    set: the daemon idle-exits with no other project open, and the project's
    tab goes when the window switches away
    (`desktop-a-project-still-in-orchestrator-onboarding-loses-its-tab-and-its-daemon`).
  - A New tab opened by Switch Project takes no keys until clicked
    (`desktop-a-new-tab-opened-from-the-palette-s-switch-project-takes-no-keys`).
  - Start right after Assign on the board is refused as changed elsewhere
    (`desktop-board-start-right-after-assign-is-refused-as-changed-elsewhere`).
  - A narrow window (a tiled half screen) clips the orchestrator onboarding
    and some Settings tables (`desktop-views-break-in-a-narrow-window-a-tiled-half-screen`).
  - `visual-check` doesn't build on Linux
    (`desktop-the-visual-check-feature-doesn-t-build-on-linux`).

## View-model fields

One table per `shelbi_app::view` model (`crates/shelbi-app/src/view.rs`, plus
`ReviewPanelModel`, which it re-exports from `review.rs`). Cells name where the
field is displayed, as a place in the UI plus the file and function (TUI paths
relative to `crates/shelbi-tui/src/`, desktop paths relative to
`desktop/src/`). "not shown" says what the field is for instead. When a client
renders from its own type rather than the shared model, the cell names the
equivalent datum.

The Omarchy column is the walk's (`dl-parity`): ✓ seen as the Desktop
column says, "not shown" where the desktop doesn't display the field, and
"not exercised" for a state the sandbox never reached (a remote machine,
GitHub, an error), with why.

### `SidebarModel`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `project_label` | sidebar header title (`shell/sidebar.rs` `render_header`) | sidebar header title (`views/sidebar.rs` `render_header`); window title, and so the Window menu's list (`app.rs` `set_window_title`, at window build and on every switch); "Quit X?" prompt (`app.rs` `confirm_quit_project`); notification bodies (`notify.rs` `observe_sidebar`, `observe_orchestrator`) | ✓ |
| `nav` | nav block rows, glyph picked from the label (`shell/sidebar.rs` `render_nav`, `nav_glyph`); palette view entries | nav rows, Heroicon picked from the view, with their ⌘O / ⌘I / ⌘L hints (`views/sidebar.rs` `render_nav_row`, `nav_icon`); palette view entries; Go menu with the same chords (`menus/tree.rs`) | ✓ the hints read Ctrl Shift O / I / L |
| `workspaces` | Workspaces section rows (`shell/sidebar.rs` `render_row`); palette workspace entries | Workspaces section rows, above the review sections, collapsible (`views/sidebar.rs` `layout`, `render_row`); palette; Go > Workspaces menu (`menus/tree.rs`); blocked-workspace notifications (`notify.rs` `observe_sidebar`) | ✓ |
| `reviews` | Ready / Queued for Review sections (`shell/sidebar.rs` `render_row`); palette review + approve/reject entries | Ready / Queued for review sections with their count badges, collapsible, below Workspaces (`views/sidebar.rs` `layout`, `render_row`); palette; Go > Reviews menu (`menus/tree.rs`); "Ready for review" notifications (`notify.rs` `observe_sidebar`); review view live server state (`app.rs` `update_review_row`) | ✓ |
| `config_error` | red wrapped `! message` row under Workspaces (`shell/sidebar.rs` `render_row`, `config_error_lines`) | red `! message` row under Workspaces (`views/sidebar.rs` `render_row`); also gates review-closed reconcile (`app.rs` `update_review_row`) | not exercised: no config error |
| `board_loading` | italic "Loading…" placeholder row (`shell/sidebar.rs` `render_row`) | italic "Loading…" placeholder row (`views/sidebar.rs` `render_row`); also suppresses notifications on a cold skeleton (`notify.rs` `observe_sidebar`) and the review-closed reconcile (`app.rs` `update_review_row`) | not exercised: too brief to see |
| `board_failed` | not shown: it keeps a failed read from passing for every review and workspace having gone, which would close or move their split panes (`shell/panes.rs` `sweep`, via `SidebarModel::knows_its_rows`) | the same, not shown (`app_pane_pages.rs` `sweep_gone_pages`) | not exercised: no failed read |
| `collapsed_machines` | machine group `▸`/`▾` glyph, `(N, M active)` suffix, hidden rows (via `rows()`, `shell/sidebar.rs` `render_row`); toggled in `shell/mod.rs` | same glyph, suffix and hidden rows (via `rows()`, `views/sidebar.rs` `row_text`); toggled in `app.rs` | not exercised: one machine |
| `board_banner` | not shown in the sidebar; the board's status is the Issues title row's (see the board model's `banner`) | footer notes above the buttons, only when stale or cached with no daemon, in yellow; a warm board's age (`board 12s`) is dropped as a refresh timer (`views/sidebar.rs` `board_warning`, `render_footer`) | not exercised: never stale |
| `daemon_version_line` | the Settings button's hover name beside the toolbar; above the toolbar only on a mismatch (`shell/sidebar.rs` `FooterButton::tooltip`, `render_footer`) | the Settings button's tooltip; in the footer notes only on a mismatch (`views/sidebar.rs` `render_footer`) | not exercised: the tooltip wasn't hovered |
| `daemon_version_mismatch` | shows the version line, red, above the toolbar, the fix (`shelbi daemon restart`) on its own line (`shell/sidebar.rs` `render_footer`) | shows the version line, red, in the footer notes (`views/sidebar.rs` `render_footer`) | not exercised: versions matched |
| `status_line` | footer status row, muted for the first-run hint, else yellow (`shell/sidebar.rs` `render_footer`); stamped from the startup status in `shell/mod.rs` `apply_snapshot` | not shown: the footer would draw it, but the desktop never stamps it (the first-run hint is TUI onboarding copy; see Platform differences) | not shown |
| `zen_mode` | green "ZEN MODE ON" band (`shell/sidebar.rs` `render_zen_row`); palette Zen toggle label | the footer's Zen pill, green "Zen mode on" or neutral "Zen mode off", a click toggles Zen (`views/sidebar.rs` `render_zen_pill`); palette Zen toggle label; Zen menu item title (`menus/tree.rs`) | ✓ |
| `unread_errors` | red `!` button in the footer when > 0 (`shell/sidebar.rs` `render_footer`, `render_error_button`) | red `!` button in the footer when > 0 (`views/sidebar.rs` `render_footer`) | not exercised: no errors |
| `session_lost` | full-width red top banner in every view (`shell/mod.rs` `render_session_lost_banner`) | red notice at the top of the main column (`app.rs` render, `notice`) | not exercised: no session lost |
| `orchestrator_status` | the supervisor's relaunch failure, else an event-delivery stall (`event delivery stalled: N batch(es) waiting since HH:MM...`, `sidebar_model.rs`), as a red `Orchestrator: <status>` footer status row, 3 rows reserved so it wraps, taking the row over `status_line` (`shell/sidebar.rs` `render_footer`, text from `SidebarModel::footer_status`); Orchestrator view placeholder "Orchestrator is down. <status>. Select Orchestrator again to relaunch it." while its session is not live (`shell/mod.rs` `orchestrator_down_notice`) | the same two sources, as a red `Orchestrator: <status>` first of the footer notes, above the buttons (`views/sidebar.rs` `render_footer`, `footer_status`); the same placeholder in the Chat view while the orchestrator is not live (`views/session_view.rs` `notice`, fed by `app.rs` `update_chat_supervisor_status`) | not exercised: the orchestrator never failed |
| `active_jobs` | the running-job count, right-aligned and muted on the Jobs & Reminders nav row while above zero, the label cut first so it stays (`shell/sidebar.rs` `nav_item_line`, count from `SidebarModel::nav_count`) | the same count in the section headers' count badge at the right of the Jobs & Reminders nav row while above zero, read by a screen reader with the name (`views/sidebar.rs` `render_nav_row`, `count_badge`, `nav_accessible_label`) | not exercised: no jobs running |
| `running_jobs` | not shown on the panes: the Jobs page lists them (`jobs.rs`), and the palette names what a Waiting workspace waits on (`waiting_on`) | pills along the bottom of the pane each belongs to, by `shelbi_app::panes::pages` (`Page::jobs`, `pane_jobs`): the orchestrator's on the Orchestrator, a worker's on its workspace's page, or on the review its slot has loaded, while that is still on the task it started the job for, and a split pane's on that pane; one that is nobody's now is on the Jobs screen alone; a click opens the job's sheet over that pane, the page staying, and a click on the open job's pill closes it (`app_job_pills.rs`, `app_job_panel.rs`, `views/job_panel.rs`) | not exercised: added after the walk (`pane-job-pills`) |
| `running_sims` | not shown on the panes: the TUI draws no simulators, and Simulators… in the palette lists every one with its state and who started it (`shelbi_app::panes::sim_menu::list_menu`) | pills after the job pills, on the pane each belongs to by a job's rules (`Page::sims`, `pane_sims`), a phone and the device's name; pulsing while it starts, red once it failed; a click opens it to the right of that pane or focuses its pane, or says why it failed; a right-click has Open, Take Screenshot and Stop (`app_job_pills.rs`, `app_sim_pills.rs`, `shelbi_app::panes::sim_pills`); in a remote project's window too, where they are its host's (`sim-remote-window`, `app_far_sim_tests.rs`), and none from a host on a Shelbi too old to send them | not exercised: added after the walk (`sim-pills`) |
| `review_bumps` | a pending bump's Queued for Review row: its second line becomes a spinner and `Waiting for review…` in yellow (`Couldn't load onto review` in red once failed); Enter on it opens the wait (or failure) dialog (`shell/sidebar.rs` `render_row`, `shell/mod.rs` `begin_review`, via `SidebarModel::bump_for`) | the same row: a spinning arc in place of the dot (a still one under Reduce Motion, a red mark once failed) and the note on the second line, the whole sentence in the tooltip; a click opens the wait (or failure) dialog (`views/sidebar.rs` `render_row`, `review_bump_glyph`; `app.rs` `load_review`) | not exercised: needs a busy review agent |

### `RunningJob`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `id` | not shown: see `running_jobs` | the pill's tooltip, `j7 · Desktop build`, and the job whose sheet a click opens over the pane (`app_job_pills.rs`, `app_job_panel.rs`) | not exercised: added after the walk |
| `label` | not shown: see `running_jobs` | the pill's text, cut to its width, whole in its tooltip (`app_job_pills.rs`) | not exercised: added after the walk |
| `started_by` | not shown: see `running_jobs` | not shown as text: its workspace and task pick the page the pill is on (`Page::jobs`) | not exercised: added after the walk |
| `started_in` | not shown: see `running_jobs` | not shown as text: the orchestrator, or the split pane the pill is on (`Page::jobs`, `pane_jobs`) | not exercised: added after the walk |

### `RunningSim`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `id` | not shown: see `running_sims` | the pill's tooltip, `iPhone 17 · iOS 26.3 · s3`, and the simulator its pane opens (`app_job_pills.rs`) | not exercised: added after the walk |
| `machine` | not shown: see `running_sims` | the pill's tooltip, `iPhone 17 · iOS 26.3 · s3 on mac2`, and the machine its pane shows it from (`app_job_pills.rs`, `sims.rs`) | not exercised: added after the walk |
| `device` | not shown: see `running_sims` | the pill's text, cut to its width, and its pane's name (`app_job_pills.rs`) | not exercised: added after the walk |
| `os` | not shown: see `running_sims` | the pill's tooltip, and the pane it opens (`app_job_pills.rs`) | not exercised: added after the walk |
| `state` | not shown: see `running_sims` | the pill pulses while it starts, is red once it failed, and a click on a failed one says why (`app_job_pills.rs`, `sim_pills::click`); dims the menu rows it can't do (`sim_pills::menu`) | not exercised: added after the walk |
| `started_by` | not shown: see `running_sims` | not shown as text: its workspace and task pick the page the pill is on (`Page::sims`) | not exercised: added after the walk |
| `started_in` | not shown: see `running_sims` | not shown as text: the orchestrator, or the pane the pill is on (`Page::sims`, `pane_sims`) | not exercised: added after the walk |

### `NavItem`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `label` | nav row text, and it picks the glyph (`shell/sidebar.rs` `nav_item_line`, `nav_glyph`); palette entry title | nav row text (`views/sidebar.rs` `render_nav_row`); palette entry title; Go menu item | ✓ |
| `view` | not shown: routing only, mapped to a session or native view (`shell/sidebar.rs` `target_from_view`) | picks the nav row's icon (`views/sidebar.rs` `nav_icon`); routing via `SidebarRow::target` | ✓ |

### `WorkspaceRow`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `name` | row label (`shell/sidebar.rs` `render_row`); palette entry title | row label (`views/sidebar.rs` `row_text`); palette; Go menu; workspace panel name in bold (`views/workspace.rs` `render_panel`); notification titles (`notify.rs`) | ✓ |
| `machine` | machine group header text when the project spans several machines (via `rows()`, `shell/sidebar.rs` `render_row`) | machine group header (via `rows()`, `views/sidebar.rs` `row_text`); panel machine row (`views/workspace.rs` `render_panel`); remote attach target (`views/workspace.rs` `set_row`) | not exercised: one machine, so no group header |
| `is_remote` | not used (remote attach comes from session discovery, `shell/session.rs`) | panel machine row with a globe icon and `(remote)` (`views/workspace.rs` `render_panel`); routes the session through the remote relay and drops the Diff, Editor and folder rows (`views/workspace.rs` `set_row`, `panel_shape`) | not exercised: no remote machine |
| `current_task` | not shown as text in the sidebar; counts toward `M active` on a collapsed group (via `rows()`); palette workspace subtitle; gates opening the workspace panel (`shell/mod.rs` `workspace_has_task`) and the panel's IN PROGRESS/IDLE status (`shell/mod.rs` `ws_status_from_model`) | `M active` count (via `rows()`); palette subtitle; panel task id and the full panel vs the reduced idle one (`views/workspace.rs` `render_panel`, `panel_shape` via `has_task`); notification body (`notify.rs`) | ✓ |
| `agent` | right-aligned row label, title-cased, or `idle` (`right_label`, `shell/sidebar.rs` `render_row`) | right-aligned row label, X-Small semibold, then the row's ⌃N; "Idle", muted, without one (`views/sidebar.rs` `row_text`); panel `· Agent` role after the name and the agent switch row's label (`views/workspace.rs` `render_panel`) | ✓ "Developer", then Alt+1 (⌃1 on the Mac) |
| `badge` | colored state glyph in the row (`shell/sidebar.rs` `render_row`); while the daemon is unreachable every row draws `○ … —` with the footer's polling line, and opening one toasts why it can't (`shell/mod.rs` `sidebar_view`, `show`, via `shelbi_app::daemon_link`) | the Navigation component's state glyph (green play, yellow `?`, cyan waiting `⋯`, quiet dot; the shared glyph for the states it doesn't draw) (`views/sidebar.rs` `workspace_glyph`); while the daemon is unreachable a fainter dot, `—` and the reason in the tooltip, and opening one toasts why it can't (`views/sidebar.rs` `render`, `app.rs` `refuse_unreachable_open`); panel status glyph plus words beside the back button, e.g. `⏵ Working` (`views/workspace.rs` `render_panel`); drives blocked/needs-permission notifications (`notify.rs` `observe_sidebar`) | ✓ |
| `pause_reason` | right-aligned row label in place of the agent while the row is Paused or LimitReached, e.g. `Free limit` or `Weekly limit · resumes 11pm`, or Unknown because the hub couldn't poll it (`No update 7m`), cut to its first clause when the row is too narrow (`right_label`, `shell/sidebar.rs` `render_row`) | right-aligned row label in place of the agent while the row is Paused, LimitReached or Unknown (`right_label`, `views/sidebar.rs` `row_text`); filled from the runner's `runner-state` report, or from the limit the poller read off a Claude pane (`status.yaml` `pause`, `shelbi-orchestrator` `sidebar_model`) | fixture: `sidebar_model` weekly-limit test |
| `pause_detail` | the palette's workspace subtitle after the task while the row is Paused, LimitReached or Unknown, e.g. `t-1 · Stopped at its weekly limit. Continues automatically at 11pm (America/New_York).` (`state_detail`, via `command_model`) | the row's tooltip while it is Paused, LimitReached or Unknown (`views/sidebar.rs` `workspace_tooltip` via `state_detail`); the palette subtitle, as the TUI's; filled from the limit the poller read off a Claude pane (`status.yaml` `pause`, `shelbi-orchestrator` `sidebar_model`) | fixture: `sidebar_model` weekly-limit test |
| `waiting_on` | the palette's workspace subtitle after the task while the row is Waiting, e.g. `t-1 · Waiting on job j372 · desktop checks` (`state_detail`, via `command_model`) | the row's tooltip while it is Waiting (`views/sidebar.rs` `workspace_tooltip` via `state_detail`); the palette subtitle, as the TUI's; filled from the running jobs the worker started (`shelbi-orchestrator` `sidebar_model`, `shelbi_state::waiting_jobs`) | not exercised: no worker waited on a job |

### `ReviewBumpNote`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `task_id` | not shown: finds the bumped issue's row (`SidebarModel::bump_for`) | not shown: finds the bumped issue's row (`SidebarModel::bump_for`) | not shown |
| `workspace` | in the row's note (`Waiting for review…`) and the dialog's sentence; the workspace Stop waiting cancels on (`shell/mod.rs` `stop_bump`) | in the row's note and tooltip, and the dialog's sentence; the workspace Stop waiting cancels on (`app.rs` `stop_bump`) | not exercised: needs a busy review agent |
| `title` | the wait dialog's title and sentence (`shelbi_app::review::bump_dialog`) | the wait dialog's title and sentence (`shelbi_app::review::bump_dialog`) | not exercised: needs a busy review agent |
| `waiting_for` | not shown: the dialog names the workspace, not the issue on it | not shown: the dialog names the workspace, not the issue on it | not shown |
| `error` | the row's red `Couldn't load onto review` and the failed dialog's sentence, with Pick again / Dismiss (`ReviewBumpNote::message`) | the row's red mark and note, the sentence in its tooltip and the failed dialog, with Pick again / Dismiss | not exercised: needs a failed bump |

### `ReviewRow`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `task_id` | not shown: routing key for opening the review (`shell/sidebar.rs` `build_rows`, `RowTarget::Review`); palette command id | not shown in the row: routing key (via `SidebarRow::target`) and debug selector (`views/sidebar.rs` `row_selector`); shown in the "reached review" notification body (`notify.rs`) | not shown |
| `title` | row first line, truncated with `…` (`shell/sidebar.rs` `render_row`); palette entry and Approve/Reject titles | row first line (`views/sidebar.rs` `row_text`); palette; Go > Reviews menu; notification title (`notify.rs`) | ✓ |
| `branch` | dim `⎇ branch` second line (`shell/sidebar.rs` `render_row`); the open Review panel's branch row, ahead of the task's (`shell/review.rs` `set_server`) | muted second line after the number (`views/sidebar.rs` `row_text`, `render_row`); the open Review panel's branch row, ahead of the task's (`ReviewPanelModel::build`) | ✓ |
| `location` | right-aligned `machine:port` on the first line (`shell/sidebar.rs` `render_row`) | not shown: State=Review dropped the server block and the sidebar row's right side is its ⌃N hint (the Navigation component); the review URL stands in (the Web Browser row's tooltip) | not shown |
| `workspace` | not used | not used | not shown |
| `pr` | not in the row: keeps the open Review panel's PR current (`shell/review.rs` `set_server`) | not in the row: keeps the open Review panel's PR current (`ReviewPanelModel::build`, via `views/review.rs` `update_row`) | not exercised: no GitHub |
| `review_path` | not in the row: keeps the open Review panel's Open Browser label current, `Open Browser · /about` (`shell/review.rs` `set_server`); the click reads the URL fresh (`review_panel.rs` `review_url`) | not in the row: keeps the open Review panel's Web Browser row current, its label (`Web Browser · /about`) and the URL it opens (`ReviewPanelModel::build`, via `views/review.rs` `update_row`) | not exercised: no task had a review path |
| `number` | not shown | `#401` before the branch on the row's second line (`views/sidebar.rs` `row_text`); filled from the board index for a GitHub-backed project (`shelbi-orchestrator` `sidebar_model`) | not exercised: no GitHub |
| `state` | section split (Ready vs Queued, via `rows()`) and the badge glyph, bold cyan ✓ when serving (`shell/sidebar.rs` `render_row`) | section split (via `rows()`) and the component's glyph: the cyan check when serving, a quiet dot when queued (`views/sidebar.rs` `review_glyph`); the review panel's Web Browser row, inert with "loading…" until serving, the sub-state and detail in its tooltip (`views/review.rs` `render_waiting_browser`) | ✓ |
| `result` | a result issue's second line in place of the branch, `✓ Deployed v1.8.2 to production.` in the outcome's color (`shell/sidebar.rs` `render_row`, `overlay/result_review.rs` `outcome_color`); a decision note or bump still takes the line | the same line in place of the branch, in the outcome's color (`views/sidebar.rs` `row_text`, `render_row`, `views/result_review.rs` `tone_color`) | not exercised: no result issue |

### `ReviewRowResult`
A result issue's line on its review row (`Plans/standalone-project-workflows.md` §3). Both clients show it through `ReviewRowResult::line`.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `outcome` | the line's glyph (`✓` `✗` `◐`) and color: green, red, yellow; muted with no round yet (`overlay/result_review.rs` `outcome_color`) | the line's glyph and color (`views/result_review.rs` `tone_color` via `OutcomeTone::of`) | not exercised: no result issue |
| `summary` | the line's text after the glyph, truncated with `…`; the outcome's word when empty, `No result yet` with no round (`shell/sidebar.rs` `render_row`) | the line's text, truncated (`views/sidebar.rs` `row_text`) | not exercised: no result issue |
| `files` | with No Git and no result written, the line itself: `3 files changed`, `No files changed`, or `Changes not listed`, muted (`shell/sidebar.rs` `render_row`) | the same line, muted (`views/sidebar.rs` `row_text`) | not exercised: no No Git project |

### `WorkspaceDetailsInfo`
The TUI never constructs this struct; its workspace panel reads the same facts from `workspace_session::workspace_details` into its own `WorkspacePanel` (`shell/mod.rs` `build_workspace_interface`). The TUI column describes that equivalent display.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `task` | struct not used; the task title shows bold in the panel (`workspace_panel.rs` `render_full`, `render_task_info`); id only in the More popover meta (`kanban.rs` `render_task_popover_into`) | panel title, wrapped (`views/workspace.rs` `render_panel` via `WorkspaceHeader`); the id only as the title's fallback | ✓ |
| `body` | struct not used; inline preview lines plus the More popover (`workspace_panel.rs` `render_task_info`; `shell/overlays.rs` `TaskDescription`) | description clamped to five lines, only when non-empty, More opening the task pane over the screen (`views/workspace.rs` `render_panel`, via `shelbi_app::review::description_text`; the window draws the board's pane, `app.rs` `open_task_over`) | ✓ |
| `branch` | struct not used; the same resolved branch (the task's, else the worktree's) as the panel's `⎇` branch row under the folder, a click or Enter copies it with a `Copied <branch>` toast (`workspace_panel.rs` `render_full` via `panel.rs` `render_info_rows`; `shell/mod.rs` `copy_branch`); also the More popover meta | the panel's branch row under the worktree (git-branch icon, the name cut at the end), a click or Enter copies it with a toast, only with a task (`views/workspace.rs` `render_panel`, `branch`, `task_panel::branch_row`); the idle page's place line when there is no worktree (`WorkspaceHeader::location_line`) | ✓ |
| `worktree` | struct not used; worktree path shown as the folder row, click reveals (`workspace_panel.rs` `render_folder`) | panel worktree row, its last four components (`…/shelbi/.shelbi/wt/alpha`), Open reveals it in Finder when local (`views/workspace.rs` `render_panel`, `task_panel::worktree_row`, `reveal_folder`); the idle page's place line | ✓ |
| `remote_address` | struct not used; a remote workspace's folder row copies the same `host:path` (`shell/mod.rs` `apply_workspace_action`, `WorkspaceAction::RevealFolder`) | the worktree row's Copy button and what it copies, in place of Open (`views/workspace.rs` `render_panel`, `reveal_folder`; `task_panel::copy_button`) | not exercised: no remote machine |
| `editor_name` | struct not used; "Edit in X" switch label (`workspace_panel.rs` `switch_entry`) | "Edit in X" switch row label (`views/workspace.rs` `render_panel`) | ✓ |
| `apps` | struct not used; the panel's `AppTools` (`shell/workspace.rs`): Edit / View Diff launch the app, the main area keeps its view | the panel's `WsPanelShape::with_apps` (`views/workspace.rs`): Edit / View Diff launch the app, the view stays | ✓ |
| `pr` | struct not used; the task's PR (`board::task_pr`) as the panel's `⇵ PR #1234 ●` row under the branch, the dot in the CI's color; a click or Enter opens it, a row in the keys only with a link (`workspace_panel.rs` `render_full` via `panel.rs` `render_info_rows`; `WorkspaceAction::OpenPr` in `shell/mod.rs`) | the panel's PR row under the branch: the pull-request icon, `PR #1234`, one CI-colored dot, the URL, state and CI in its tooltip; a click or Enter opens it (`views/workspace.rs` `render_panel`, `open_pr`, `task_panel::pr_row`) | not exercised: no GitHub |

### `WorkspaceHeader`
The TUI does not use `WorkspaceHeader` at all; its workspace panel header is the back button plus a column status (`IN PROGRESS` / `IDLE`), the title, a preview, the folder row and the switcher.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `name` | not used; the workspace panel never shows the workspace name | the idle page's toolbar (`views/workspace.rs` `render_toolbar`); not in the panel (State=Workspace draws none) | ✓ |
| `task_id` | not used; id only in the More popover | not shown: the panel title's fallback when the title is empty (`views/workspace.rs` `render_panel`); gates the status and summary | not shown |
| `title` | not used; the panel shows the task title from its own `IssueFile` (`workspace_panel.rs` `render_task_info`) | panel title, wrapped (`views/workspace.rs` `render_panel`) | ✓ |
| `branch` | not used; branch only in the More popover | the idle page's place line without a worktree (`views/workspace.rs` `render_toolbar` via `location_line`) | ✓ |
| `machine` | not used | the idle page's place line (`views/workspace.rs` `render_toolbar`); a remote panel's worktree tooltip (`render_panel`) | ✓ |
| `is_remote` | not used | `(remote)` on the idle page's place line (`views/workspace.rs` `render_toolbar`); the worktree tooltip names the machine (`render_panel`) | not exercised: no remote machine |
| `agent` | not used; Agent switch label comes from the task's `agent:` frontmatter (`shell/mod.rs` `agent_display_name`) | the agent view's label, `Developer` (`views/workspace.rs` `render_panel`) | ✓ |
| `state` | not used; panel status is the task column (`IN PROGRESS`/`IDLE`, `shell/mod.rs` `status_for_column`, `ws_status_from_model`), not the live badge | the idle page's state, glyph and lowercase words (`views/workspace.rs` `render_toolbar` via `state_decoration`); the panel shows the task's column (IN PROGRESS), as the TUI's | ✓ |

#

### `IssuesModel`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `columns` | equivalent `app.all_columns` + `column_tasks()`, drawn as lanes (`kanban.rs` `render_columns`) | lanes (`views/issues.rs` `render_board`) | ✓ |
| `title` | equivalent `display_label()` (display_name else slug) in title row "Issues · name" (`kanban.rs` `render_title`) | not shown: the Figma Issues frame has no board title (the selected project tab names the project) | not shown |
| `loading` | equivalent `board_loading`: centered "Loading board…" overlay while no tasks (`kanban.rs` `render_full` / `render_loading_overlay`) | "Loading board…" row in each empty column (`views/issues.rs` `render_column`) | not exercised: too brief to see |
| `banner` | equivalent `board_banner` in title row, muted while warm, yellow when stale or cached with no daemon (`kanban.rs` `render_title`) | muted text in header (`views/issues.rs` `render_header`) | not exercised: never stale |
| `connection` | equivalent `input.connection` as muted `Connected · acme/app` in the title row after the banner (`kanban.rs` `render_title`) | `Connected · acme/app` in the header before New issue (`views/issues.rs` `render_header`) | not exercised: the file-system tracker |
| `error` | equivalent: refresh error written to `status_line` (`kanban.rs` `fail_refresh`), shown in footer (`render_footer`) | footer status when no newer status (`views/issues.rs` `render_footer`) | not exercised: refusals showed on their cards |
| `done_loading` | equivalent `input.closed.filling()`: "loading history…" row in done column, in place of "(empty)" (`kanban.rs` `done_history_row`) | "Loading history…" row in done column (`views/issues.rs` `render_column`) | not exercised: no history to page |
| `done_error` | equivalent `input.closed.failure()`: "couldn't load history · retrying" row in done column, the reason in `tui.log` (`kanban.rs` `done_history_row`) | "Couldn't load history" row with a Retry link in done column, the reason in the log (`views/issues.rs` `render_column`, `retry_history`) | not exercised: history read never failed |
| `done_stale` | equivalent `input.closed.stale()`: "History from 27m ago · couldn't refresh · r retry" above the done column's cards, broken between its parts to fit, the refresh key retrying (`kanban.rs` `stale_history_lines`, `retry_history`) | the same note above the done column's cards, with a Retry link; the reason in the log (`views/issues.rs` `render_column`, `history_row`) | not exercised: added after the walk |
| `has_more_done` | equivalent `has_more_done()`: "↓ load more (m)" row in done column, paging GitHub search results while they show (`kanban.rs` `render_column`, `load_more_done`) | "Load more (m)" clickable row in done column, paging GitHub search results while they show (`views/issues.rs` `render_column`, `load_more`) | not exercised: no GitHub |
| `search` | equivalent `app.search.status()`: `/query` in the title row, a muted `…` while a GitHub search is on its way, then the match count or "showing local results" (`kanban.rs` `search_spans`) | a spinner glyph in the toolbar's search field while a GitHub search is on its way, and the match count or "showing local results" beside it (`views/issues.rs` `render_search`, `render_header`) | not exercised: no GitHub |
| `show_workflow_badges` | equivalent computed locally via `show_card_workflow_label`, gates card badge (`kanban.rs` `render_columns` / `card_meta_line`) | not shown: the desktop card always carries its workflow badge, as the Figma card draws it (`views/issues.rs` `card_meta`) | not shown |
| `workflow_filter_label` | equivalent own text " Workflow: All ▾" chip, cyan when set, hidden unless more than one workflow (`kanban.rs` `workflow_chip_text` / `render_title`) | the workflow chip's label while a workflow filter is set, in the Button's Select style; unfiltered the chip reads `Workflows` (the Figma Header), always shown (`views/issues.rs` `render_header`) | ✓ |
| `workspace_filter_label` | equivalent own text " Workspace: All ▾" chip, cyan when set (`kanban.rs` `filter_chip_text` / `render_title`) | the workspace chip's label while a workspace filter is set, in the Select style; unfiltered the chip reads `Workspaces` (`views/issues.rs` `render_header`) | ✓ |

### `ColumnDef`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `status_id` | not shown: bucketing key, move target, collapse override key (`kanban.rs` `task_belongs_to`, `override_key_for`) | not shown: desktop renders `IssueColumn`; `ColumnDef` only used for move targets (`views/board_state.rs` `move_target`) | not shown |
| `status_name` | header label via `column_label` (`kanban.rs` `render_column`, `render_collapsed_column`) | not shown directly (header uses `IssueColumn.label`, built from it) | not shown |
| `category` | header color via `category_color`; done sort + load-more row (`kanban.rs` `render_column`) | not shown: shared board logic only (`board.rs` `sort_column_cards`) | not shown |

### `IssueColumn`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `status_id` | n/a (uses `ColumnDef.status_id`, see above) | not shown: toggle/drop/move key (`views/board_state.rs` `toggle_column`, `drop_target`) | not shown |
| `status_name` | n/a (equivalent `ColumnDef.status_name` is the header source) | not shown: not used (header uses `label`) | not shown |
| `label` | equivalent `column_label(status_name)` header, rotated in collapsed strip (`kanban.rs` `render_column`, `render_collapsed_column`) | column header; letters of collapsed strip (`views/issues.rs` `render_column`, `render_collapsed`) | ✓ |
| `category` | equivalent `ColumnDef.category`: header color (`kanban.rs` `category_color`) | the header's status glyph and its color (`theme/style.rs` `status_icon`, `status_heading`); also picks the done column for history/load-more and done-insertion order (`views/issues.rs` `render_column`, `render_collapsed`, `views/board_state.rs`) | ✓ |
| `collapsed` | equivalent `is_column_collapsed()` picks the collapsed strip (`kanban.rs` `render_columns`) | picks the collapsed strip (`views/issues.rs` `render_board`) | ✓ |
| `cards` | equivalent `column_tasks()`: cards + "(N)" count (`kanban.rs` `render_column`) | cards + count, "(empty)" (`views/issues.rs` `render_column`) | ✓ |

### `IssueCard`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `id` | not shown on card (popover/hit key; shown in popover) | not shown on card: identity/key; shown in drag ghost (`views/issues.rs` `CardGhost`) | not shown |
| `title` | card title, wraps to two lines (`kanban.rs` `render_column`) | card title, two-line clamp (`views/issues.rs` `render_card`) | ✓ |
| `summary` | not shown: the TUI card has no room for an excerpt; the body shows in the popover | excerpt under the title, four-line clamp (`views/issues.rs` `render_card`) | ✓ |
| `blocked` | equivalent `task.is_blocked`: lock prefix + dim title (`kanban.rs` `render_column`) | lock icon + muted title; "blocked by" deps label (`views/issues.rs` `render_card`, `card_meta`) | ✓ |
| `branch` | equivalent `card_branch()` "⎇ branch" on meta line (`kanban.rs` `card_meta_line`) | branch after the workflow badge, muted (`views/issues.rs` `card_meta`) | ✓ |
| `workflow` | not shown: raw `task.workflow` only feeds workflow-name resolution | not shown: not used anywhere | not shown |
| `workflow_name` | equivalent `task_workflow_name()` badge (`kanban.rs` `card_meta_line`) | workflow badge on every card (`views/issues.rs` `card_meta`, `workflow_badge`) | ✓ |
| `assignee` | not shown on card: `assigned_to` drives workspace filter and the footer "workspace" hint (`kanban.rs` `render_footer`) | not shown on card (the Figma card has no assignee): detail's workspace row (`views/task_detail.rs` `render`); assign picker mark | not shown |
| `tracker_owner` | remote tracker only: a card that isn't the user's leads its meta line with `@login` / `unassigned`, or `claim on start` when starting it assigns it to the user, in yellow (`kanban.rs` `card_meta_line`); the TUI board has no Start to withhold | remote tracker only: a card that isn't the user's leads its meta line with `@login` / `unassigned` / `claim on start` (`views/issues.rs` `card_meta`); `s` shows the `--take` hint instead of starting (`views/board_state.rs` `start`, via `IssueCard::start_refusal`) | not exercised: no remote tracker |
| `home` | a tracked card's meta line shows the tracker's mark and identifier (`◆ ENG-482`, `● #123`) after any owner and before the workflow badge; a local card shows nothing (`kanban.rs` `card_meta_line`, via `view::tracker_tag`) | a tracked card's meta line shows the tracker's logo and identifier after any owner and before the workflow badge; a local card shows nothing (`views/issues.rs` `card_meta`, `tracker_tag`) | ✓ |
| `priority` | not shown: ordering and reorder slots only | not shown: ordering only (sort in `board.rs`) | not shown |
| `depends_on` | not shown on card (popover only) | "depends on / blocked by ids" meta line (`views/issues.rs` `card_meta`) | ✓ |
| `status_id` | n/a (bucketing via `resolved_status_id`) | not shown: written on optimistic move only (`views/board_state.rs` `apply_open`) | not shown |
| `stored_status` | n/a: TUI moves send no expected state (`kanban.rs` `ExecutorMovePersister`) | not shown: mutation expected state (`IssueCard::expected`, `views/board_state.rs`) | not shown |
| `updated_at` | n/a (raw `task.updated_at` used for done ordering only) | not shown: mutation expected state + revised check (`views/board_state.rs`) | not shown |
| `estimate` | equivalent `BoardInput::estimate(id)`: the card's last row is a bar of elapsed / estimate, yellow once overdue, only on a card with an estimate (`kanban.rs` `estimate_bar_line`) | a 3pt bar flush along the card's bottom edge, clipped to its corners, accent fill over a track, warning color once overdue, only on a card with an estimate (`views/issues.rs` `render_card`, `estimate_bar`) | not exercised: no estimate set |

### `DepBadge`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `id` | equivalent dep id in popover deps row (`kanban.rs` `popover_header`) | card meta deps list (`views/issues.rs` `card_meta`); detail deps row (`views/task_detail.rs` `render`) | ✓ |
| `status` | equivalent `columns.get(dep)` as "[status]" or "[missing]" in popover (`kanban.rs` `popover_header`) | "[status]" or "[missing]" in detail (`views/task_detail.rs` `render`); not on card | ✓ |
| `done` | equivalent: dep text colored by its column category, green when done, red when missing (`kanban.rs` `popover_header`) | `✓` after a done dependency in the detail, monochrome (`views/task_detail.rs` `dep_text`) | not exercised: no done dependency |

### `BoardFilters`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `workflow` | equivalent `app.workflow_filter`: narrows columns/cards, chip text + cyan highlight (`kanban.rs` `task_belongs_to`, `workflow_chip_text`) | narrows model in `IssuesModel::build`; surfaces as chip label and dropdown cursor (`views/board_state.rs`) | ✓ |
| `workspace` | equivalent `app.workspace_filter`: filters cards, chip text + cyan highlight (`kanban.rs` `task_matches_filter`, `filter_chip_text`) | filters model in `IssuesModel::build`; chip label, dropdown cursor, persisted (`views/board_state.rs`) | ✓ |
| `search` | equivalent `app.search` (`BoardSearch`): `/` types the query in the title row, Enter keeps it, Esc clears it; a GitHub search on a GitHub board, else a filter by title, id and branch (`kanban.rs` `set_search`, `task_matches_search`; `handlers/kanban.rs` `handle_search_key`) | the toolbar's Search field; the same `BoardSearch` in `IssuesModel::build_searched` (`board_search.rs`), `/` focuses it, Esc clears it (`views/issues.rs` `render_search`, `views/board_state.rs` `set_search`) | ✓ |

### `TaskDetailModel`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `id` | equivalent `task.id` "id:" row (`kanban.rs` `popover_header`) | Header's `Workflow / id` (`views/task_detail.rs` `header`) | ✓ |
| `title` | equivalent `task.title` in popover border title (`kanban.rs` `render_task_popover_into`) | pane title, Desktop/Title, edited in place (a `DocEditor` on the draft's title; blank is held back with an inline message) (`views/task_detail.rs` `details`, `views/doc_editor`) | ✓ |
| `status_id` | not shown (popover keyed by task id) | not shown: not used | not shown |
| `status_label` | equivalent but different source: `column_label(task.column.default_status_name())`, stored column not resolved status (`kanban.rs` `popover_header`) | not shown: `status_name` instead (the Figma frame spells the status as the workflow does) | not shown |
| `status_name` | not shown: the popover shows the column label (`status_label`) | the Status picker's value when no change is settling (`views/task_detail.rs` `properties`; `BoardState::pane_properties` shows an in-flight move's target) | ✓ |
| `category` | equivalent: status text colored by `column_color(task.column)` (`kanban.rs` `popover_header`) | Status property's status glyph (`views/task_detail.rs` `properties`) | ✓ |
| `priority` | "priority:" on column row (`kanban.rs` `popover_header`) | not shown raw: the Priority property shows the task's 1-based place in its stored queue, "N in queue" (`shelbi_app::task_properties::queue_position`, `views/task_detail.rs` `properties`) | not shown |
| `assignee` | "workspace: @ws" when set; footer workspace hint (`kanban.rs` `popover_header`, `render_task_popover_into`) | not a property (the Task pane frames dropped the Workspace row); More offers Open workspace only when set, and the assign picker marks it "(assigned)" (`board_state.rs` `pane_actions`, `issues.rs` `render_assign`) | not shown |
| `tracker_owner` | equivalent `StartPolicy::owner`: "owner:" row, `me` or `@login` plus `owner_note` (the `--take` hint, or that starting assigns it to the user), remote tracker only; not in the review popover (`kanban.rs` `popover_header`) | Owner property, `Me` or `@login` plus `owner_note`, remote tracker only; leaves Start out of More when not the user's (`views/task_detail.rs` `properties`, `board_state.rs` `pane_actions`) | not exercised: no remote tracker |
| `branch` | equivalent but raw `task.branch` only, no templated base branch (`kanban.rs` `popover_header`) | Branch property in the mono face, resolved `card_branch`, selectable (More copies it); "Created when work starts" when none (`views/task_detail.rs` `properties`) | ✓ |
| `workflow_name` | not shown | Header's `Workflow / id`, and the Workflow picker's value when no change is settling, capitalized (`views/task_detail.rs` `workflow_label`) | ✓ |
| `depends_on` | deps row with "[status]" (`kanban.rs` `popover_header`) | Depends on property with "[status]", when any (`views/task_detail.rs` `properties`) | ✓ |
| `blocked` | "blocked by" vs "depends on" label (`kanban.rs` `popover_header`) | "Blocked by" vs "Depends on" label (`views/task_detail.rs` `properties`) | ✓ |
| `pr` | equivalent `board::task_pr(task)`: "pr:" row, `#2137 ↗` then the state and the colored CI result; `p` or a click on the row opens the page, the footer offers it (`kanban.rs` `popover_header`, `render_task_popover_into`, `handlers/kanban.rs`) | PR property: the `#2137 ↗` link, then the state and the colored CI result; `p` and More's Open pull request open it too (`views/task_detail.rs` `properties`, `views/task_panel.rs` `pr_value`, `views/board_state.rs` `open_pr`) | not exercised: no GitHub |
| `estimate` | equivalent `BoardInput::estimate(id)`: "estimate:" row, `2h · 1h 12m elapsed (60%)`, yellow `(overdue)` past it, only while the issue has one (`kanban.rs` `popover_header`, via `shelbi_app::estimate`) | Estimate property, the same text, in the warning color once overdue, only while the issue has one (`views/task_detail.rs` `properties`, via `shelbi_app::estimate`) | not exercised: no estimate set |
| `agent_session` | equivalent `BoardInput::agent_session(id)`: "session:" row, `Claude Code 7d2c6c1e-…`, with what a relaunch does under it (`resumes on relaunch`), only while a slot holds the issue (`kanban.rs` `popover_header`, via `shelbi_app::agent_session`) | Session property, the same two lines, the first selectable, only while a slot holds the issue (`views/task_detail.rs` `properties`, via `shelbi_app::agent_session`) | not exercised: no agent at work |
| `created` | "created:" row (`kanban.rs` `popover_header`) | "Created Oct 26" under the body (`views/task_detail.rs` `short_date`) | ✓ |
| `updated` | "updated:" on created row (`kanban.rs` `popover_header`) | "Updated Oct 28" beside it (`views/task_detail.rs` `short_date`) | ✓ |
| `body` | markdown body, scrollable (`kanban.rs` `render_task_popover_into` via `markdown::render_note`) | the formatted body in the pane's scroll, edited in place WYSIWYG (`shelbi_app::markdown_edit` over the source; checkboxes click; "Write a description…" placeholder when empty); More / `e` put the keys in it (`views/task_detail.rs` `details`, `views/doc_editor`) | ✓ |
| `board_reason` | equivalent `BoardInput::board_reason(id)`: "board:" row under the id, yellow while held; `w` (a fixed key, like `t`) opens each rule's conditions under it, aligned as `shelbi issue why` prints them; the footer offers it while there's a trace; only under board rules (`kanban.rs` `board_reason_lines`, `handlers/kanban.rs`) | Board property, in the warning color while held; its Why button opens the same aligned trace in the mono face; only under board rules (`views/task_detail.rs` `board_reason`) | not exercised: no tracker rules |

### `BoardReason`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `line` | the popover's "board:" row (`kanban.rs` `board_reason_lines`) | the Board property's text (`views/task_detail.rs` `board_reason`) | not exercised: no tracker rules |
| `held` | the row in yellow (`kanban.rs` `board_reason_lines`) | the text in the warning color (`views/task_detail.rs` `board_reason`) | not exercised: no tracker rules |
| `rows` | under the row while `w` has it open, via `shelbi_core::matching::render_rows`; `w` and its hint only when there are rows (`kanban.rs` `board_reason_lines`, `KanbanApp::toggle_popover_why`) | under the property while Why has it open, via `render_rows`; Why only when there are rows (`views/task_detail.rs` `board_reason`) | not exercised: no tracker rules |
| `attrs` | a dim line under the open trace (`kanban.rs` `board_reason_lines`) | the open trace's last line (`views/task_detail.rs` `board_reason`) | not exercised: no tracker rules |

### `MachinesModel`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `display_name` | title bar after "Machines", falls back to project slug (`machines.rs` `display_label` / `render_title`) | header after "Machines", falls back to slug (`views/machines_state.rs` `title`, `views/machines.rs` `render`) | ✓ |
| `machines` | one header line plus workspace lines per machine; "No machines declared" when empty (`machines.rs` `render_body`) | one group per machine; same empty text; footer also shows a total "N workspaces" count via `workspace_count` (`views/machines.rs` `render_body` / `render`) | ✓ |

### `MachineRow`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `name` | bold machine heading (`machines.rs` `machine_header_line`) | machine heading, Base Medium, loud (`views/machines.rs` `machine_header`) | ✓ |
| `kind` | not shown: `is_local` is used instead | not shown: `is_local` is used instead | not shown |
| `host` | `ssh <host>` location label (`machines.rs` `machine_header_line`); also feeds prober targets (`probe_targets`) | `ssh <host>` location label (`views/machines.rs` `machine_header`); also feeds prober targets | not exercised: no remote machine |
| `is_local` | "local" vs `ssh <host>`; gates reachability and binary badges (`machines.rs` `machine_header_line`) | same (`views/machines.rs` `machine_header`) | ✓ |
| `tags` | `[a, b]` badge in workflow-badge color (`machines.rs` `machine_header_line`) | `[a, b]` in the workflow badge's text color on the line under the heading (`views/machines.rs` `machine_metadata`) | not exercised: the machine has no tags |
| `remote` | remote binary `path vX` / incompatible / "not set up" badge, remotes only (`machines.rs` `machine_header_line`) | same text on the line under the heading, muted when resolved, remotes only (`views/machines.rs` `machine_metadata`) | not exercised: no remote machine |
| `workspace_badge`, `task_cell` (methods) | an idle workspace on a machine Tailscale says is offline reads `offline`, in its state and its task cell; one with an issue keeps saying which (`machines.rs` `workspace_line`) | same words, same cells (`views/machines.rs` `state_cell`, `workspace_row`) | not exercised: no remote machine |
| `reachability` | reachable / checking / unreachable badge, remotes only, error truncated at 40; a machine Tailscale says is offline reads `● offline · last seen 2h ago` (`machines.rs` `reachability_span`) | same label after the ssh host, remotes only, error truncated at 80 with the whole reason on hover; offline reads `● offline`, with "Last seen 2h ago" on the line under it (`views/machines.rs` `machine_header`, `machine_metadata`) | not exercised: no remote machine |
| `notice` | a yellow line under the heading, when someone has to act: "Workers here can't report back. Restart them when you can.", or "Needs approval." with Tailscale's link (`machines.rs` `render_body`) | same line, under the tags and the binary (`views/machines.rs`) | not exercised: no remote machine |
| `workspaces` | one line per workspace, "(no workspaces)" when empty (`machines.rs` `render_body`) | one clickable row per workspace, "(no workspaces)" when empty (`views/machines.rs` `render_body`) | ✓ |

### `MachineWorkspace`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `name` | 18-char name column; also what Enter opens (`machines.rs` `workspace_line`, `selected_workspace`) | 150px name column; also what click/Enter focuses (`views/machines.rs` `workspace_row`, `views/machines_state.rs` `focus_selected`) | ✓ |
| `is_review_slot` | not shown: never read by the view | not shown: never read by the view (review rows are recognized via `review` / `assignment`) | not shown |
| `state` | observed-state badge (`machines.rs` `workspace_line`) | 76px observed-state column; a serving review slot reads `review` (the Figma frame) (`views/machines.rs` `state_cell`) | ✓ |
| `current_task` | not shown: the task cell uses `assignment`, as on the desktop (`dt-parity-audit`) | not shown: the task cell uses `assignment` instead | not shown |
| `assignment` | `in_progress: <ids>` / `review: <id>` / "idle" cell (`machines.rs` `workspace_line`) | `<status>: <title>` via `MachineWorkspace::task_cell`, the ids cell on hover (`views/machines.rs` `workspace_row`) | ✓ |
| `agent` | agent column, `-` when idle (`machines.rs` `workspace_line`) | not shown: the Figma frame's third column is the runner (`dt-figma-machines`) | not shown |
| `runner` | not shown: the TUI keeps its agent column | 96px runner column (`Codex`, `Claude`), `—` when idle (`views/machines.rs` `workspace_row`) | ✓ |
| `task_title` | task title after the assignment cell (`machines.rs` `workspace_line`) | the title in the task cell, `<status>: <title>` (`MachineWorkspace::task_cell`, `views/machines.rs` `workspace_row`) | ✓ |
| `branch` | `⎇ branch` (`machines.rs` `workspace_line`) | `⎇ branch`, right-aligned (`views/machines.rs` `workspace_row`) | ✓ |
| `review` | review server state and URL (`machines.rs` `workspace_line`) | `starting` while the server isn't up, and the clickable URL (`views/machines.rs` `workspace_row`) | ✓ the slot's state; no URL, since the sandbox serves nothing |

### `ReviewSlot`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `task_id` | not shown directly: the same id appears via `assignment` (`review: <id>`) | not shown directly: the same id appears via `assignment` (`review: <id>`), which `MachinesModel::build` derives from this field (`views/machines.rs` `workspace_row`) | not shown |
| `state` | "serving" (cyan) / "starting" (gray) via `ReviewSlot::label` (`machines.rs` `workspace_line`) | "starting" (muted) via `ReviewSlot::label`; serving shows only as the state column's `review` (`views/machines.rs` `workspace_row`) | ✓ |
| `url` | URL after the state (`machines.rs` `workspace_line`); not clickable in a terminal | clickable URL with external-link icon, opens in browser (`views/machines.rs` `workspace_row`) | not exercised: the sandbox serves nothing |

### `MachinesInput`
Neither client builds or reads `MachinesInput`. Both call the shared reader `shelbi_orchestrator::machines_model::read_machines_model` (`crates/shelbi-orchestrator/src/machines_model.rs`), which fills it and maps it through `MachinesModel::build`; the clients only see the resulting `MachinesModel`. So each field's parity is the parity of the output field it feeds.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `display_name` | via `MachinesModel.display_name`: title (`machines.rs` `render_title`) | via `MachinesModel.display_name`: header (`views/machines.rs` `render`) | ✓ |
| `machines` | via `MachineRow` name/kind/host/is_local/tags: machine header (`machines.rs` `machine_header_line`) | via same: machine header (`views/machines.rs` `machine_header`) | ✓ |
| `workspaces` | via `MachineWorkspace.name` (+ `is_review_slot`, unshown): workspace lines (`machines.rs` `workspace_line`) | via same: workspace rows (`views/machines.rs` `workspace_row`) | ✓ |
| `records` | via `MachineRow.remote`: binary badge (`machines.rs` `machine_header_line`) | via same: binary badge (`views/machines.rs` `machine_header`) | not exercised: no remote machine |
| `notices` | via `MachineRow.notice`: the line under the heading (`machines.rs` `render_body`) | via same (`views/machines.rs`) | not exercised: no remote machine |
| `statuses` | via `state` only (badge); `current_task` unshown (`machines.rs` `workspace_line`) | via `state` only (badge); `current_task` unshown (`views/machines.rs` `workspace_row`) | ✓ |
| `in_progress` | via `assignment`, `agent`, `task_title`, `branch` (`machines.rs` `workspace_line`) | via `assignment`, `agent`, `task_title`, `branch` (`views/machines.rs` `workspace_row`) | ✓ |
| `review_slots` | via `review` (state + URL) and `assignment` (`machines.rs` `workspace_line`) | via `review` (state + URL) and `assignment` (`views/machines.rs` `workspace_row`) | ✓ |
| `branches` | via `branch` (`machines.rs` `workspace_line`) | via `branch` (`views/machines.rs` `workspace_row`) | ✓ |
| `titles` | via `task_title` (`machines.rs` `workspace_line`) | via `task_title` (`views/machines.rs` `workspace_row`) | ✓ |
| `runners` | not shown (via `runner`, which the TUI doesn't draw) | via `runner` (`views/machines.rs` `workspace_row`) | ✓ |

### `ReviewPanelModel`
The desktop renders `ReviewPanelModel` directly (`views/review.rs` builds it with `ReviewPanelModel::build`). The TUI does not consume this model: its `ReviewPanel` (`review_panel.rs`) is built from `ReviewOpenParams` (task id, slot, worktree, editor name, a `has_review_url` bool, and the `IssueFile`) in `shell/mod.rs` `build_review_interface`. The TUI column maps each field to the equivalent datum.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `task_id` | `id` row in the More popover header, from the `IssueFile` (`kanban.rs` `popover_header`, opened by `shell/overlays.rs` `task_description`); also keys approve/reject | title fallback when the title is empty (`views/review.rs` `render_panel`); also keys approve/reject | ✓ |
| `slot` | not shown: binds the content sessions (`shell/review.rs` `show_chat` / `show_role`) | not shown: binds the content sessions and the user shell (`views/review.rs` `content_target`, `start_shell`) | not shown |
| `title` | bold task-info title (`review_panel.rs` `render_full` via `panel.rs` `render_task_info`); More popover title (`kanban.rs` `render_task_popover_into`) | Base/Medium title (`views/review.rs` `render_panel` via `task_panel::summary`) | ✓ |
| `body` | More popover markdown body (`kanban.rs` `render_task_popover_into`) | not shown as markdown: gates More via `has_body` (`views/review.rs` `render_panel`) | not shown |
| `description` | 3-line preview, computed from the raw body with the same `description_text` (`panel.rs` `description_preview`) | clamped to five lines, More opening the task pane over the screen (`views/review.rs` `render_panel` via `task_panel::summary`; the window draws the board's pane, `app.rs` `open_task_over`) | ✓ |
| `worktree` | left-truncated folder row, always shown, the first info row under the summary (`review_panel.rs` `render_full` via `panel.rs` `render_info_rows`) | worktree row, its last four components, Open reveals it in Finder, no Open on a remote slot; the first info row under the summary (`views/review.rs` `render_panel` via `task_panel::worktree_row`) | ✓ Open opens it in the file manager (`xdg-open`); its tooltip said Finder, fixed here |
| `status_label` | hardcoded "Ready for review" beside back button (`review_panel.rs` `render_full`) | not shown: the panel shows the task's column (REVIEW, the purple glyph) beside the back button, as State=Review draws it (`views/review.rs` `render_panel`) | not shown |
| `editor_name` | "Edit in <editor>" switch label (`review_panel.rs` `switch_entry`) | same label (`views/review.rs` `render_panel`) | ✓ |
| `apps` | Edit / View Diff launch the app instead of a pane (`review_panel.rs` `with_apps`) | same (`views/review.rs` `PanelEffect::OpenApp`) | ✓ |
| `review_url` | not shown: only a `has_review_url` bool gating the Open Browser switch (`review_panel.rs` `rows`); URL, with the task's review path joined on, resolved at click time (`review_panel.rs` `review_url`) | the URL the Web Browser row opens, the server's base with `review_path` joined on; the row's tooltip (`views/review.rs` `render_panel`, `render_waiting_browser`); gates the row | not exercised: the tooltip wasn't hovered |
| `review_path` | after the Open Browser label, `Open Browser · /about`, cut with `…` past 32 characters (`review_panel.rs` `switch_entry` via `ReviewSwitch::label_at`); opened joined onto the server URL (`review_panel.rs` `review_url`) | after the Web Browser label, `Web Browser · /about` (`views/review.rs` `render_panel`, `switch_label` via `with_review_path`); `review_url` already has it joined on | not exercised: no task had a review path |
| `pr` | `⇵ PR #2137 ●` under the branch, the dot in the CI's color (no state or CI words); Enter on it and a click open it (`review_panel.rs` `render_full` via `panel.rs` `render_info_rows`; `PanelEffect::OpenPr` in `shell/mod.rs`) | the PR row under the branch: the pull-request icon, `PR #2137`, one CI-colored dot, the URL, state and CI in its tooltip; Enter and a click open it (`views/review.rs` `render_panel` via `task_panel::pr_row`, `PanelEffect::OpenPr`) | not exercised: no GitHub |
| `branch` | `⎇ <branch>` under the folder, hidden without one; Enter or a click copies it with a `Copied <branch>` toast (`review_panel.rs` `render_full` via `panel.rs` `render_info_rows`; `ReviewAction::CopyBranch` in `shell/mod.rs`) | the branch row under the worktree (git-branch icon, the name cut at the end), hidden without one; Enter or a click copies it with a toast (`views/review.rs` `render_panel` via `task_panel::branch_row`, `PanelEffect::CopyBranch`) | ✓ |
| `remote_machine` | not shown: the TUI has no remote info for a review | not shown as text: `is_remote` drops Open from the worktree row and Diff/Editor from `switch_items` (`views/review.rs` `render_panel`) | not exercised: no remote machine |
| `switch_items` | own fixed list Reviewer / View Diff / Edit in / (Open Browser) (`review_panel.rs` `rows` / `switch_entry`) | nav rows iterated from the model with ⌃N hints, the browser labelled "Web Browser", then Shell (`views/review.rs` `render_panel`) | ✓ with Alt+1 to Alt+4 (⌃N on the Mac) |
| `server` | state glyph + sub-state name and location under the folder row, live from the sidebar row (`review_panel.rs` `render_server_line`, fed by `shell/mod.rs` `apply_snapshot`); no health check or sub-state detail (the TUI has no `ready:` facts for the slot) | the Web Browser row: inert with a muted "loading…" in place of its ⌃4 hint until serving, the sub-state, detail and health check in its tooltip (`views/review.rs` `render_waiting_browser`); State=Review draws no server block | ✓ |

### `OnboardingModel`
The Orchestrator view's onboarding (`orch-onboarding`), built by `shelbi_app::onboarding::OnboardingState::model` and shown in place of the orchestrator's terminal while the project's orchestrator isn't set up.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `step` | which step the page draws: intro, harness, instructions (`shell/onboarding.rs` `render`) | which step the view draws (`views/onboarding.rs` `render`, `render_intro`, `render_harness`, `render_instructions`) | ✓ |
| `loading` | "Loading…" in the pickers and the editor, Continue and Launch dimmed (`shell/onboarding.rs` `render_harness`, `area_lines`) | "Loading…" in the pickers and in place of the editor, Continue and Launch disabled (`views/onboarding.rs` `render_harness`, `render_instructions`) | not exercised: too brief to see |
| `harnesses` | the Harness box (the selected one's label, its provider muted) and its picker's rows; ← → step through them (`picker.rs` `select_lines`, `harness_labels`, `render_menu` via `shell/onboarding.rs` `choices`) | the Harness picker's button (label, provider muted) and its menu rows (`views/harness_picker.rs` `picker_button`, `fields`, from `views/onboarding.rs` `render_harness`) | ✓ |
| `models` | the Default model picker's rows, then "Custom model…" (typed in the box) (`shell/onboarding.rs` `choices`, `render_menu`) | the Default model menu's rows (`views/onboarding.rs` `render_harness`); a model already on disk is kept as a row, as the agent editor keeps it | not exercised: the menu wasn't opened |
| `model_label` | the Default model box's text (`shell/onboarding.rs` `render_harness`) | the Default model button's label (`views/onboarding.rs` `render_harness`) | ✓ |
| `model_enabled` | a disabled box, out of the Tab order (`shell/onboarding.rs` `items`, `render_harness`) | the button dimmed with no menu (`views/onboarding.rs` `render_harness`) | ✓ |
| `model_note` | in place of the helper under Default model (`shell/onboarding.rs` `render_harness`) | in place of the helper under Default model (`views/onboarding.rs` `render_harness`) | ✓ |
| `instructions` | the editor's text, kept in the page's `TextArea` (`shell/onboarding.rs` `area_lines`) | the editor's text, kept in its `TextareaState` (`views/onboarding.rs` `loaded`, `render_instructions`) | ✓ |
| `error` | red, over the step's rule (`shell/onboarding.rs` `error_rows`) | red, over the step's rule (`views/onboarding.rs` `render_harness`, `render_instructions`) | not exercised: no error |
| `busy` | "Saving…" / "Launching…" on a disabled button; keys and clicks wait (`shell/onboarding.rs` `render_harness`, `render_instructions`) | the same labels on disabled buttons (`views/onboarding.rs` `render_harness`, `render_instructions`) | ✓ |

### `OrchestratorSwitchModel`
Switch provider (`orchestrator-provider-switch`; every agent session since `agent-provider-switcher`), built by `shelbi_app::orchestrator_switch::SwitchState::model`: the desktop's chip and panel over the Orchestrator view, a working workspace and a review (`app.rs` `sync_worker_switch`); the TUI's chip at the same session's top right (`shell/provider_chip.rs`) and the dialog it, the palette (Switch Provider · <workspace> (<Agent>) over a worker, Switch Orchestrator Provider) or the `switch_provider` key (Alt+S) opens.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `chip` | "Now on …" at the dialog's top (`overlay/orchestrator_switch.rs` `rows`), and the chip at the session's top right, `Claude Code · Opus ▾` (`shell/provider_chip.rs` `render`) | the chip's label at the view's top right, hidden until read (`views/orchestrator_switch.rs` `render_chip`) | not walked: added after it |
| `open` | not shown: the shell holds the dialog as an overlay while it's up (`shell/overlays.rs` `ActiveOverlay::OrchestratorSwitch`) | the panel and its scrim draw while it's true (`views/orchestrator_switch.rs` `render`) | not walked: added after it |
| `loading` | "Loading…" in both boxes and in place of "Now on" (`overlay/orchestrator_switch.rs` `rows`) | "Loading…" on both pickers, disabled (`views/harness_picker.rs` `fields` from `render_panel`) | not walked: added after it |
| `harnesses` | the Harness box and its picker's rows (every runner kind: Claude Code, Codex, OpenCode, Grok, Antigravity, Pi, Generic); ← → step through them (`overlay/orchestrator_switch.rs` `rows`, `choices`, `picker.rs` `harness_labels`) | the Harness picker's button and menu, the same runners (`views/harness_picker.rs` `fields` from `render_panel`) | not walked: added after it |
| `models` | the Model picker's rows, then "Custom model…" (typed in the box); OpenCode, Grok, Antigravity and Pi list what their CLI reports (`shelbi_app::runner_models`), filled in on the next redraw once the probe answers (`overlay/orchestrator_switch.rs` `choices`, `picker.rs` `model_labels`) | the Model menu's rows and Custom model…; an open panel waits for a live catalog and redraws (`views/harness_picker.rs` `fields`, `watch_runner_models`) | not walked: added after it |
| `model_label` | the Model box's text (`overlay/orchestrator_switch.rs` `rows`) | the Model button's label (`views/orchestrator_switch.rs` `render_panel`) | not walked: added after it |
| `model_enabled` | a disabled box, out of the Tab order (`overlay/orchestrator_switch.rs` `items`, `rows`) | the button dimmed with no menu (`views/harness_picker.rs` `fields`) | not walked: added after it |
| `model_note` | muted under the Model box (`overlay/orchestrator_switch.rs` `rows`) | in place of the helper under Model (`views/harness_picker.rs` `fields`) | not walked: added after it |
| `title` | the dialog frame's title ("Switch provider for alpha (Developer)") (`overlay/orchestrator_switch.rs` `render`) | the panel's title line and its accessible name (`views/orchestrator_switch.rs` `render_panel`) | not walked: added after it |
| `scopes` | the Apply to row, `(•) This session   ( ) Developer default`; Tab stops on it, ← → or Space pick, a click picks (`overlay/orchestrator_switch.rs` `scope_line`, `scope_hits`) | Apply to radios under the pickers (`views/orchestrator_switch.rs` `render_scopes`) | not walked: added after it |
| `scope_enabled` | the row dimmed and out of the Tab order while loading or busy (`overlay/orchestrator_switch.rs` `items`, `scope_line`) | the radios dimmed with no click (`views/orchestrator_switch.rs` `render_scopes`) | not walked: added after it |
| `scope_note` | muted under the Apply to row (`overlay/orchestrator_switch.rs` `rows`) | muted under the radios (`views/orchestrator_switch.rs` `render_scopes`) | not walked: added after it |
| `body` | wrapped over the progress line: that the new provider reads the conversation, stays in it, or gets a handoff (`overlay/orchestrator_switch.rs` `rows`) | the panel's body line (`views/orchestrator_switch.rs` `render_panel`) | not walked: added after it |
| `warning` | ⚠ and the text in yellow over the body, once the check on opening finds the session out of usage and its conversation unreadable (`overlay/orchestrator_switch.rs` `check`, `rows`) | a warning callout over the body (`views/orchestrator_switch.rs` `check`, `render_panel`) | not walked: added after it |
| `progress` | the daemon's phase in bold cyan over the buttons ("Reading the conversation…", "Starting Codex…") (`overlay/orchestrator_switch.rs` `rows`) | the phase beside a spinner over the buttons (`views/orchestrator_switch.rs` `render_panel`) | not walked: added after it |
| `error` | red, wrapped, over the buttons (`overlay/orchestrator_switch.rs` `rows`) | red under the body (`views/orchestrator_switch.rs` `render_panel`, `error_line`) | not walked: added after it |
| `cancel_label` | the left button: Cancel, or Keep <previous> after a failure (`overlay/orchestrator_switch.rs` `buttons`) | the Cancel button's label (`views/orchestrator_switch.rs` `render_panel`) | not walked: added after it |
| `switch_label` | the primary button: Switch & reload, Switch without handoff (out of usage with a conversation that can't be read, or a running switch waiting for a turn or a handoff), or Try again (`overlay/orchestrator_switch.rs` `buttons`) | the primary button's label (`views/orchestrator_switch.rs` `render_panel`) | not walked: added after it |
| `can_switch` | the primary button enabled, also to end a running switch's wait; the focus moves off it when a switch starts, so a second Enter doesn't (`overlay/orchestrator_switch.rs` `buttons`) | the primary button enabled, else disabled; Return never ends a running switch's wait (`views/orchestrator_switch.rs` `render_panel`) | not walked: added after it |
| `busy` | both buttons and pickers disabled, Esc waits (`overlay/orchestrator_switch.rs` `buttons`, `press`) | both buttons and pickers disabled (no spinner on Switch & reload: the progress line has it), Esc waits (`views/orchestrator_switch.rs` `render_panel`, `close`) | not walked: added after it |

### `ScopeOption`
One Apply to choice of a provider switch (`agent-provider-switcher`), built by `shelbi_app::orchestrator_switch::SwitchState::scopes`.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `scope` | what a pick or click selects (`overlay/orchestrator_switch.rs` `scope_hits`) | what a radio's click selects (`views/orchestrator_switch.rs` `render_scopes`) | not walked: added after it |
| `label` | the choice's text after its `( )` (`overlay/orchestrator_switch.rs` `scope_spans`) | the radio's label and accessible name (`views/orchestrator_switch.rs` `render_scopes`) | not walked: added after it |
| `selected` | `(•)` and bold (`overlay/orchestrator_switch.rs` `scope_spans`, `scope_line`) | the filled radio (`views/orchestrator_switch.rs` `render_scopes`) | not walked: added after it |

### `HarnessOption`
Built by `shelbi_app::harness_picker::HarnessPicker::harnesses` for the onboarding's Harness and the new-project flow's Default Harness.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `kind` | not shown: what choosing the row selects (`shell/onboarding.rs` `choose`, `overlay/add_project.rs` `choose`) | not shown: what choosing the row selects; the row's selector (`views/harness_picker.rs` `fields`) | not shown |
| `label` | box text and picker row (`picker.rs` `select_lines`, `harness_labels`) | button label and menu row (`views/harness_picker.rs` `picker_button`, `fields`) | ✓ |
| `provider` | muted after the label in the box and the row (`picker.rs` `select_lines`, `harness_labels`) | muted after the label on the button and the row (`views/harness_picker.rs` `picker_button`, `fields`) | ✓ |
| `selected` | the box's choice and the row's ✓ (`picker.rs` `render_menu`; `shell/onboarding.rs` `render_harness`, `overlay/add_project.rs` `defaults_rows`) | the button's choice and the row's selected fill (`views/harness_picker.rs` `fields`) | ✓ |

### `ModelOption`
Built by `shelbi_app::harness_picker::HarnessPicker::models` for both Default model pickers. OpenCode's rows are the models `shelbi_app::opencode_models` lists (none until it answers); both clients add "Custom model…" after the rows.

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `model` | not shown: what choosing the row selects (`shell/onboarding.rs` `choose`, `overlay/add_project.rs` `choose`) | not shown: what choosing the row selects (`views/harness_picker.rs` `fields`) | not shown |
| `label` | picker row (`picker.rs` `model_labels`) | menu row (`views/harness_picker.rs` `fields`) | not exercised: the menu wasn't opened |
| `selected` | the row's ✓ (`picker.rs` `render_menu`) | the row's selected fill (`views/harness_picker.rs` `fields`) | not exercised: the menu wasn't opened |

### `NewTaskModel`
The New task dialog (`new-task-dialog`), built by `shelbi_app::new_task::NewTaskForm::model`; the copy is in `shelbi_app::new_task`. TUI: `overlay/new_task.rs`. Desktop: `views/new_task.rs` (Figma `2730:10845`).

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `title` | the Title box's text, the caret while typed in (`overlay/new_task.rs` `title_field`; typing kept in the dialog's `TextArea`) | the Title field's text (`views/new_task.rs` `render`, kept in its `InputState`) | ✓ |
| `workflow` | the Workflow box's value (`overlay/new_task.rs` `pickers`) | the Workflow button's label (`views/new_task.rs` `render_pickers`) | ✓ |
| `workflows` | the Workflow picker's rows, the chosen one ✓ (`overlay/new_task.rs` `render_menu`) | the Workflow menu's rows, the chosen one checked (`views/new_task.rs` `menu_row`) | ✓ |
| `status` | the Status box's value (`overlay/new_task.rs` `pickers`) | the Status button's label (`views/new_task.rs` `render_pickers`) | ✓ |
| `status_category` | the status glyph before the Status value, in its category color (`overlay/new_task.rs` `select_lines`) | the status glyph in the Status button's Left Icon slot (`views/new_task.rs` `render_pickers`) | ✓ |
| `statuses` | the Status picker's rows, each with its glyph (`overlay/new_task.rs` `render_menu`) | the Status menu's rows, each with its glyph (`views/new_task.rs` `menu_row`) | ✓ |
| `priority` | the Priority box's value (`overlay/new_task.rs` `pickers`) | the Priority button's label (`views/new_task.rs` `render_pickers`) | ✓ |
| `priorities` | the Priority picker's rows (`overlay/new_task.rs` `render_menu`) | the Priority menu's rows (`views/new_task.rs` `menu_row`) | ✓ |
| `rule` | the Board rule box's value across the row under the pickers, hidden when `None` (`overlay/new_task.rs` `rule_picker`) | the Board rule button's label under the pickers, hidden when `None` (`views/new_task.rs` `render_pickers`) | not exercised: no board rules on the test project |
| `rules` | the Board rule picker's rows (`overlay/new_task.rs` `render_menu`) | the Board rule menu's rows (`views/new_task.rs` `menu_row`) | not exercised: no board rules on the test project |
| `rule_note` | the line under the Board rule box, in yellow while a choice is needed (`overlay/new_task.rs` `rule_picker`) | the line under the Board rule button (`new-task-rule-note`), in the warning color while a choice is needed (`views/new_task.rs` `render_pickers`) | not exercised: no board rules on the test project |
| `rule_needed` | `*` after the Board rule label (`overlay/new_task.rs` `rule_picker`) | a `*` after the Board rule label (`views/new_task.rs` `render_pickers`) | not exercised: no board rules on the test project |
| `description` | the Description box's wrapped text, the placeholder while empty (`overlay/new_task.rs` `description_field`) | the Description box's text, the placeholder while empty (`views/new_task.rs` `render_description`) | ✓ |
| `write_up` | `( ● )` / `( ○ )` on the write-up card (`overlay/new_task.rs` `write_up`) | the Switch on the write-up card (`views/new_task.rs` `render_write_up`, `controls::switch`) | ✓ |
| `focus` | the lit box, label or button (`overlay/new_task.rs` `title_field`, `pickers`, `write_up`, `footer`) | the field with the keyboard, the focus ring on the rest once the keyboard is used (`views/new_task.rs` `sync_focus`, `ring`) | ✓ |
| `menu` | the open picker's rows dropped below its box, the keyboard's row lit (`overlay/new_task.rs` `render_menu`) | the open menu under its button, the keyboard's row selected (`views/new_task.rs` `render_pickers`) | ✓ |
| `can_create` | Create Task enabled or dimmed (`overlay/new_task.rs` `footer`) | Create Task enabled or disabled (`views/new_task.rs` `render_footer`) | ✓ |
| `creating` | "Creating…" on a disabled Create Task, Cancel disabled (`overlay/new_task.rs` `footer`) | "Creating…" with a spinner, Cancel disabled (`views/new_task.rs` `render_footer`) | not exercised: too brief to see |
| `error` | red, over the footer's rule (`overlay/new_task.rs` `lines`) | red, over the footer (`views/new_task.rs` `render`) | not exercised: no error |

### `NewTaskOption`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `label` | the picker row's text (`overlay/new_task.rs` `render_menu`) | the menu row's text (`views/new_task.rs` `menu_row`) | ✓ |
| `category` | a status row's glyph (`overlay/new_task.rs` `render_menu`) | a status row's glyph (`views/new_task.rs` `menu_row`) | ✓ |
| `selected` | the row's ✓ (`overlay/new_task.rs` `render_menu`) | the row's check mark (`views/new_task.rs` `menu_row`) | ✓ |

### `ErrorLogModel`
Neither client consumes `ErrorLogModel`. Both render `shelbi_state::read_errors_with_unread` rows (`(ErrorLogEntry, bool)`) through the shared `shelbi_app::overlay::error_log::Viewer`. Mapped to that datum:

| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `entries` | `viewer.rows`, newest first, "No errors logged." when empty (`overlay/error_log.rs` `build_lines` / `render`) | `viewer.rows`, same empty text, "Loading…" before the read lands (`views/overlay/error_log.rs` `render`) | ✓ |
| `unread` | not shown in the overlay; the sidebar's unread button count comes from `SidebarModel.unread_errors` instead (`shell/sidebar.rs`) | not shown in the overlay; sidebar count comes from `SidebarModel.unread_errors` (`views/sidebar.rs`) | not shown |

### `ErrorRow`
| Field | TUI | Desktop | Omarchy |
|---|---|---|---|
| `timestamp` | local `YYYY-MM-DD HH:MM` via `format_ts` (`overlay/error_log.rs` `build_lines`) | same via `format_ts` (`views/overlay/error_log.rs` `render`); also in Copy text (`Viewer::text`) | not exercised: no errors logged |
| `message` | message, word-wrapped under its column (`overlay/error_log.rs` `build_lines`) | message in a flex column (`views/overlay/error_log.rs` `render`); also in Copy text | not exercised: no errors logged |
| `source` | not shown: stored on the entry, never rendered | not shown: never rendered (nor in Copy text) | not shown |
| `unread` | bold `●` marker (`overlay/error_log.rs` `build_lines`) | bold `●` marker (`views/overlay/error_log.rs` `render`) | not exercised: no errors logged |
