//! `shelbi-desktop`: the native macOS client for Shelbi, built with gpui.
//!
//! A sibling of the TUI at feature parity: both render over `shelbi-app`
//! (navigation, the command registry, view models, background refresh) and
//! talk to the same daemon and sessions. gpui types stay in this crate. See
//! README.md for the architecture map and which `dt-*` subtask fills each
//! module.

// Off macOS the visual-check feature builds only `--visual-figma-fixtures`
// and `--bench-push`: the offscreen modes, which most of the views'
// `visual-check` hooks serve, need gpui's macOS-only `VisualTestAppContext`
// (`docs/gpui.md`). Those hooks would read as dead code there; every other
// build (the default, `test`, macOS with the feature) still checks it.
#![cfg_attr(all(feature = "visual-check", not(target_os = "macos")), allow(dead_code))]
// A GUI program on Windows, so starting it opens no console window. That
// holds in debug builds too, so CI checks the same program users get; only
// the test harness stays a console program, to print its results. What a GUI
// program has to do for its output is in `platform::os` (`use_terminal`,
// `log_to_file`), and for its children in `shelbi_core::platform::command`.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod app_icon;
mod assets;
#[cfg(feature = "bench")]
mod bench;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod bench_activity;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod bench_board;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod bench_builder;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod bench_docs;
#[cfg(feature = "visual-check")]
mod bench_push;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod bench_slide;
mod command_taps;
mod commands;
mod drops;
mod elements;
mod feeds;
mod frame_trace;
mod far_files;
mod keys;
mod licenses;
mod links;
mod machine_registry;
mod machine_tabs;
mod menus;
mod notify;
mod panes;
mod places;
mod platform;
mod print;
mod project_tabs;
mod project_icons;
mod projects;
mod refresh;
mod sims;
#[cfg(test)]
mod source_gate;
mod spike;
#[cfg(test)]
mod test_env;
#[cfg(test)]
mod remote_fixture;
mod theme;
mod views;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod visual_check;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod visual_figma;
#[cfg(feature = "visual-check")]
mod visual_fixtures;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod visual_views;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod visual_review;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod visual_sandbox;
#[cfg(feature = "visual-check")]
mod visual_theme;
#[cfg(all(feature = "visual-check", target_os = "macos"))]
mod visual_workspace;
mod window_state;
mod window_state_read;

use gpui::App;
use shelbi_app::launch::route::{self as launch_route, Client, LaunchRoute};

use crate::app::Shell;
use crate::feeds::FeedHub;
use crate::projects::Catalog;
use crate::refresh::ControlWatcher;
use crate::window_state::{launch_plan, LaunchStart, WindowSession, WindowState};

/// What the command line asked for.
enum Mode {
    /// The app: the windows that were open, each on its project
    /// (`window_state::launch_plan`); an optional project argument takes the
    /// first one.
    App,
    /// `--spike <session>`: one terminal element on one session, bypassing
    /// the project shell.
    Spike(String),
    /// `--version`: print `shelbi-desktop <version>` and exit.
    Version,
    /// `--print-version`: print the app's version and the CLI check, then
    /// exit (no window, no daemon). See `platform::print_version`.
    PrintVersion,
    /// `--visual-check [dir]`: render the terminal element offscreen and
    /// check its input handling (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    VisualCheck(Option<String>),
    /// `--visual-views [dir]`: render the Activity and Machines views
    /// offscreen against a sandboxed home (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    VisualViews(Option<String>),
    /// `--visual-workspace [dir]`: render the Workspace view offscreen over
    /// fake sessions, one frame per state (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    VisualWorkspace(Option<String>),
    /// `--visual-review [dir]`: render the Review view offscreen over fake
    /// sessions, one frame per state (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    VisualReview(Option<String>),
    /// `--visual-figma [dir] [--2x]`: render every Figma mockup screen in
    /// the real shell over the mockups' own content, at the reference PNGs'
    /// size (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    VisualFigma(Option<String>, bool),
    /// `--visual-figma-fixtures <root>`: write `--visual-figma`'s mockup
    /// content into a Shelbi root and exit, for the real-window walk
    /// (`scripts/figma-window-walk.sh`; feature `visual-check`).
    #[cfg(feature = "visual-check")]
    VisualFigmaFixtures(String),
    /// `--bench-push [options]`: time the leading column's push in a real
    /// window over fake daemons (feature `visual-check`).
    #[cfg(feature = "visual-check")]
    BenchPush(Vec<String>),
    /// `--bench-board [options]`: time the Issues board's frames on a large
    /// fixture board, offscreen (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    BenchBoard(Vec<String>),
    /// `--bench-slide [options]`: time the frames of the focus card's slide
    /// between two busy terminals, offscreen (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    BenchSlide(Vec<String>),
    /// `--bench-builder [options]`: time the workflow editor's Builder
    /// frames on a 20-status, 40-transition workflow, offscreen (feature
    /// `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    BenchBuilder(Vec<String>),
    /// `--bench-docs [options]`: time the document editor's frames on short
    /// and long documents, offscreen (feature `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    BenchDocs(Vec<String>),
    /// `--bench-activity [options]`: time the Activity feed's first paint
    /// and frames on a large fixture events log, offscreen (feature
    /// `visual-check`).
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    BenchActivity(Vec<String>),
    /// `--bench-term [options]`, `--bench-feed ...`, `--bench-record ...`:
    /// the terminal performance bench and its helpers (feature `bench`).
    #[cfg(feature = "bench")]
    Bench(String, Vec<String>),
}

fn parse_args() -> Mode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None => Mode::App,
        Some("--spike") => match args.next() {
            Some(session) => Mode::Spike(session),
            None => usage("--spike needs a session (see `shelbi session ls`)"),
        },
        Some("--version" | "-V") => Mode::Version,
        Some("--print-version") => Mode::PrintVersion,
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--visual-check") => Mode::VisualCheck(args.next()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--visual-views") => Mode::VisualViews(args.next()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--visual-workspace") => Mode::VisualWorkspace(args.next()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--visual-review") => Mode::VisualReview(args.next()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--visual-figma") => {
            let rest: Vec<String> = args.collect();
            let dir = rest.iter().find(|a| !a.starts_with("--")).cloned();
            Mode::VisualFigma(dir, rest.iter().any(|a| a == "--2x"))
        }
        #[cfg(feature = "visual-check")]
        Some("--visual-figma-fixtures") => match args.next() {
            Some(root) => Mode::VisualFigmaFixtures(root),
            None => usage("--visual-figma-fixtures needs a Shelbi root directory"),
        },
        #[cfg(feature = "visual-check")]
        Some("--bench-push") => Mode::BenchPush(args.collect()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--bench-board") => Mode::BenchBoard(args.collect()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--bench-slide") => Mode::BenchSlide(args.collect()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--bench-builder") => Mode::BenchBuilder(args.collect()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--bench-activity") => Mode::BenchActivity(args.collect()),
        #[cfg(all(feature = "visual-check", target_os = "macos"))]
        Some("--bench-docs") => Mode::BenchDocs(args.collect()),
        // gpui-pre 0.3.9 has `VisualTestAppContext` (the offscreen render
        // these modes draw through) only on macOS (`docs/gpui.md`).
        #[cfg(all(feature = "visual-check", not(target_os = "macos")))]
        Some(
            flag @ ("--visual-check" | "--visual-views" | "--visual-workspace" | "--visual-review"
            | "--visual-figma" | "--bench-board" | "--bench-builder" | "--bench-activity"
            | "--bench-slide" | "--bench-docs"),
        ) => macos_only(flag),
        #[cfg(feature = "bench")]
        Some(flag @ ("--bench-term" | "--bench-feed" | "--bench-record" | "--bench-client")) => {
            Mode::Bench(flag.to_string(), args.collect())
        }
        // A `shelbi` CLI command run against this binary (shared code that
        // re-runs `current_exe()` to start a daemon or a session): exit at
        // once instead of opening the app on a project named `daemon`, which
        // would stay up with nothing to show for it.
        Some(arg) if is_cli_command(arg) => not_the_cli(arg),
        Some(project) if !project.starts_with('-') => Mode::App,
        Some(other) => usage(&format!("unknown argument `{other}`")),
    }
}

/// An offscreen visual-check mode asked for on a platform whose gpui can't
/// render offscreen: say so and exit (`--visual-figma-fixtures` and
/// `--bench-push` run everywhere).
#[cfg(all(feature = "visual-check", not(target_os = "macos")))]
fn macos_only(flag: &str) -> ! {
    platform::os::use_terminal();
    eprintln!(
        "shelbi-desktop: {flag} renders offscreen through gpui's VisualTestAppContext, which gpui-pre 0.3.9 \
         provides only on macOS; run it on a Mac. On this platform the visual-check feature offers \
         --visual-figma-fixtures <root> and --bench-push (see desktop/docs/gpui.md)"
    );
    std::process::exit(2);
}

/// `daemon` and the CLI's internal entries (`__session`, `__job-exec`):
/// arguments only the `shelbi` CLI answers.
fn is_cli_command(arg: &str) -> bool {
    arg == "daemon" || arg.starts_with("__")
}

fn not_the_cli(arg: &str) -> ! {
    platform::os::use_terminal();
    eprintln!("shelbi-desktop: `{arg}` is a `shelbi` CLI command, not the app's; run `shelbi {arg}`");
    std::process::exit(2);
}

fn usage(problem: &str) -> ! {
    platform::os::use_terminal();
    eprintln!(
        "shelbi-desktop: {problem}\nusage: shelbi-desktop [<project>] | --spike <session> | --version | --print-version"
    );
    std::process::exit(2);
}

/// Why the app never runs itself as the hub daemon: its executable is the
/// app, not the `shelbi` CLI.
const NOT_THE_CLI: &str = "the Shelbi app can't start the hub daemon itself: it starts one \
     through the `shelbi` CLI it found, and hasn't found one yet";

/// Refuse every on-demand daemon start that would re-run this binary
/// (`<app> daemon`, a second app instance that never answers the hub socket
/// and outlives the run). Bootstrap's launcher, naming the CLI, still runs.
fn refuse_starting_itself_as_daemon() {
    shelbi_state::refuse_current_exe_daemon(NOT_THE_CLI);
}

fn main() {
    // Before anything can reach shared code that starts a daemon on demand:
    // every mode (the app, the visual checks, the benches) runs this binary.
    refuse_starting_itself_as_daemon();
    // ssh running the app as its askpass program (exactly `<app> "<prompt>"`,
    // with `SHELBI_ASKPASS_HELPER=1` and `SSH_ASKPASS_REQUIRE` set) when a remote connection wants a password:
    // show the dialog and exit, before any logging, window or state.
    if let Some(code) = shelbi_ssh::askpass::helper_requested() {
        std::process::exit(code);
    }
    // A launcher (Walker, a `.desktop` file) may start the app with no
    // `SHELL`: name the user's from the password database before any thread
    // reads the environment (Linux; nothing on macOS).
    platform::os::adopt_login_shell();
    // The build this process runs, read before anything can replace it: a
    // `shelbi reload` later checks the app on disk against it to tell a
    // same-build reload (keep running) from a new build (relaunch).
    let _ = platform::app_image::AppImage::running();
    let mode = parse_args();
    // The app logs to a file where it has no terminal to log to (Windows);
    // every other mode is run from one and prints there.
    let log_file = match mode {
        Mode::App => platform::os::log_to_file(),
        _ => {
            platform::os::use_terminal();
            false
        }
    };
    if let Mode::Version = mode {
        println!("shelbi-desktop {}", platform::version::APP_VERSION);
        return;
    }
    init_logging(log_file);
    // Tools located outside the login PATH (`config.yaml` `tools:`) join the
    // PATH of the login environment the app's children run under.
    shelbi_state::tool_paths::install_path_extension();
    if let Mode::PrintVersion = mode {
        std::process::exit(platform::print_version::run());
    }
    // Before any window (or offscreen render) draws text.
    platform::font_smoothing::apply();
    // Before any window (or offscreen render) builds its Metal pipelines.
    platform::metal_blend::install();
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::VisualCheck(dir) = mode {
        visual_check::run(visual_theme::out_dir(dir));
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::VisualViews(dir) = mode {
        visual_views::run(visual_theme::out_dir(dir));
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::VisualWorkspace(dir) = mode {
        visual_workspace::run(visual_theme::out_dir(dir));
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::VisualReview(dir) = mode {
        visual_review::run(visual_theme::out_dir(dir));
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::VisualFigma(dir, native) = mode {
        let (dir, theme) = visual_theme::per_theme(dir);
        visual_figma::run(dir, theme, native);
    }
    #[cfg(feature = "visual-check")]
    if let Mode::VisualFigmaFixtures(root) = &mode {
        visual_fixtures::export_fixtures(root.into());
    }
    #[cfg(feature = "visual-check")]
    if let Mode::BenchPush(args) = &mode {
        bench_push::run(args);
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::BenchBoard(args) = &mode {
        bench_board::run(args);
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::BenchSlide(args) = &mode {
        bench_slide::run(args);
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::BenchBuilder(args) = &mode {
        bench_builder::run(args);
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::BenchActivity(args) = &mode {
        bench_activity::run(args);
    }
    #[cfg(all(feature = "visual-check", target_os = "macos"))]
    if let Mode::BenchDocs(args) = &mode {
        bench_docs::run(args);
    }
    #[cfg(feature = "bench")]
    if let Mode::Bench(flag, args) = &mode {
        match flag.as_str() {
            "--bench-feed" => bench::feed::run(args),
            "--bench-record" => bench::record::run(args),
            "--bench-client" => bench::client::run(args),
            _ => bench::run(args),
        }
    }
    // The app's own `gh` calls run with the login shell's PATH: Finder and the
    // Dock start it without Homebrew's. Returns at once (the shell starts on a
    // thread), so it holds no window up.
    shelbi_core::gh_cli::use_login_env();
    // The windows to open: local reads before any window exists (the spike
    // has none). The window slots, else (the first launch after the
    // upgrade) one window on the launch project with its old frame.
    // Where the app starts (`window_state::launch_start`): the windows that
    // were open when it last ran, daemon or not (a reboot or Quit Shelbi
    // stopped it: each one's bootstrap starts it), else by the daemon
    // (`shelbi_app::launch::route`; the probe never starts one).
    let (session, start, restore) = match mode {
        Mode::App => {
            let restore = restores_session();
            let (session, start) = read_launch_start(restore, projects::named_project().as_deref());
            (session, start, restore)
        }
        _ => (WindowSession::default(), LaunchStart::Windows(Vec::new()), true),
    };

    gpui_platform::application()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            // gpui-kit's component layer (theme, inputs, lists, dialogs) for the
            // subtasks that adopt its widgets; our own tokens live in `Theme`,
            // resolved from `config.yaml::theme` (gpui-kit's light/dark mode
            // follows it).
            gpui_kit::init(cx);
            // The name notifications go out under (mako's `app-name`) on
            // Linux; the bundle's on macOS.
            platform::os::set_identity(cx);
            // Linux has no native alert: the window's confirmations (Close
            // Project, Quit Shelbi) are the app's own dialog, not gpui's
            // unstyled fallback.
            #[cfg(not(target_os = "macos"))]
            cx.set_prompt_builder(views::prompt::build);
            theme::init(cx);
            // `desktop.app_icon` in the Dock from the start.
            app_icon::init(cx);
            theme::motion::sync_reduce_motion(cx);
            // macOS animates the working dots itself.
            elements::breathing::use_layers();
            assets::load_fonts(cx);
            elements::terminal::TerminalSettings::init(cx);
            // The active Omarchy theme and font, followed live (nothing off
            // Omarchy).
            theme::omarchy::follow(cx);
            // System Settings' "Show scroll bars", which the terminals'
            // scrollbar follows (read now and on every change).
            elements::terminal::scrollbar::SystemScrollbars::follow(cx);
            // Full screen has no traffic lights to keep room for.
            platform::full_screen::follow(cx);
            // Image and file-promise drops onto a terminal pane (gpui's window
            // takes only Finder drops on its own).
            drops::install(cx);

            // The menu bar: the macOS-standard shortcuts now (⌘Q closes this
            // client only; the registry's Quit Shelbi, which stops every
            // agent, is its own confirmed item), then the active window's
            // commands once it has state (`ShelbiWindow::sync_menus`).
            menus::init(cx);
            menus::install(
                menus::tree::build(
                    &Default::default(),
                    &shelbi_state::keymap::validate_keymaps_yaml("", None).0,
                    Default::default(),
                ),
                cx,
            );
            // A clicked notification brings up the window showing its project
            // (else switches the frontmost one) and opens the item. (On
            // macOS notifications only post from the bundled app: an
            // unbundled `cargo run` has no notification center. On Linux
            // they go to the freedesktop notification daemon, mako on
            // Omarchy, from any build.)
            cx.on_system_notification_response(|response, cx| {
                app::open_notice_tag(&response.tag, cx);
            });

            // Closing the last window quits the app (its agents keep running).
            cx.on_window_closed(|cx, id| {
                app::window_closed(id, cx);
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            if let Mode::Spike(session) = mode {
                spike::open(session, cx);
                return;
            }

            // The project list and each project's config skeleton, read in
            // the background so a switch paints the target's chrome at once.
            let catalog = Catalog::default();
            catalog.refresh(|| {});
            // Every project's dot follows the daemon's change stream: a
            // project starting or stopping work repaints its tab at once.
            let (liveness_tx, mut liveness_rx) = futures::channel::mpsc::unbounded::<()>();
            catalog.watch_changes(move || {
                let _ = liveness_tx.unbounded_send(());
            });
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while liveness_rx.next().await.is_some() {
                    cx.update(app::liveness_changed);
                }
            })
            .detach();
            cx.set_global(catalog);

            // Change notes from the daemon's control socket, routed to each
            // project's feed. The app's attached-client registration (and its
            // detach / relaunch pushes) is bootstrap's control watch, under
            // this id.
            let control = ControlWatcher::spawn();
            cx.set_global(FeedHub::live(Some(control.clone())));
            cx.set_global(Shell::new(shelbi_client::fresh_client_id(), Some(control), session).restoring(restore));
            // The app's one registry of remote machines: their links, their
            // one watch each, and a probe of every held link on wake.
            machine_registry::install(cx);

            // Once a day, off-thread: is there a newer release? Every
            // project window shows the notice when there is.
            views::update::spawn_check(cx);

            // Every launch checks the tools Shelbi depends on (git, gh, a
            // coding agent, brew): quietly behind the usual windows, the
            // requirements window only when one is missing.
            match start {
                // Nothing to bring back and no daemon running: the launch
                // window (the projects here, the recent remote sessions, Add
                // project, Connect to remote).
                LaunchStart::LaunchScreen => {
                    tracing::info!("no daemon running and no window to restore: the launch window");
                    views::launch::show(cx);
                }
                // No project yet: the first launch checks the tools (the
                // requirements window, which goes on by itself when they're
                // all there), then for the CLI (installing it when there is
                // none), then becomes the Add Project wizard (closing it, the
                // last window, quits).
                LaunchStart::FirstLaunch => {
                    views::prereqs::show_first_launch(cx);
                    return;
                }
                LaunchStart::Windows(plan) => {
                    app::open_launch_windows(plan, cx);
                    cx.activate(true);
                }
            }
            views::prereqs::check_in_background(cx);
        });
}

/// The windows a launch opens now, and the saved window slots they came
/// from: local reads (the slots, the project list), no daemon.
pub(crate) fn read_launch_plan() -> (Option<WindowSession>, Vec<window_state::LaunchWindow>) {
    read_launch_plan_as(restores_session(), projects::named_project().as_deref())
}

/// The saved window slots, and what the launch starts on, with Restore
/// previous session on launch `restore` and the project `named` on the
/// command line: local reads and a probe for the daemon, which starts none.
fn read_launch_start(restore: bool, named: Option<&str>) -> (WindowSession, LaunchStart) {
    let (session, plan) = read_launch_plan_as(restore, named);
    let start = window_state::launch_start(plan, restore, named.is_some(), launch_route);
    (session.unwrap_or_default(), start)
}

/// Whether Settings ▸ General's Restore previous session on launch is on
/// (`desktop.restore_session`; on unless `config.yaml` says `false`, and on
/// when the file won't read).
fn restores_session() -> bool {
    shelbi_state::load_user_config().map_or(true, |cfg| cfg.desktop.restores_session())
}

/// [`read_launch_plan`] with Restore previous session on launch `restore`:
/// off, one fresh window on the launch project, the saved slots read (they
/// stay in the app's session, written back untouched) but not reopened.
fn read_launch_plan_as(restore: bool, named: Option<&str>) -> (Option<WindowSession>, Vec<window_state::LaunchWindow>) {
    let session = WindowSession::load();
    let fallback = projects::launch_project();
    if !restore {
        return (session, window_state::fresh_plan(named, fallback.as_deref()));
    }
    let plan = launch_plan(
        session.as_ref(),
        named,
        fallback.as_deref(),
        // A project here reopens while it is still registered, its config
        // readable or not (its tab says what is wrong with it); one on
        // another machine always does (its host opens in its tab, and says
        // there when it can't: `mixed-host-tabs`).
        &|p: &shelbi_app::source::ProjectKey| !p.is_local() || launch_route::project_registered(&p.name),
        &WindowState::load_legacy,
    );
    (session, plan)
}

/// Where the desktop starts with no window to bring back
/// ([`launch_route::route`]): the launch window when no daemon is running,
/// else a window on the launch project.
fn launch_route() -> LaunchRoute {
    launch_route::route(Client::Desktop, launch_route::daemon_state(), None)
}

/// Log to stderr, `warn` and up by default (`RUST_LOG` overrides), so a
/// not-implemented command's warning is visible when run from a terminal. No
/// colors when stderr is a log file (`platform::os::log_to_file`).
fn init_logging(log_file: bool) {
    use tracing_subscriber::{fmt, EnvFilter};
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let log = fmt().with_env_filter(filter).with_writer(std::io::stderr);
    let log = if log_file { log.with_ansi(false) } else { log };
    log.init();
    // GitHub retry notices are log lines here, not raw stderr prints: a
    // bundled app has no terminal, and this way they follow the log's filter.
    shelbi_state::set_retry_notice_sink(std::sync::Arc::new(|n: &shelbi_state::RetryNotice| {
        tracing::warn!("{}", n.message());
    }));
}

#[cfg(test)]
mod tests {
    use super::{is_cli_command, refuse_starting_itself_as_daemon, NOT_THE_CLI};

    #[test]
    fn the_app_refuses_to_run_itself_as_the_daemon() {
        refuse_starting_itself_as_daemon();
        assert_eq!(shelbi_state::current_exe_daemon_refusal(), Some(NOT_THE_CLI));
    }

    #[test]
    fn the_clis_commands_are_never_taken_for_a_project() {
        for arg in ["daemon", "__session", "__job-exec"] {
            assert!(is_cli_command(arg), "{arg}");
        }
        for arg in ["my-project", "daemons", "shelbi"] {
            assert!(!is_cli_command(arg), "{arg}");
        }
    }
}
