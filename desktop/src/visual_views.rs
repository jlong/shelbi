//! `shelbi-desktop --visual-views <dir>` (feature `visual-check`): render the
//! Activity feed and the Machines view offscreen against a sandboxed Shelbi
//! home, so the views can be eyeballed (and their data path exercised end to
//! end) without a screen, a daemon, or the user's real state.
//!
//! It points `SHELBI_HOME` at a fresh short `/tmp` directory (unsetting the
//! hub and control socket variables so nothing reaches a live hub, and
//! cleaned up however the run ends: `visual_sandbox`), writes a
//! fixture project (a local machine with a dev slot and a review slot, and an
//! SSH machine whose host can't resolve), a few tasks, a workspace status and
//! an `events.log`, then opens each view through the real readers and saves
//! frames: `activity.png`, `activity-zen.png` (the Zen kind filter),
//! `activity-tasks.png`, `activity-workspaces.png`, `activity-system.png`
//! (each other kind alone; the Tasks feed has a title too long for a line),
//! `activity-picker.png` and `activity-workspace-picker.png` (each picker
//! open), `machines.png` once the unreachable remote's probe has landed,
//! and the issues board: `board.png`
//! (a card selected), `board-dropdown.png` and `board-workspace-dropdown.png`
//! (each filter open), `board-empty.png` (columns a filter emptied),
//! `board-drag.png` (a card dragged over another column, the drop target
//! lit), `board-detail.png` (a card's detail, its body formatted, and its
//! Estimate row; the board's in-progress cards carry estimate bars, one
//! overdue),
//! `board-detail-editing.png` (the Edit command's caret in the body),
//! `board-detail-format.png` (the format toolbar over a selection),
//! `board-detail-unsaved.png` (a save that failed);
//! then `settings.png`, Settings'
//! General page, its Appearance page with Display and both modes' galleries
//! (`settings-appearance.png`), its Keybindings and Terminal pages
//! (`settings-keybindings.png`, `settings-terminal.png`), Terminal with its
//! font picker open (`settings-font-picker.png`), General's Editor and
//! Diff tool pickers open (`settings-editor-menu.png`,
//! `settings-diff-tool-menu.png`), the other choices
//! selected with the size stepper at each end (`settings-size-min.png`,
//! `settings-size-max.png`, `settings-option-right.png`), Appearance's App
//! icon tiles with each icon picked (`settings-app-icon-command-grille.png`,
//! `settings-app-icon-retro.png`, `settings-app-icon-racing-s.png`,
//! `settings-app-icon-retro-racing-s.png`), About with each icon chosen
//! (`about-command-grille.png`, `about-retro.png`, `about-racing-s.png`,
//! `about-retro-racing-s.png`), the bootstrap
//! screens (`bootstrap-progress.png`, `bootstrap-failure.png`), the machine
//! screens (`machine-screen-<state>.png`, one per state: connecting,
//! reconnecting, unreachable, unreachable-busy, still-trying, sign-in,
//! needs-key, needs-approval, host-key, no-shelbi, not-native, changed, stopped, failed,
//! not-connected, project-gone) and the
//! notices where the window draws them, along the main area's foot and the
//! window's (`notice-bars.png` dark, `notice-bars-light.png`,
//! `notice-bars-glass.png` dark at 84% over a bright desktop), and the
//! built-in diff over a real worktree through the live deps, as a window opens
//! it: `diff-review.png` (the branch), `diff-workspace.png` (plus what isn't
//! committed), `diff-workspace-edited.png` (after an edit it noticed by itself),
//! and the machine switcher in the real tab bar, Dark then `-light`
//! (`switcher-rest`, `-open`, `-open-red`, `-dot-green`/`-yellow`/`-red`,
//! `-focused`, `-narrow`, and `switcher-none`: no remote, the bar as before),
//! and the tab bar with ⌘ up and held over the same tabs
//! (`tab-hotkeys-up.png`, `tab-hotkeys-held.png`, `-glass` at the clearest
//! window setting over a bright desktop, and `-squeezed` in a window too
//! narrow for the names): a selected, a hovered, a
//! long, a cut short and a very short name, one ending in an emoji, a
//! closing tab, a shell's and the New tab. `SHELBI_VISUAL_ONLY=tab-hotkeys`
//! renders these alone. It prints
//! one line per check and exits non-zero if any failed.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use gpui::{px, size, AnyWindowHandle, AppContext, Entity, VisualTestAppContext};
use shelbi_core::{Column, Issue};

use shelbi_app::diff::{DiffTarget, TargetKind};

use crate::views::activity::ActivityView;
use crate::views::diff_view::{DiffDeps, DiffView, FilePlace};
use crate::views::issues::IssuesView;
use crate::views::machines::MachinesView;
use crate::theme::style::{Type, Typography};

const PROJECT: &str = "demo";
/// A task title too long for one line of the feed (how a row wraps it).
/// `t1`'s body: the task template's sections, for the pane's formatted
/// body (headings, a link, code, a checklist, a code block).
const T1_BODY: &str = "## Description\n\nSigning in sends you back to **/login** in a loop. See [the report](https://example.com/bug) and `auth.rs`.\n\n## Acceptance criteria\n\n- [ ] Sign in lands on the board\n- [x] The redirect keeps its `next` param\n- [ ] A retry never loops\n\n## Implementation notes\n\n```rust\nfn redirect(next: &str) -> Url {}\n```\n";

const LONG_TITLE: &str = "Keep the terminal's scroll position anchored while a long-running agent streams output, and follow new output only when the view is already scrolled to the bottom";

pub fn run(out: PathBuf) -> ! {
    std::fs::create_dir_all(&out).expect("create the output directory");
    let sandbox = crate::visual_sandbox::Sandbox::create("shbvv");
    let home = sandbox.path().to_path_buf();
    write_fixtures(&home);

    let platform = gpui_platform::current_platform(false);
    let mut cx = VisualTestAppContext::with_asset_source(platform, Arc::new(crate::assets::Assets));
    cx.update(|cx| {
        crate::visual_theme::install_theme(cx);
        crate::assets::load_fonts(cx);
    });
    let mut failures = 0;
    let mut expect = |name: &str, ok: bool| {
        println!("{}  {name}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    };

    if std::env::var("SHELBI_VISUAL_ONLY").as_deref() == Ok("tab-icons") {
        let whole = tab_icon_frames(&mut cx, &out);
        drop(sandbox);
        std::process::exit(if whole { 0 } else { 1 })
    }
    if std::env::var("SHELBI_VISUAL_ONLY").as_deref() == Ok("tab-hotkeys") {
        tab_hotkey_frames(&mut cx, &out, &mut expect);
        drop(sandbox);
        std::process::exit(if failures == 0 { 0 } else { 1 })
    }

    // ---- Activity ----
    let (activity, window) = open(&mut cx, |cx| cx.new(|cx| ActivityView::new(&shelbi_orchestrator::source::local_handle(PROJECT), cx)));
    let loaded = wait(&mut cx, window, Duration::from_secs(10), |cx| {
        activity.update(cx, |v, cx| v.poll(cx));
        activity.read_with(cx, |v, _| v.state().feed().rows().count() >= 6)
    });
    expect("activity: the fixture events load into rows", loaded);
    let verbs: Vec<String> =
        activity.read_with(&cx, |v, _| v.state().feed().rows().map(|r| r.verb.clone()).collect());
    println!("      rows: {verbs:?}");
    expect(
        "activity: newest first, ssh failures folded, heartbeat hidden",
        verbs.first().map(String::as_str) == Some("merged")
            && verbs.iter().filter(|v| *v == "unreachable").count() == 1,
    );
    save(&mut cx, window, &out, "activity.png");
    activity.update(&mut cx, |v, cx| {
        v.state_mut()
            .toggle_kind(shelbi_app::activity::ActivityKind::Zen, Utc::now());
        cx.notify();
    });
    let zen: usize = activity.read_with(&cx, |v, _| v.state().feed().rows().count());
    expect("activity: the Zen filter keeps the zen rows only", zen == 2);
    // Let the selected chip's slide finish.
    wait(&mut cx, window, Duration::from_millis(300), |_| false);
    save(&mut cx, window, &out, "activity-zen.png");
    // Every other kind picked alone, for its selected segment.
    for (kind, name) in [
        (shelbi_app::activity::ActivityKind::Tasks, "activity-tasks.png"),
        (shelbi_app::activity::ActivityKind::Workspaces, "activity-workspaces.png"),
        (shelbi_app::activity::ActivityKind::System, "activity-system.png"),
    ] {
        activity.update(&mut cx, |v, cx| {
            v.state_mut().clear_kinds(Utc::now());
            v.state_mut().toggle_kind(kind, Utc::now());
            cx.notify();
        });
        wait(&mut cx, window, Duration::from_millis(300), |_| false);
        if kind == shelbi_app::activity::ActivityKind::Tasks {
            let long = activity.read_with(&cx, |v, _| {
                v.state().feed().rows().any(|r| r.title == LONG_TITLE)
            });
            expect("activity: the long title's row is in the Tasks feed", long);
        }
        save(&mut cx, window, &out, name);
    }
    for (picker, name) in [
        (crate::views::activity_state::Picker::Project, "activity-picker.png"),
        (crate::views::activity_state::Picker::Workspace, "activity-workspace-picker.png"),
    ] {
        activity.update(&mut cx, |v, cx| {
            v.state_mut().clear_kinds(Utc::now());
            v.state_mut().picker = None;
            v.state_mut().toggle_picker(picker);
            cx.notify();
        });
        // Let the menu's slide-and-fade finish.
        wait(&mut cx, window, Duration::from_millis(300), |_| false);
        save(&mut cx, window, &out, name);
    }

    // ---- Machines ----
    let (machines, window) = open(&mut cx, |cx| cx.new(|cx| MachinesView::new(&shelbi_orchestrator::source::local_handle(PROJECT), cx)));
    let loaded = wait(&mut cx, window, Duration::from_secs(10), |cx| {
        machines.update(cx, |v, cx| v.poll(cx));
        machines.read_with(cx, |v, _| v.state().model().workspace_count() == 3)
    });
    expect("machines: every workspace under its machine", loaded);
    if let Some(e) = machines.read_with(&cx, |v, _| v.state().error().map(str::to_string)) {
        println!("      read error: {e}");
    }
    let probed = wait(&mut cx, window, Duration::from_secs(30), |cx| {
        machines.update(cx, |v, cx| v.poll(cx));
        machines.read_with(cx, |v, _| {
            matches!(
                v.state().model().machines.get(1).map(|m| &m.reachability),
                Some(shelbi_core::Reachability::Unreachable { .. })
            )
        })
    });
    expect("machines: the unresolvable remote reads unreachable", probed);
    let cell = machines.read_with(&cx, |v, _| {
        v.state().model().machines[0].workspaces[0].assignment.cell()
    });
    expect("machines: the workspace-list state cell", cell == "in_progress: t1");
    save(&mut cx, window, &out, "machines.png");

    // ---- Issues board ----
    let (board, window) = open(&mut cx, |cx| cx.new(|cx| IssuesView::new(&shelbi_orchestrator::source::local_handle(PROJECT), cx)));
    let loaded = wait(&mut cx, window, Duration::from_secs(10), |cx| {
        board.update(cx, |v, cx| v.poll(cx));
        board.update(cx, |v, _| {
            v.state_mut().model().columns.iter().map(|c| c.cards.len()).sum::<usize>() >= 5
        })
    });
    expect("board: the fixture tasks load into columns", loaded);
    board.update(&mut cx, |v, cx| {
        v.state_mut().select(1, 0);
        cx.notify();
    });
    save(&mut cx, window, &out, "board.png");
    board.update(&mut cx, |v, cx| {
        v.state_mut().open_workflow_dropdown();
        cx.notify();
    });
    wait(&mut cx, window, Duration::from_millis(300), |_| false);
    save(&mut cx, window, &out, "board-dropdown.png");
    board.update(&mut cx, |v, cx| {
        v.state_mut().close_overlay();
        v.state_mut().open_workspace_dropdown();
        cx.notify();
    });
    wait(&mut cx, window, Duration::from_millis(300), |_| false);
    save(&mut cx, window, &out, "board-workspace-dropdown.png");
    // States the Figma frame doesn't draw: a column emptied by a filter, and
    // a card dragged over another column (the drop target lit).
    board.update(&mut cx, |v, cx| {
        v.state_mut().close_overlay();
        let _ = v
            .state_mut()
            .set_workspace_filter(Some(shelbi_app::board::WorkspaceFilter::Workspace("alpha".into())));
        cx.notify();
    });
    save(&mut cx, window, &out, "board-empty.png");
    board.update(&mut cx, |v, cx| {
        let _ = v.state_mut().set_workspace_filter(None);
        cx.notify();
    });
    draw(&mut cx, window);
    let (none, left) = (gpui::Modifiers::default(), gpui::MouseButton::Left);
    // The first backlog card, then over the In progress column.
    cx.simulate_mouse_down(window, gpui::point(px(148.0), px(140.0)), left, none);
    cx.simulate_mouse_move(window, gpui::point(px(160.0), px(150.0)), left, none);
    cx.simulate_mouse_move(window, gpui::point(px(716.0), px(300.0)), left, none);
    save(&mut cx, window, &out, "board-drag.png");
    // Let go over the toolbar, no drop target, so nothing moves.
    cx.simulate_mouse_move(window, gpui::point(px(500.0), px(20.0)), left, none);
    cx.simulate_mouse_up(window, gpui::point(px(500.0), px(20.0)), left, none);
    draw(&mut cx, window);
    board.update(&mut cx, |v, cx| {
        v.state_mut().open_detail("t1");
        cx.notify();
    });
    // Let the pane's slide in finish.
    wait(&mut cx, window, Duration::from_millis(500), |_| false);
    save(&mut cx, window, &out, "board-detail.png");
    // The Edit command: the caret at the end of the body (nothing typed, so
    // nothing is saved).
    window
        .update(&mut cx, |_, w, cx| {
            board.update(cx, |v, cx| {
                v.run_issue_command(&shelbi_app::CommandKind::EditIssue { id: "t1".into() }, w, cx)
            })
        })
        .unwrap();
    save(&mut cx, window, &out, "board-detail-editing.png");
    // A selection in the body: the format toolbar over it.
    board.update(&mut cx, |v, cx| {
        if let Some(e) = &v.pane_editors {
            e.body.update(cx, |b, cx| {
                let at = b.text().find("loop").unwrap_or(0);
                b.model.select(at, at + 4);
                cx.notify();
            });
        }
    });
    save(&mut cx, window, &out, "board-detail-format.png");
    // A save that failed: the draft stays on screen, with why and Retry. The
    // job is answered here, never sent.
    board.update(&mut cx, |v, cx| {
        let state = v.state_mut();
        let typed = Instant::now() - Duration::from_secs(5);
        let text = "Repro: sign in, get bounced back to /login.\n";
        state.edit_text("t1", shelbi_app::issue_edit::Field::Body, text, typed);
        for intent in state.poll_saves(Instant::now()) {
            if let crate::views::board_state::Intent::Save(job) = intent {
                let failed = Err(shelbi_app::ExecError::Backend("the hub is unreachable".into()));
                crate::views::board_state::BoardState::record_save(&state.edits(), &job, failed);
            }
        }
        // The tick puts the draft's text in the editor.
        v.poll(cx);
    });
    save(&mut cx, window, &out, "board-detail-unsaved.png");

    // ---- Settings, the bootstrap screens and the notice bars ----
    let window = open_with_window(&mut cx, |window, cx| {
        cx.new(|cx| crate::views::settings::SettingsView::new(&shelbi_orchestrator::source::local_handle(PROJECT), window, cx))
    });
    save(&mut cx, window, &out, "settings.png");
    let settings = window
        .update(&mut cx, |root, _, _| root.downcast::<crate::views::settings::SettingsView>())
        .expect("the settings window")
        .expect("the settings view");
    use crate::views::settings_nav::SettingsPage;
    settings.update(&mut cx, |v, cx| v.show_page(SettingsPage::Keybindings, cx));
    save(&mut cx, window, &out, "settings-keybindings.png");
    settings.update(&mut cx, |v, cx| v.show_page(SettingsPage::Terminal, cx));
    save(&mut cx, window, &out, "settings-terminal.png");
    // The font picker open, once the installed families are read.
    window
        .update(&mut cx, |_, window, cx| {
            settings.update(cx, |v, cx| v.offscreen_open_font_picker(window, cx))
        })
        .expect("open the font picker");
    let listed = wait(&mut cx, window, Duration::from_secs(10), |cx| {
        settings.read_with(cx, |v, cx| v.offscreen_font_picker_ready(cx))
    });
    expect("settings: the font picker lists the installed fonts", listed);
    save(&mut cx, window, &out, "settings-font-picker.png");
    // General's Editor picker open, once the installed tools are found.
    use shelbi_app::settings::general::ToolSetting;
    let ready = wait(&mut cx, window, Duration::from_secs(20), |cx| {
        settings.read_with(cx, |v, _| v.offscreen_loaded())
    });
    expect("settings: the config is read", ready);
    for (name, setting) in [("settings-editor-menu.png", ToolSetting::Editor), ("settings-diff-tool-menu.png", ToolSetting::DiffTool)] {
        window
            .update(&mut cx, |_, window, cx| {
                settings.update(cx, |v, cx| v.offscreen_open_tool_menu(setting, window, cx))
            })
            .expect("open the tool picker");
        let listed = wait(&mut cx, window, Duration::from_secs(20), |cx| {
            settings.read_with(cx, |v, cx| v.offscreen_tool_menu_ready(setting, cx))
        });
        expect("settings: the tool picker lists the installed tools", listed);
        // The apps' icons are read after the list.
        let _ = wait(&mut cx, window, Duration::from_secs(2), |_| false);
        save(&mut cx, window, &out, name);
        settings.update(&mut cx, |v, cx| v.tool_select(setting).update(cx, |s, cx| s.close(cx)));
    }
    // The states the Figma frame doesn't draw: every other choice selected,
    // and the size stepper at each end of its range (that end's button dim).
    {
        use shelbi_state::{OptionAsMeta, ThemePreference};
        let states = [
            ("settings-size-min.png", ThemePreference::Dark, OptionAsMeta::Both, 8),
            ("settings-size-max.png", ThemePreference::Light, OptionAsMeta::Left, 32),
            ("settings-option-right.png", ThemePreference::Auto, OptionAsMeta::Right, 14),
        ];
        for (name, theme, option, size) in states {
            let window = open_with_window(&mut cx, |window, cx| {
                cx.new(|cx| crate::views::settings::SettingsView::new(&shelbi_orchestrator::source::local_handle(PROJECT), window, cx))
            });
            let settings = window
                .update(&mut cx, |root, _, _| root.downcast::<crate::views::settings::SettingsView>())
                .expect("the settings window")
                .expect("the settings view");
            // Once config.yaml is read (it would put the saved values back).
            wait(&mut cx, window, Duration::from_secs(5), |cx| {
                settings.read_with(cx, |v, _| v.offscreen_loaded())
            });
            window
                .update(&mut cx, |_, window, cx| {
                    settings.update(cx, |v, cx| {
                        v.show_page(SettingsPage::Terminal, cx);
                        v.offscreen_show(theme, option, size, window, cx)
                    })
                })
                .expect("show the state");
            // The selection chips slide to their choices.
            wait(&mut cx, window, Duration::from_millis(400), |_| false);
            save(&mut cx, window, &out, name);
        }
    }
    // Appearance: Display's sliders, the mode switcher and both modes'
    // galleries, each thumbnail with its sidebar down its left edge (a
    // window tall enough for all three sections).
    {
        let window: AnyWindowHandle = cx
            .open_offscreen_window(size(px(1100.0), px(1950.0)), |window, cx| {
                cx.new(|cx| crate::views::settings::SettingsView::new(&shelbi_orchestrator::source::local_handle(PROJECT), window, cx))
            })
            .expect("open the offscreen window")
            .into();
        let settings = window
            .update(&mut cx, |root, _, _| root.downcast::<crate::views::settings::SettingsView>())
            .expect("the settings window")
            .expect("the settings view");
        wait(&mut cx, window, Duration::from_secs(5), |cx| {
            settings.read_with(cx, |v, _| v.offscreen_loaded())
        });
        settings.update(&mut cx, |v, cx| v.show_page(SettingsPage::Appearance, cx));
        cx.update(crate::visual_theme::install_theme);
        wait(&mut cx, window, Duration::from_millis(400), |_| false);
        save(&mut cx, window, &out, "settings-appearance.png");
    }
    // The Appearance page at its end, showing the App icon tiles, each
    // icon picked in turn.
    for (name, icon) in [
        ("settings-app-icon-command-grille.png", shelbi_state::AppIcon::CommandGrille),
        ("settings-app-icon-retro.png", shelbi_state::AppIcon::Retro),
        ("settings-app-icon-racing-s.png", shelbi_state::AppIcon::RacingS),
        ("settings-app-icon-retro-racing-s.png", shelbi_state::AppIcon::RetroRacingS),
    ] {
        let window: AnyWindowHandle = cx
            .open_offscreen_window(size(px(1100.0), px(1000.0)), |window, cx| {
                cx.new(|cx| crate::views::settings::SettingsView::new(&shelbi_orchestrator::source::local_handle(PROJECT), window, cx))
            })
            .expect("open the offscreen window")
            .into();
        let settings = window
            .update(&mut cx, |root, _, _| root.downcast::<crate::views::settings::SettingsView>())
            .expect("the settings window")
            .expect("the settings view");
        wait(&mut cx, window, Duration::from_secs(5), |cx| {
            settings.read_with(cx, |v, _| v.offscreen_loaded())
        });
        settings.update(&mut cx, |v, cx| {
            v.show_page(SettingsPage::Appearance, cx);
            v.offscreen_show_app_icon(icon, cx);
        });
        // Laid out once, the page scrolls to its end (the tiles).
        wait(&mut cx, window, Duration::from_millis(100), |_| false);
        settings.update(&mut cx, |v, cx| v.offscreen_scroll_to_end(cx));
        // Reading config.yaml put its look on; paint the run's own theme,
        // contrast and opacity (`SHELBI_VISUAL_*`) instead.
        cx.update(crate::visual_theme::install_theme);
        wait(&mut cx, window, Duration::from_millis(300), |_| false);
        save(&mut cx, window, &out, name);
    }
    // About with each icon chosen.
    for (name, icon) in [
        ("about-command-grille.png", shelbi_state::AppIcon::CommandGrille),
        ("about-retro.png", shelbi_state::AppIcon::Retro),
        ("about-racing-s.png", shelbi_state::AppIcon::RacingS),
        ("about-retro-racing-s.png", shelbi_state::AppIcon::RetroRacingS),
    ] {
        cx.update(|cx| crate::app_icon::set(icon, cx));
        let (w, h) = crate::views::about::SIZE;
        let window: AnyWindowHandle = cx
            .open_offscreen_window(size(px(w), px(h)), |window, cx| {
                cx.new(|cx| crate::views::about::AboutView::new(window, cx))
            })
            .expect("open the offscreen window")
            .into();
        cx.update(crate::visual_theme::install_theme);
        save(&mut cx, window, &out, name);
    }
    let (_, window) = open(&mut cx, |cx| {
        cx.new(|_| Screen(Box::new(|theme, _| {
            crate::views::bootstrap::render_progress(
                &crate::platform::bootstrap::BootstrapState::FindingCli,
                theme,
            )
        })))
    });
    save(&mut cx, window, &out, "bootstrap-progress.png");
    let (_, window) = open(&mut cx, |cx| {
        cx.new(|_| Screen(Box::new(|theme, _| {
            use crate::platform::bootstrap::Failure;
            use crate::platform::discovery::CliNotFound;
            let failure = Failure::CliNotFound(CliNotFound {
                searched: vec![
                    PathBuf::from("/opt/homebrew/bin/shelbi"),
                    PathBuf::from("/usr/local/bin/shelbi"),
                    PathBuf::from("~/.cargo/bin/shelbi"),
                ],
                setting: None,
                config_error: None,
            });
            crate::views::bootstrap::render_failure(
                &crate::views::bootstrap::failure_screen(&failure),
                theme,
                |_, _, _| {},
            )
        })))
    });
    save(&mut cx, window, &out, "bootstrap-failure.png");
    // The machine screens (`ms-machine-screens`, plan section 3.1): one per
    // state a window on a remote machine can be in, built from the state as
    // the window builds it.
    {
        use crate::views::bootstrap::{render_machine_screen, MachineFacts, MachineScreen};
        use shelbi_app::launch::machines::{MachineError, MachineStatus};
        use shelbi_app::launch::remote::RemoteError;
        use std::time::Duration;
        let host = "devbox";
        let unreachable = RemoteError::Unreachable {
            host: host.into(),
            reason: "ssh: Could not resolve hostname devbox: nodename nor servname provided, or not known".into(),
        };
        let refused = RemoteError::AuthFailed {
            host: host.into(),
            reason: "Permission denied (publickey,password)".into(),
            asked: true,
        };
        let no_key = RemoteError::AuthFailed {
            host: host.into(),
            reason: "Permission denied (publickey)".into(),
            asked: false,
        };
        let listing = shelbi_app::launch::RemoteListing {
            protocol: shelbi_app::launch::ssh::REMOTE_PROTOCOL,
            version: "0.12.1".into(),
            user: "jlong".into(),
            daemon_running: true,
            projects: vec![
                shelbi_app::launch::ssh::RemoteProject {
                    name: "shelbi".into(),
                    label: Some("Shelbi".into()),
                    path: "~/Workspaces/shelbi".into(),
                    open: true,
                },
                shelbi_app::launch::ssh::RemoteProject {
                    name: "api".into(),
                    label: None,
                    path: "~/Workspaces/api".into(),
                    open: false,
                },
            ],
            tab_order: None,
            selected_tab: None,
            shells: Vec::new(),
            open_tabs: None,
            open_selected: None,
            native: Some(shelbi_app::launch::NativeCapability::current()),
            features: None,
            binary: None,
        };
        let err = |e: MachineError| MachineStatus::Error(e);
        let now = chrono::Utc::now();
        let gone = shelbi_state::tailnet::Offline {
            last_seen: Some(now - chrono::TimeDelta::hours(2)),
            expired: false,
        };
        let online = shelbi_state::tailnet::Unreachable {
            failure: shelbi_state::tailnet::Failure {
                part: shelbi_state::tailnet::FailedPart::Ssh,
                line: Some("Connection refused".into()),
                approval: None,
            },
            online: true,
            renamed_to: None,
        };
        let silent = RemoteError::Unreachable { host: host.into(), reason: "the relay didn't start".into() };
        let approve = crate::links::staged_approval("https://login.tailscale.com/a/1a2b3c4d5e6f");
        let states: Vec<(&str, MachineStatus, Option<RemoteError>, bool)> = vec![
            ("connecting", MachineStatus::Connecting, None, false),
            ("reconnecting", MachineStatus::Reconnecting, None, false),
            ("unreachable", err(MachineError::Unreachable { retrying: false }), Some(unreachable.clone()), false),
            ("unreachable-busy", err(MachineError::Unreachable { retrying: false }), Some(unreachable.clone()), true),
            ("still-trying", err(MachineError::Unreachable { retrying: true }), Some(unreachable.clone()), false),
            // `tn-switcher`: what Tailscale adds.
            ("offline", err(MachineError::Offline(gone)), Some(unreachable.clone()), false),
            ("offline-busy", err(MachineError::Offline(gone)), Some(unreachable.clone()), true),
            ("online-refused", err(MachineError::Unreachable { retrying: false }), Some(unreachable.clone()), false),
            ("online-still-trying", err(MachineError::Unreachable { retrying: true }), Some(unreachable.clone()), false),
            // `tn-ping`: what was found out after the error.
            ("online-pinged", err(MachineError::Unreachable { retrying: false }), Some(unreachable), false),
            ("settled", err(MachineError::Unreachable { retrying: false }), Some(silent), false),
            ("sign-in", err(MachineError::SignIn { asked: true }), Some(refused), false),
            ("needs-key", err(MachineError::SignIn { asked: false }), Some(no_key), false),
            (
                "needs-approval",
                err(MachineError::NeedsApproval { link: approve.clone() }),
                Some(RemoteError::NeedsApproval { host: host.into(), link: approve }),
                false,
            ),
            ("host-key", err(MachineError::HostKey), Some(RemoteError::HostKey { host: host.into() }), false),
            ("no-shelbi", err(MachineError::NoShelbi), Some(RemoteError::NoShelbi { host: host.into() }), false),
            ("not-native", err(MachineError::NotNative { notice: String::new() }), None, false),
            (
                "changed",
                err(MachineError::Changed {
                    notice: shelbi_app::remote_window::changed_notice(
                        host,
                        "0.13.1",
                        "0.13.0",
                        shelbi_app::launch::window::Update::There,
                    ),
                }),
                None,
                false,
            ),
            ("stopped", err(MachineError::DaemonStopped), Some(RemoteError::DaemonStopped { host: host.into() }), false),
            ("failed", err(MachineError::Failed("Shelbi couldn't read devbox's listing.".into())), None, false),
            ("not-connected", MachineStatus::Recent, None, false),
            // `ms-machine-scope`: the selected tab's project left its host.
            ("project-gone", MachineStatus::Connected, None, false),
        ];
        for (name, status, cause, busy) in states {
            let line = "Shelbi disconnected from devbox. Try again to connect.";
            let screen = MachineScreen::of(&MachineFacts {
                host,
                status: Some(&status),
                cause: cause.as_ref(),
                project: Some("shelbi"),
                can_connect: true,
                busy,
                connecting_for: Some(Duration::from_secs(7)),
                down_for: Some(Duration::from_secs(130)),
                listing: Some(&listing),
                line: (name == "not-connected").then_some(line),
                gone: (name == "project-gone").then_some("api"),
                tailnet: name.starts_with("online-").then(|| online.clone()),
                diagnosis: match name {
                    "online-pinged" => Some(
                        "Tailscale reaches devbox directly (6 ms), but nothing accepted SSH there. \
                         Check that its SSH server is running.",
                    ),
                    "settled" => Some("SSH to devbox works, but Shelbi's connection to it didn't start."),
                    _ => None,
                },
                now,
                setup: None,
            });
            let (_, window) = open(&mut cx, |cx| {
                cx.new(|_| Screen(Box::new(move |theme, _| render_machine_screen(&screen, theme, |_, _, _| {}))))
            });
            save(&mut cx, window, &out, &format!("machine-screen-{name}.png"));
        }
        // `tn-setup-ui`: an older copy Shelbi manages there, and the
        // checklist of an install or update as it goes and as it ends.
        use shelbi_app::launch::setup::{DaemonRefresh, Installed, SetupFailure, SetupFlow, SetupKind, SetupStep};
        let v = || env!("CARGO_PKG_VERSION").to_string();
        let update = || SetupKind::Update { from: "0.12.1".into() };
        let going = |kind: SetupKind| {
            let mut flow = SetupFlow::new(host, kind);
            for step in [SetupStep::Connected, SetupStep::Platform("Linux x86_64".into()), SetupStep::Installing(v())] {
                flow.step(step);
            }
            flow
        };
        let ended = |kind, result| {
            let mut flow = going(kind);
            flow.finished(result);
            flow
        };
        let waits = |running: &[&str]| {
            let running = running.iter().map(|r| r.to_string()).collect();
            Ok(Installed { version: v(), daemon: Ok(DaemonRefresh::Stale { running }) })
        };
        let dropped = || Err(SetupFailure { message: "The connection dropped. Try again, it’s safe to repeat.".into() });
        let mut managed = listing.clone();
        managed.binary = Some("~/.shelbi/bin/shelbi".into());
        let no_shelbi = err(MachineError::NoShelbi);
        let older = err(MachineError::NotNative { notice: String::new() });
        for (name, status, setup) in [
            ("update-offered", &older, None),
            ("installing", &no_shelbi, Some(going(SetupKind::Install))),
            ("install-failed", &no_shelbi, Some(ended(SetupKind::Install, dropped()))),
            ("update-restart-busy", &older, Some(ended(update(), waits(&["fix-login (delta)"])))),
            ("update-restart-idle", &older, Some(ended(update(), waits(&[])))),
        ] {
            let screen = MachineScreen::of(&MachineFacts {
                host,
                status: Some(status),
                project: Some("shelbi"),
                can_connect: true,
                listing: (status == &older).then_some(&managed),
                setup,
                ..MachineFacts::default()
            });
            let (_, window) = open(&mut cx, |cx| {
                cx.new(|_| Screen(Box::new(move |theme, _| render_machine_screen(&screen, theme, |_, _, _| {}))))
            });
            save(&mut cx, window, &out, &format!("machine-screen-{name}.png"));
        }
    }
    // ---- The built-in diff, on real git, through the deps a window uses ----
    let worktree = write_diff_worktree(&home);
    let handle = shelbi_orchestrator::source::local_handle(PROJECT);
    let deps = DiffDeps::live(&handle);
    let target = |kind| DiffTarget {
        project: PROJECT.to_string(),
        workspace: "alpha".to_string(),
        kind,
        task: Some("diff-check".to_string()),
    };
    let place = FilePlace::Local(worktree.to_string_lossy().into_owned());
    let (diff, window) = open(&mut cx, |cx| {
        cx.new(|cx| DiffView::new(target(TargetKind::Review), place.clone(), &deps, cx))
    });
    let read = wait(&mut cx, window, Duration::from_secs(10), |cx| {
        diff.read_with(cx, |d, _| !d.state().loading())
    });
    let paths = |cx: &mut VisualTestAppContext, diff: &Entity<DiffView>| -> Vec<String> {
        diff.read_with(cx, |d, _| d.state().changeset().files.iter().map(|f| f.path.clone()).collect())
    };
    expect("diff: a worker's wake reaches the view", read);
    expect("diff: a review shows the branch as it would merge", paths(&mut cx, &diff) == ["src/app.rs", "src/new.rs"]);
    save(&mut cx, window, &out, "diff-review.png");

    let (live, window) = open(&mut cx, |cx| {
        cx.new(|cx| DiffView::new(target(TargetKind::Workspace), place.clone(), &deps, cx))
    });
    wait(&mut cx, window, Duration::from_secs(10), |cx| live.read_with(cx, |d, _| !d.state().loading()));
    expect(
        "diff: a workspace adds what isn't committed",
        paths(&mut cx, &live) == ["src/app.rs", "src/new.rs", "src/untracked.rs"],
    );
    save(&mut cx, window, &out, "diff-workspace.png");
    std::fs::write(worktree.join("src/later.rs"), "fn later() {}\n").unwrap();
    let noticed = wait(&mut cx, window, Duration::from_secs(10), |cx| {
        live.read_with(cx, |d, _| d.state().changeset().file_index("src/later.rs").is_some())
    });
    expect("diff: a workspace refreshes as the agent edits", noticed);
    save(&mut cx, window, &out, "diff-workspace-edited.png");
    live.update(&mut cx, |d, _| d.set_visible(false));
    drop(live);
    drop(diff);
    // ---- The task's pull request in the diff ----
    let pr_deps = DiffDeps::canned_with(
        crate::views::diff_view::canned::SAMPLE_PATCH,
        Some(Ok(crate::views::diff_view::canned::sample_pr())),
        Default::default(),
        Default::default(),
    );
    let (pr_view, window) = open(&mut cx, |cx| {
        cx.new(|cx| DiffView::new(target(TargetKind::Review), place.clone(), &pr_deps, cx))
    });
    let read = wait(&mut cx, window, Duration::from_secs(10), |cx| {
        pr_view.update(cx, |d, cx| d.poll_now(cx));
        pr_view.read_with(cx, |d, _| d.state().pr().details.is_some() && !d.state().loading())
    });
    expect("diff: the pull request's block and threads arrive", read);
    save(&mut cx, window, &out, "diff-pr.png");
    let press = |cx: &mut VisualTestAppContext, spec: &str| {
        let chord = shelbi_state::keymap::KeyChord::parse(spec).expect("a key");
        pr_view.update(cx, |d, cx| d.key(chord, cx));
    };
    press(&mut cx, "i");
    save(&mut cx, window, &out, "diff-pr-info.png");
    press(&mut cx, "esc");
    press(&mut cx, "shift-r");
    press(&mut cx, "tab");
    save(&mut cx, window, &out, "diff-pr-review.png");
    press(&mut cx, "esc");
    press(&mut cx, "esc");
    drop(pr_view);

    // The notices where the window draws them, in each theme and on the
    // glass (dark at 84% over a bright desktop, where a tint alone let the
    // desktop through): the tabs on top, the main area's notices along its
    // foot, the relaunch and remote bars along the window's.
    for (name, preference, opacity) in [
        ("notice-bars.png", shelbi_app::theme::ThemePreference::Dark, 1.0),
        ("notice-bars-light.png", shelbi_app::theme::ThemePreference::Light, 1.0),
        ("notice-bars-glass.png", shelbi_app::theme::ThemePreference::Dark, 0.84),
    ] {
        let theme = crate::theme::Theme::resolve_with(preference, 0, gpui::WindowAppearance::Dark).with_opacity(opacity);
        let (_, window) = open(&mut cx, |cx| cx.new(|_| Screen(Box::new(move |_, _| notice_layout(&theme)))));
        save(&mut cx, window, &out, name);
    }

    // The machine switcher (`ms-switcher-ui`) in the real tab bar, in each
    // theme: at rest on This Mac, the menu open (2952:33504, and devbox red
    // as in 2952:26308), each dot the button shows on a remote, and the
    // narrow window's dot-only button.
    for (preference, suffix) in [
        (shelbi_app::theme::ThemePreference::Dark, ""),
        (shelbi_app::theme::ThemePreference::Light, "-light"),
    ] {
        use shelbi_app::launch::machines::Dot;
        let appearance = match preference {
            shelbi_app::theme::ThemePreference::Light => gpui::WindowAppearance::Light,
            _ => gpui::WindowAppearance::Dark,
        };
        let theme = crate::theme::Theme::resolve_with(preference, 0, appearance);
        let scenes = [
            ("switcher-rest", SwitcherScene::at_rest()),
            ("switcher-open", SwitcherScene::open(Dot::Green)),
            ("switcher-open-red", SwitcherScene::open(Dot::Red)),
            ("switcher-dot-green", SwitcherScene::on_devbox(Dot::Green)),
            ("switcher-dot-yellow", SwitcherScene::on_devbox(Dot::Yellow)),
            ("switcher-dot-red", SwitcherScene::on_devbox(Dot::Red)),
            ("switcher-focused", SwitcherScene { focused: true, ..SwitcherScene::at_rest() }),
            ("switcher-narrow", SwitcherScene { narrow: true, ..SwitcherScene::on_devbox(Dot::Green) }),
            ("switcher-none", SwitcherScene { none: true, ..SwitcherScene::at_rest() }),
        ];
        for (name, scene) in scenes {
            let (_, window) = open(&mut cx, |cx| {
                cx.new(|cx| SwitcherView {
                    scene,
                    theme,
                    focus: cx.focus_handle(),
                    switcher: crate::views::machine_switcher::MachineSwitcher::new(),
                    tab_menu_anchor: Default::default(),
                    slide: Default::default(),
                    layout: Default::default(),
                    track: Default::default(),
                })
            });
            draw(&mut cx, window);
            save(&mut cx, window, &out, &format!("{name}{suffix}.png"));
        }
    }

    tab_hotkey_frames(&mut cx, &out, &mut expect);

    drop(sandbox);
    println!("\n{failures} check(s) failed; frames saved under {}", out.display());
    std::process::exit(if failures == 0 { 0 } else { 1 })
}

/// A window drawn with every notice up (`notice-bars*.png`): a stand-in
/// tab row, sidebar and screen, laid out as the window lays them, around
/// the real bars.
fn notice_layout(theme: &crate::theme::Theme) -> gpui::AnyElement {
    use crate::theme::card::{self, Rounded};
    use crate::theme::style;
    use crate::views::sidebar::{BESIDE_TRAFFIC_LIGHTS, TITLEBAR_H};
    use gpui::{div, IntoElement, ParentElement, Styled};
    let update = crate::platform::update::UpdateNotice {
        current: "0.9.0".into(),
        latest: "0.9.2".into(),
    };
    let relaunch = crate::platform::control::RelaunchNotice {
        kind: crate::platform::control::RelaunchKind::Updated,
        app_version: "0.9.0".into(),
        daemon_version: Some("0.9.2".into()),
        reason: "The daemon was upgraded.".into(),
    };
    let solid = theme.opaque();
    let notice = |text: &'static str, hue: crate::theme::Hue| {
        style::notice_band(solid.hue(hue).1, theme).child(div().min_w_0().child(text))
    };
    let tabs = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap_6()
        .h(px(TITLEBAR_H))
        .pl(px(BESIDE_TRAFFIC_LIGHTS))
        .text_color(theme.text_loud)
        .children(["Shelbi", "ChartMe", "website", "Crown & Keep", "+"].map(|t| div().child(t)));
    let main = div()
        .flex()
        .flex_col()
        .relative()
        .flex_1()
        .min_w_0()
        .child(card::here())
        .child(div().flex_1().min_h_0().p_4().text_color(theme.foreground).child("The board"))
        .child(notice("The session for alpha-1 was lost.", crate::theme::Hue::Red))
        .child(crate::views::update::render_update_bar(&update, card::BandShape::Plain, theme, |_, _| {}))
        .child(notice("Loading the board…", crate::theme::Hue::Neutral))
        .child(
            notice("Couldn't save the workflow: the file changed on disk.", crate::theme::Hue::Yellow)
                .child(style::band_icon_button("dismiss-banner", crate::assets::icons::X_MARK, theme)),
        )
        .child(
            notice("Approving T-9 failed: the branch has conflicts.", crate::theme::Hue::Yellow).card_foot().child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .child(style::band_button(style::xsmall_button("reopen-review", "Reopen", theme), theme))
                    .child(style::band_icon_button("dismiss-decision", crate::assets::icons::X_MARK, theme)),
            ),
        );
    let body = div()
        .flex()
        .flex_row()
        .flex_1()
        .min_h_0()
        .pt(px(card::TOP))
        .px(px(card::EDGE))
        .pb(px(card::EDGE))
        .gap(px(card::GAP))
        .child(
            div()
                .w(px(220.0))
                .flex_none()
                .p_4()
                .text_color(theme.foreground)
                .child("Sidebar"),
        )
        .child(main);
    // A bright desktop behind a translucent window.
    let desktop = if theme.translucent() { gpui::rgb(0xd8c9a3).into() } else { theme.canvas };
    div()
        .size_full()
        .flex()
        .flex_col()
        .bg(desktop)
        .relative()
        .child(card::backdrop(theme))
        .child(tabs)
        .child(body)
        .child(card::corners(theme))
        .child(crate::views::bootstrap::render_relaunch_bar(&relaunch, theme, |_, _| {}))
        .into_any_element()
}

fn open<V: gpui::Render + 'static>(
    cx: &mut VisualTestAppContext,
    build: impl FnOnce(&mut gpui::App) -> Entity<V>,
) -> (Entity<V>, AnyWindowHandle) {
    open_sized(cx, size(px(1100.0), px(640.0)), build)
}

/// [`open`] in a window of `size`.
fn open_sized<V: gpui::Render + 'static>(
    cx: &mut VisualTestAppContext,
    size: gpui::Size<gpui::Pixels>,
    build: impl FnOnce(&mut gpui::App) -> Entity<V>,
) -> (Entity<V>, AnyWindowHandle) {
    let mut entity = None;
    let handle = cx
        .open_offscreen_window(size, |_, cx| {
            let view = build(cx);
            entity = Some(view.clone());
            view
        })
        .expect("open the offscreen window");
    (entity.expect("the view"), handle.into())
}

/// [`open`] for a view that needs the window to build.
fn open_with_window<V: gpui::Render + 'static>(
    cx: &mut VisualTestAppContext,
    build: impl FnOnce(&mut gpui::Window, &mut gpui::App) -> Entity<V>,
) -> AnyWindowHandle {
    cx.open_offscreen_window(size(px(1100.0), px(640.0)), build)
        .expect("open the offscreen window")
        .into()
}

/// A frame of free-standing pieces (a bootstrap screen, the bars) on the
/// main surface.
struct Screen(Box<PaintScreen>);

type PaintScreen = dyn Fn(&crate::theme::Theme, &mut gpui::Window) -> gpui::AnyElement;

impl gpui::Render for Screen {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use gpui::{div, ParentElement, Styled};
        let theme = *cx.global::<crate::theme::Theme>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.canvas)
            .text_color(theme.foreground)
            .font_family("Geist")
            .type_style(Type::Base)
            .child((self.0)(&theme, window))
    }
}

/// Pump frames until `done` or the deadline.
fn wait(
    cx: &mut VisualTestAppContext,
    window: AnyWindowHandle,
    deadline: Duration,
    mut done: impl FnMut(&mut VisualTestAppContext) -> bool,
) -> bool {
    let start = Instant::now();
    while start.elapsed() < deadline {
        draw(cx, window);
        if done(cx) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn draw(cx: &mut VisualTestAppContext, window: AnyWindowHandle) {
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
        .expect("draw");
}

fn save(cx: &mut VisualTestAppContext, window: AnyWindowHandle, out: &std::path::Path, name: &str) {
    draw(cx, window);
    let image = cx.capture_screenshot(window).expect("render to image");
    let path = out.join(name);
    image.save(&path).expect("save the frame");
    println!("saved {}", path.display());
}

/// The fixture workspace's worktree: a branch off `main` with a commit, an
/// uncommitted edit and a new file.
fn write_diff_worktree(home: &std::path::Path) -> PathBuf {
    let worktree = home.join("work/.shelbi/wt/alpha");
    std::fs::create_dir_all(worktree.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = shelbi_core::platform::command("git").args(args).current_dir(&worktree).output().expect("run git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.com"]);
    let write = |path: &str, text: &str| std::fs::write(worktree.join(path), text).unwrap();
    write("src/app.rs", "fn main() {\n    println!(\"hello\");\n}\n");
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    git(&["checkout", "-qb", "jlong/diff-check"]);
    write("src/app.rs", "fn main() {\n    println!(\"hello, world\");\n}\n");
    write("src/new.rs", "pub fn added() -> u32 {\n    42\n}\n");
    git(&["add", "."]);
    git(&["commit", "-qm", "the branch"]);
    write("src/untracked.rs", "// not committed yet\n");
    worktree
}

fn write_fixtures(home: &std::path::Path) {
    let projects = home.join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(
        projects.join(format!("{PROJECT}.yaml")),
        format!(
            "name: {PROJECT}
display_name: Demo Board
repo: ''
default_branch: main
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
    flags: []
machines:
  - name: local
    kind: local
    work_dir: {work}
  - name: gpu
    kind: ssh
    host: gpu.invalid
    work_dir: /home/me
    tags: [gpu, linux]
workspaces:
  - name: alpha
    machine: local
  - name: review
    machine: local
    tags: [review]
    slot: 1
  - name: gpu-1
    machine: gpu
",
            work = home.join("work").display()
        ),
    )
    .unwrap();
    let now = Utc::now();
    let task = |id: &str, title: &str, column: Column, assigned: Option<&str>| {
        let mut t = Issue {
            id: id.into(),
            title: title.into(),
            column,
            priority: 0,
            assigned_to: assigned.map(str::to_string),
            workflow: None,
            branch: Some(format!("jlong/{id}")),
            pr: None,
            depends_on: vec![],
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: Default::default(),
        };
        let mut body = "";
        if id == "t1" {
            t.params.insert("agent".into(), "developer".into());
            t.pr = Some(shelbi_core::IssuePr {
                state: Some(shelbi_core::PrState::Open),
                ci: Some(shelbi_core::PrCi::Passing),
                ..shelbi_core::IssuePr::new(2137, Some("https://github.com/acme/demo/pull/2137".into()))
            });
            body = T1_BODY;
        }
        shelbi_state::save_task(PROJECT, &t, body).expect("save a fixture task");
    };
    task("t1", "Fix the login redirect loop", Column::in_progress(), Some("alpha"));
    task("r9", "Add the activity feed to the desktop app", Column::review(), Some("review"));
    task("d1", "Ship the board", Column::done(), None);
    task("b1", "Write the theme docs for the desktop palette", Column::backlog(), None);
    task("b2", "Sync the board's column widths with the TUI", Column::backlog(), None);
    task("c1", "Restyle the command palette", Column::todo(), None);
    task("t2", LONG_TITLE, Column::in_progress(), None);
    // Estimates: t1 is 60% through two hours (its card's bar and its
    // Estimate row), t2 past its half hour (overdue, in the warning color).
    shelbi_state::awareness::set_estimate(
        PROJECT,
        "t1",
        Duration::from_secs(2 * 3600),
        now - chrono::Duration::minutes(72),
        Some("alpha"),
    )
    .expect("save a fixture estimate");
    shelbi_state::awareness::set_estimate(PROJECT, "t2", Duration::from_secs(30 * 60), now - chrono::Duration::minutes(35), None)
        .expect("save a fixture estimate");
    shelbi_state::save_workspace_status("demo", &shelbi_state::WorkspaceStatus {
        workspace: "alpha".into(),
        current_task: Some("t1".into()),
        state: shelbi_state::WorkspaceState::AwaitingInput,
        last_transition: now,
        last_seen: now,
        agent_session: None,
        pause: None,
    })
    .unwrap();
    let at = |mins: i64| (now - chrono::Duration::minutes(mins)).to_rfc3339();
    let lines = [
        format!("{} project=demo task=t1 workflow=default todo -> in_progress reason=orchestrator:auto-dispatch_workspace=alpha_agent=developer", at(1500)),
        format!("{} project=demo task=r9 workflow=default todo -> in_progress reason=user:cli", at(95)),
        format!("{} project=demo task=r9 workflow=default in_progress -> review reason=workspace:ready-marker from_category=active to_category=handoff", at(52)),
        format!("{} project=demo workspace=alpha working -> awaiting_input", at(40)),
        format!("{} project=demo task=t2 workflow=default todo -> in_progress reason=user:cli", at(35)),
        format!("{} ssh reverse-forward host=gpu.invalid mode=tcp status=failed detail=master_open_failed", at(30)),
        format!("{} ssh reverse-forward host=gpu.invalid mode=tcp status=failed detail=master_open_failed", at(25)),
        format!("{} project=demo task=d1 workflow=default review -> done reason=zen:failed-checks cmd=\"cargo test\" exit=101", at(20)),
        format!("{} project=demo heartbeat zen_eligible=1 idle_workspaces=2", at(10)),
        format!("{} project=web task=w9 workflow=default backlog -> todo reason=user:board", at(6)),
        format!("{} project=demo task=d1 workflow=default review -> done reason=orchestrator:zen-merge_pr=1694", at(2)),
    ];
    std::fs::write(home.join("events.log"), lines.join("\n") + "\n").unwrap();
}

/// `tab-hotkeys-*.png`: the same tabs with ⌘ up, then held, in an opaque
/// window, on the glass and in a narrow window, and that holding it moved none of them.
fn tab_hotkey_frames(cx: &mut VisualTestAppContext, out: &std::path::Path, expect: &mut dyn FnMut(&str, bool)) {
    let clearest = f32::from(*crate::theme::window::OPACITY_RANGE.start()) / 100.0;
    for (suffix, opacity, width) in [("", 1.0, 1500.0), ("-glass", clearest, 1500.0), ("-squeezed", 1.0, 1000.0)] {
        let theme = cx.update(|cx| *cx.global::<crate::theme::Theme>()).with_opacity(opacity);
        let (view, window) = open_sized(cx, size(px(width), px(120.0)), |cx| {
            cx.new(|_| TabHotkeysView {
                theme,
                tabs: TabHotkeysView::tabs(),
                held: false,
                tab_menu_anchor: Default::default(),
                slide: Default::default(),
                layout: Default::default(),
                track: Default::default(),
            })
        });
        draw(cx, window);
        let tabs = TabHotkeysView::tabs();
        let measured = |cx: &mut VisualTestAppContext| {
            view.read_with(cx, |v, _| {
                let layout = v.layout.borrow();
                let widths: Vec<f32> = tabs.iter().map(|t| layout.width(&t.name)).collect();
                (layout.first_x, widths, layout.tail_w)
            })
        };
        // The pointer over the hovered tab, for its fill.
        let (first_x, widths, _) = measured(cx);
        let hovered = tabs.iter().position(|t| t.name == TabHotkeysView::HOVERED).expect("the hovered tab");
        let x = first_x + widths[..hovered].iter().sum::<f32>() + widths[hovered] / 2.0;
        cx.simulate_mouse_move(window, gpui::point(px(x), px(24.0)), None, gpui::Modifiers::none());
        // The hover fill's fade, and the New tab's label measured.
        wait(cx, window, Duration::from_millis(400), |_| false);
        let up = measured(cx);
        save(cx, window, out, &format!("tab-hotkeys-up{suffix}.png"));
        view.update(cx, |v, cx| {
            v.held = true;
            cx.notify();
        });
        wait(cx, window, Duration::from_millis(100), |_| false);
        save(cx, window, out, &format!("tab-hotkeys-held{suffix}.png"));
        expect(&format!("tab bar{suffix}: holding ⌘ moves no tab"), measured(cx) == up);
    }
}

/// `tab-icons.png`, `-glass`: project icons in the tabs (`project-icons`): a
/// selected one, a hovered one's `×`, a wide and a tall image cropped, a
/// project with none, one with an icon for each mode, a working project with an
/// icon and one without, and a shell. `SHELBI_VISUAL_ONLY=tab-icons` renders
/// just these, and [`tab_breath_frames`]. And `program-marks.png`: every program's mark at the size a pane's
/// header and a tab draw it, beside the Heroicons there (`shell-app-titles`).
fn tab_icon_frames(cx: &mut VisualTestAppContext, out: &std::path::Path) -> bool {
    use crate::project_icons;
    use crate::views::tab_bar::Tab;
    use shelbi_app::source::ProjectKey;
    let svg = |view: &str, inside: &str| {
        format!("<svg xmlns='http://www.w3.org/2000/svg' viewBox='{view}'>{inside}</svg>").into_bytes()
    };
    let ring = "<circle cx='16' cy='16' r='13' fill='none' stroke='#f97316' stroke-width='6'/><circle cx='16' cy='16' r='4' fill='#f97316'/>";
    let square = "<rect width='32' height='32' rx='7' fill='#6366f1'/><path d='M9 22 16 8l7 14z' fill='white'/>";
    let mono = |color: &str| format!("<path d='M16 2 30 28H2z' fill='{color}'/>");
    let wide = "<rect width='96' height='32' fill='#0ea5e9'/><rect x='32' width='32' height='32' fill='#fde047'/><circle cx='48' cy='16' r='11' fill='#be185d'/>";
    let tall = "<rect width='32' height='96' fill='#0ea5e9'/><rect y='32' width='32' height='32' fill='#86efac'/><circle cx='16' cy='48' r='11' fill='#166534'/>";
    let square_box = "0 0 32 32";
    let icons = [
        ("shelbi", svg(square_box, square), None),
        (TabHotkeysView::HOVERED, svg(square_box, ring), None),
        ("ring", svg(square_box, ring), None),
        ("wide", svg("0 0 96 32", wide), None),
        ("tall", svg("0 0 32 96", tall), None),
        ("mono", svg(square_box, &mono("#18181b")), Some(svg(square_box, &mono("#fafafa")))),
        ("busy", svg(square_box, square), None),
        ("round", svg(square_box, ring), None),
    ];
    program_marks(cx, out);
    // Reduce Motion holds the working dots at their brightest.
    cx.update(|cx| cx.set_reduce_motion(true));
    let clearest = f32::from(*crate::theme::window::OPACITY_RANGE.start()) / 100.0;
    for (suffix, opacity) in [("", 1.0), ("-glass", clearest)] {
        let theme = cx.update(|cx| *cx.global::<crate::theme::Theme>()).with_opacity(opacity);
        let (view, window) = open_sized(cx, size(px(1500.0), px(120.0)), |cx| {
            cx.new(|_| TabHotkeysView {
                theme,
                tabs: Vec::new(),
                held: false,
                tab_menu_anchor: Default::default(),
                slide: Default::default(),
                layout: Default::default(),
                track: Default::default(),
            })
        });
        let scale = cx.update_window(window, |_, window, _| window.scale_factor()).unwrap();
        let tabs = cx.update(|cx| {
            for (name, light, dark) in &icons {
                project_icons::stage(&ProjectKey::local(*name), Some(light), dark.as_deref(), scale, cx);
            }
            let tab = |(name, label): (&str, &'static str)| Tab {
                name: name.into(),
                label: label.into(),
                selected: name == "shelbi",
                working: ["busy", "round", "plain-busy"].contains(&name),
                closing: false,
                icon: project_icons::icon(&ProjectKey::local(name), theme.is_dark(), project_icons::TAB_SIDE, scale, cx),
                shell: name == "shell",
                program: None,
            };
            [
                ("shelbi", "Shelbi"),
                (TabHotkeysView::HOVERED, "Hovered"),
                ("ring", "Transparent"),
                ("wide", "Wide"),
                ("tall", "Tall"),
                ("mono", "Light and dark"),
                ("plain", "No icon"),
                ("busy", "Working"),
                ("round", "Working"),
                ("plain-busy", "Working, no icon"),
                ("shell", "zsh"),
            ]
            .map(tab)
            .to_vec()
        });
        view.update(cx, |v, cx| {
            v.tabs = tabs;
            cx.notify();
        });
        wait(cx, window, Duration::from_millis(400), |_| false);
        save(cx, window, out, &format!("tab-icons{suffix}.png"));
    }
    tab_breath_frames(cx, out)
}

/// `tab-breath-*.png`: working projects' icons through a breath, on a selected
/// tab and one that isn't: at the dot's fullest
/// (`-full`), halfway (`-half`) and once it's gone (`-gone`), and the same on
/// the glass. Gone, the bar is the one of projects that aren't working, to
/// the pixel. Whether each was.
fn tab_breath_frames(cx: &mut VisualTestAppContext, out: &std::path::Path) -> bool {
    use crate::project_icons;
    use crate::views::tab_bar::Tab;
    use shelbi_app::source::ProjectKey;
    use shelbi_app::theme::PROJECT_PULSE_PERIOD;
    let square = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'><rect width='32' height='32' fill='#6366f1'/><path d='M8 23 16 7l8 16z' fill='white'/><path d='M20 20h12v12H20z' fill='#f97316'/></svg>";
    let clearest = f32::from(*crate::theme::window::OPACITY_RANGE.start()) / 100.0;
    let base = cx.update(|cx| *cx.global::<crate::theme::Theme>());
    let mut same = true;
    cx.update(|cx| cx.set_reduce_motion(false));
    for (suffix, opacity) in [("", 1.0), ("-glass", clearest)] {
        let theme = base.with_opacity(opacity);
        let (view, window) = open_sized(cx, size(px(620.0), px(56.0)), |cx| {
            cx.new(|_| TabHotkeysView {
                theme,
                tabs: Vec::new(),
                held: false,
                tab_menu_anchor: Default::default(),
                slide: Default::default(),
                layout: Default::default(),
                track: Default::default(),
            })
        });
        let scale = cx.update_window(window, |_, window, _| window.scale_factor()).unwrap();
        let mut frame = |cx: &mut VisualTestAppContext, working: bool, name: &str| {
            let tab = |(name, label): (&str, &'static str), cx: &mut gpui::App| {
                let key = ProjectKey::local(name);
                project_icons::stage(&key, Some(square), None, scale, cx);
                Tab {
                    name: name.into(),
                    label: label.into(),
                    selected: name == "shelbi",
                    working,
                    closing: false,
                    icon: project_icons::icon(&key, theme.is_dark(), project_icons::TAB_SIDE, scale, cx),
                    shell: false,
                    program: None,
                }
            };
            let tabs = cx.update(|cx| [("shelbi", "Selected"), ("other", "Unselected")].map(|t| tab(t, cx)).to_vec());
            view.update(cx, |v, cx| {
                v.tabs = tabs;
                cx.notify();
            });
            save(cx, window, out, &format!("tab-breath-{name}{suffix}.png"));
            cx.capture_screenshot(window).expect("render to image")
        };
        // The first starts the breath's clock, at its fullest.
        frame(cx, true, "full");
        cx.advance_clock(PROJECT_PULSE_PERIOD / 4);
        frame(cx, true, "half");
        cx.advance_clock(PROJECT_PULSE_PERIOD / 4);
        let gone = frame(cx, true, "gone");
        let idle = frame(cx, false, "idle");
        let off = gone.as_raw().iter().zip(idle.as_raw()).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(255);
        println!("{}  tab-breath{suffix}: with the dot gone the whole icon shows (off by {off})", if off <= 1 { "ok  " } else { "FAIL" });
        same &= off <= 1;
        // On to the next breath's fullest.
        cx.advance_clock(PROJECT_PULSE_PERIOD - PROJECT_PULSE_PERIOD / 4 * 2);
        // The tab's ghost as a drag lifts it, its dot whole.
        let icon = cx.update(|cx| project_icons::icon(&ProjectKey::local("shelbi"), theme.is_dark(), project_icons::TAB_SIDE, scale, cx));
        let (_, ghost) = open_sized(cx, size(px(200.0), px(56.0)), |cx| cx.new(|_| TabGhostView { theme, icon }));
        save(cx, ghost, out, &format!("tab-breath-ghost{suffix}.png"));
    }
    same
}

/// A working tab's drag ghost, where the drag picks it up, on the window's
/// background (`tab-breath-ghost.png`).
struct TabGhostView {
    theme: crate::theme::Theme,
    icon: Option<crate::project_icons::DrawnIcon>,
}

impl gpui::Render for TabGhostView {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use gpui::{div, ParentElement, Styled};
        use shelbi_app::overlay::palette::ProjectIndicator;
        let ghost = crate::views::tab_tearoff::ghost(
            "Dragged".into(),
            ProjectIndicator::Working,
            self.icon.as_ref(),
            0.0,
            160.0,
            &self.theme,
        );
        div().size_full().p(px(4.0)).bg(self.theme.sidebar).child(ghost)
    }
}

/// Every program's mark as a pane's header and a tab have it, each beside its
/// name, after the Heroicon a shell at its prompt has.
fn program_marks(cx: &mut VisualTestAppContext, out: &std::path::Path) {
    let (_, window) = open_sized(cx, size(px(760.0), px(520.0)), |cx| cx.new(|_| ProgramMarks));
    wait(cx, window, Duration::from_millis(200), |_| false);
    save(cx, window, out, "program-marks.png");
}

struct ProgramMarks;

impl gpui::Render for ProgramMarks {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use crate::assets::{icons, ICON_SIZE, ICON_SIZE_MENU};
        use crate::elements::pane_icon::PaneIcon;
        use crate::theme::style::{Type, Typography};
        use gpui::{div, ParentElement, Styled};
        let theme = *cx.global::<crate::theme::Theme>();
        let idle = (PaneIcon::Hero(icons::COMMAND_LINE), PaneIcon::Hero(icons::COMMAND_LINE_MENU), "Shell");
        let programs = shelbi_app::panes::program::KNOWN.iter().filter_map(|k| {
            let mark = PaneIcon::Program(k.glyph?);
            Some((mark, mark, k.name.unwrap_or(k.executables[0])))
        });
        let cells = std::iter::once(idle).chain(programs).map(|(header, tab, name)| {
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .w(px(180.0))
                .h(px(44.0))
                .text_color(theme.text_loud)
                .type_style(Type::BaseSemibold)
                .child(header.draw(ICON_SIZE, theme.icon))
                .child(tab.draw(ICON_SIZE_MENU, theme.gray))
                .child(name)
        });
        div().size_full().p(px(16.0)).bg(theme.canvas).flex().flex_wrap().content_start().children(cells)
    }
}

/// The real tab bar over a plain window body, on the window's background
/// over a bright desktop (`tab-hotkeys-*.png`).
struct TabHotkeysView {
    theme: crate::theme::Theme,
    tabs: Vec<crate::views::tab_bar::Tab>,
    held: bool,
    tab_menu_anchor: crate::theme::style::Anchor,
    slide: crate::views::tab_drag::TabFrame,
    layout: crate::views::tab_drag::SharedLayout,
    track: crate::theme::motion::SharedTrack,
}

impl TabHotkeysView {
    const HOVERED: &'static str = "website";

    fn tabs() -> Vec<crate::views::tab_bar::Tab> {
        [
            ("shelbi", "Shelbi"),
            (Self::HOVERED, "Website"),
            ("twirl", "Twirl Dress-Up Studio"),
            ("long", "Annual Conference Registration Site"),
            ("pa", "pa"),
            ("rocket", "Launch 🚀"),
            ("quitting", "Storefront"),
            ("shell", "zsh"),
            (crate::project_tabs::NEW_TAB, crate::views::tab_bar::NEW_TAB_LABEL),
        ]
        .into_iter()
        .map(|(name, label)| crate::views::tab_bar::Tab {
            name: name.into(),
            label: label.into(),
            selected: name == "shelbi",
            working: false,
            closing: name == "quitting",
            icon: None,
            shell: name == "shell",
                program: None,
        })
        .collect()
    }
}

impl crate::views::sidebar::SidebarHost for TabHotkeysView {
    fn sidebar_event(&mut self, _: crate::views::sidebar::SidebarEvent, _: &mut gpui::Window, _: &mut gpui::Context<Self>) {}
}

impl gpui::Render for TabHotkeysView {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use crate::views::tab_bar::{self, TabBarProps};
        use gpui::{div, ParentElement, Styled};
        let theme = self.theme;
        let tabs = self.tabs.clone();
        let bar = tab_bar::render(
            TabBarProps {
                full_screen: false,
                tabs: &tabs,
                hovered: Some(Self::HOVERED),
                rename: None,
                command_held: self.held,
                sidebar_shown: true,
                reveal: 1.0,
                tab_menu: None,
                tab_menu_anchor: &self.tab_menu_anchor,
                slide: &self.slide,
                layout: &self.layout,
                plus_phase: 1.0,
                track: &self.track,
                chip: None,
                switcher: None,
            },
            &theme,
            cx,
        );
        // The desktop: bands that change under every tab.
        let desktop = div().absolute().inset_0().flex().flex_row().children(
            [0xff5f6d, 0xffc371, 0x2193b0, 0x6dd5ed, 0xffffff, 0x11998e]
                .into_iter()
                .cycle()
                .take(24)
                .map(|c| div().flex_1().h_full().bg(gpui::rgb(c))),
        );
        div()
            .size_full()
            .relative()
            .font_family("Geist")
            .child(desktop)
            .child(div().absolute().inset_0().bg(theme.sidebar).child(bar))
    }
}

/// One machine switcher scene (`switcher-*.png`).
#[derive(Clone, Copy)]
struct SwitcherScene {
    /// The window is on devbox (else This Mac, `mac1`).
    on_devbox: bool,
    /// The button's dot (and devbox's row's).
    dot: shelbi_app::launch::machines::Dot,
    open: bool,
    focused: bool,
    narrow: bool,
    /// No remote held: the bar as it was before the switcher.
    none: bool,
}

impl SwitcherScene {
    fn at_rest() -> SwitcherScene {
        SwitcherScene {
            on_devbox: false,
            dot: shelbi_app::launch::machines::Dot::Green,
            open: false,
            focused: false,
            narrow: false,
            none: false,
        }
    }

    fn open(devbox: shelbi_app::launch::machines::Dot) -> SwitcherScene {
        SwitcherScene { open: true, dot: devbox, ..SwitcherScene::at_rest() }
    }

    fn on_devbox(dot: shelbi_app::launch::machines::Dot) -> SwitcherScene {
        SwitcherScene { on_devbox: true, dot, ..SwitcherScene::at_rest() }
    }
}

/// The real tab bar, with the switcher as a window draws it, over a plain
/// window body (`switcher-*.png`).
struct SwitcherView {
    scene: SwitcherScene,
    theme: crate::theme::Theme,
    focus: gpui::FocusHandle,
    switcher: crate::views::machine_switcher::MachineSwitcher,
    tab_menu_anchor: crate::theme::style::Anchor,
    slide: crate::views::tab_drag::TabFrame,
    layout: crate::views::tab_drag::SharedLayout,
    track: crate::theme::motion::SharedTrack,
}

impl crate::views::sidebar::SidebarHost for SwitcherView {
    fn sidebar_event(&mut self, _: crate::views::sidebar::SidebarEvent, _: &mut gpui::Window, _: &mut gpui::Context<Self>) {}
}

impl gpui::Render for SwitcherView {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use crate::views::machine_switcher::{MachineRow, MenuProps, RowLook, SwitcherProps};
        use crate::views::tab_bar::{self, Tab, TabBarProps};
        use gpui::{div, ParentElement, Styled};
        use shelbi_app::launch::machines::{Dot, MachineId};
        let scene = self.scene;
        let theme = self.theme;
        let current = if scene.on_devbox { MachineId::Host("devbox".into()) } else { MachineId::Local };
        let rows: Vec<MachineRow> = [
            (MachineId::Local, "mac1"),
            (MachineId::Host("mac2".into()), "mac2"),
            (MachineId::Host("devbox".into()), "devbox"),
            (MachineId::Host("win1".into()), "win1"),
        ]
        .into_iter()
        .map(|(id, name)| MachineRow { current: id == current, id, name: name.into() })
        .collect();
        if scene.open && !self.switcher.is_open() {
            self.switcher.open(rows.clone(), false, Instant::now() - Duration::from_secs(1));
        }
        let dots = [Dot::Green, Dot::Green, scene.dot, Dot::Hollow];
        let said = |dot: Dot| match dot {
            Dot::Green => "connected",
            Dot::Yellow => "reconnecting",
            Dot::Red => "can't connect",
            Dot::Hollow => "not connected",
        };
        let menu = scene.open.then(|| MenuProps {
            rows: self
                .switcher
                .rows()
                .iter()
                .zip(dots)
                .map(|(row, dot)| RowLook { row, dot, said: said(dot).into(), offline: None })
                .collect(),
            highlight: None,
            phase: 1.0,
            open: true,
            row_menu: None,
            row_menu_anchor: self.switcher.row_menu_anchor.clone(),
        });
        let (name, dot) = if scene.on_devbox { ("devbox", scene.dot) } else { ("mac1", Dot::Green) };
        let switcher = (!scene.none).then(|| SwitcherProps {
            switcher: &self.switcher,
            focus: &self.focus,
            name: name.into(),
            address: scene.on_devbox.then(|| "jlong@devbox".to_string()),
            dot,
            said: said(dot).into(),
            phase: 1.0,
            narrow: scene.narrow,
            focused: scene.focused,
            menu,
        });
        let tabs: Vec<Tab> = ["Shelbi", "ChartMe", "ContextStore", "Website"]
            .into_iter()
            .enumerate()
            .map(|(ix, label)| Tab {
                name: label.to_lowercase(),
                label: label.into(),
                selected: ix == 0,
                working: false,
                closing: false,
                icon: None,
                shell: false,
                program: None,
            })
            .collect();
        let bar = tab_bar::render(
            TabBarProps {
                full_screen: false,
                tabs: &tabs,
                hovered: None,
                rename: None,
                command_held: false,
                sidebar_shown: true,
                reveal: 1.0,
                tab_menu: None,
                tab_menu_anchor: &self.tab_menu_anchor,
                slide: &self.slide,
                layout: &self.layout,
                plus_phase: 0.0,
                track: &self.track,
                chip: None,
                switcher,
            },
            &theme,
            cx,
        );
        let column = div();
        let column = if scene.narrow { column.w(px(440.0)) } else { column.w_full() };
        div()
            .size_full()
            .bg(theme.canvas)
            .child(
                column
                    .h_full()
                    .flex()
                    .flex_col()
                    .bg(theme.canvas)
                    .child(bar)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .child(div().w(px(280.0)).h_full().bg(theme.sidebar))
                            .child(div().flex_1().h_full().bg(theme.canvas)),
                    ),
            )
    }
}
