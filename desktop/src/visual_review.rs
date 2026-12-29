//! `shelbi-desktop --visual-review <dir>` (feature `visual-check`): the
//! Review view rendered offscreen (real Metal frames, as `--visual-workspace`
//! does) in the real window shell over fake sessions and a fake daemon, one
//! frame per state, plus a check that each state shows what it should:
//!
//! - `review-sidebar.png`: the sidebar before the review opens;
//! - `sidebar-slide-mid.png` and `sidebar-slide.png`: the nav selection chip
//!   part-way to Issues, then landed;
//! - `review-pending.png`: the panel the moment a review is asked for, before
//!   the load flow resolves it (the row's title, placeholders for the rest);
//! - `review-push-mid.png`: half-way through the push in (the sidebar
//!   leaving left, the panel coming in from the right, clipped to the column);
//! - `review-serving.png`: a serving review, the panel in the sidebar's
//!   column beside the reviewer;
//! - `review-diff.png`: View Diff, the daemon's diff session;
//! - Shelbi's own diff (`diff_tool: builtin`), over a patch in memory:
//!   `diff-unified.png`, `diff-split.png`, `diff-list-focused.png` (the file
//!   list holding the keyboard, a file marked viewed), `diff-list-hidden.png`,
//!   `diff-help.png`, `diff-palette-files.png`, `diff-palette-commands.png`,
//!   `diff-commits-menu.png`, `diff-base-menu.png`, `diff-search.png`, `diff-folded.png`,
//!   `diff-blame.png`, `diff-filter.png`, `diff-visual.png`,
//!   `diff-image-side-by-side.png`, `diff-image-onion-skin.png` (a changed
//!   image each way),
//!   `diff-comment.png` (the editor) and `diff-thread.png` (what it left).
//!   Run with `SHELBI_VISUAL_THEME=light` for the light frames;
//! - `review-shell.png`: Shell, the user shell filling the main area, and
//!   `review-shell-failed.png`: one that couldn't start, its Retry;
//! - `review-loading.png`: a slot still loading (waiting for its health
//!   check), no URL location yet;
//! - `review-merging.png`: an approve in flight, the panel inert;
//! - `review-back-mid.png` and `review-back.png`: Back, half-way and done
//!   (the sidebar as it was);
//! - the overlays over the shell: `palette-entering.png` (the palette
//!   sliding in), `palette.png`, `dialog-review-confirm.png`,
//!   `dialog-reject.png`, `dialog-zen.png`, `dialog-zen-checked.png` (its
//!   checkbox checked and focused) and `dialog-error-log.png`;
//! - the result card: `result-succeeded.png`, `result-failed.png` and
//!   `result-failed-confirm.png`, and an issue of a project with No Git,
//!   which lists the files it changed: `folder-changes.png`,
//!   `folder-changes-result.png` (with a result), `folder-changes-many.png`
//!   (more than the list names) and `folder-changes-too-big.png`.

use shelbi_app::review::diff_load::DiffLoad;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{px, size, AnyWindowHandle, AppContext, Entity, VisualTestAppContext, WindowHandle};
use shelbi_app::review::{ActiveView, PanelEffect, ReviewInfo, ReviewTarget};
use shelbi_app::session::{self as app_session, ConnectFailure, ReconnectPolicy, Relauncher, RetryPolicy, SessionRef};
use shelbi_app::view::{ReviewRow, ReviewState, SidebarModel, WorkspaceBadge, WorkspaceRow};
use shelbi_app::diff::{ImageMode, ViewMode};
use shelbi_app::ReviewSessionOp;
use shelbi_state::folder_listing::{Change, ChangeKind, FolderChanges};
use shelbi_state::keymap::{Key, KeyChord, Mods};
use shelbi_client::SessionEvent;
use shelbi_term::Size;

use crate::app::ShelbiWindow;
use crate::elements::terminal::session::{Connected, SessionIo};
use crate::views::column_swap::SLIDE;
use crate::views::diff_view::{DiffDeps, DiffView};
use crate::views::review::{ReviewDeps, ReviewOps, ReviewView};
use crate::views::session_view::{SessionConnector, SessionDeps};

struct NullIo;
impl SessionIo for NullIo {
    fn input(&self, _bytes: Vec<u8>) {}
    fn paste(&self, _text: String, _bracketed: bool) {}
    fn resize(&self, _size: Size) {}
}

/// Sessions by name, each replaying `screens[name]`.
#[derive(Default)]
struct Sessions {
    screens: Mutex<Vec<(String, Vec<u8>)>>,
    streams: Mutex<Vec<(String, UnboundedSender<SessionEvent>)>>,
}

impl SessionConnector for Sessions {
    fn connect(
        &self,
        project: &str,
        target: &SessionRef,
        _retry: RetryPolicy,
    ) -> Result<Connected, ConnectFailure> {
        let name = app_session::discovery_name(project, target);
        let (tx, rx) = unbounded();
        let screen = self
            .screens
            .lock()
            .unwrap()
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s.clone())
            .unwrap_or_default();
        tx.unbounded_send(SessionEvent::Resync {
            seq: 0,
            replay: screen,
        })
        .unwrap();
        self.streams.lock().unwrap().push((name.clone(), tx));
        Ok(Connected {
            link: Box::new(NullIo),
            events: rx,
            size: Size::new(120, 40),
            name,
            cwd: None,
            runner: None,
        })
    }
}

impl Relauncher for Sessions {
    fn relaunch(&self, _target: &SessionRef, _reopen: bool) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Default)]
struct Ops {
    /// Refuse to start the user shell.
    no_shell: AtomicBool,
}

impl ReviewOps for Ops {
    fn resolve(&self, _project: &str, _task: &str) -> Result<ReviewTarget, String> {
        Ok(ReviewTarget::Serving(Box::new(info())))
    }
    fn session_op(&self, _project: &str, _task: &str, _op: ReviewSessionOp) -> Result<(), String> {
        Ok(())
    }
    fn open_url(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }
    fn reveal(&self, _path: &str) -> Result<(), String> {
        Ok(())
    }

    fn shell_op(&self, _project: &str, _slot: &str, op: shelbi_app::WorkspaceSessionOp) -> Result<(), String> {
        if op == shelbi_app::WorkspaceSessionOp::EnsureShell && self.no_shell.load(Ordering::Relaxed) {
            return Err("the review worktree at /Users/me/code/demo/.shelbi/wt/review-1 isn't there".into());
        }
        Ok(())
    }
}

fn info() -> ReviewInfo {
    ReviewInfo {
        task_id: "cold-start".into(),
        slot: "review-1".into(),
        title: "Warm the application cache at startup".into(),
        body: "## Summary\n\nWarm the application cache during startup so the first request is \
               fast, reusing the same data every later request reads.\n\n## Acceptance criteria\n\n\
               - [x] Cache warms on boot\n- [ ] Startup stays under 2s\n"
            .into(),
        worktree: "/Users/me/src/demo/.shelbi/wt/review-1".into(),
        editor_name: "Vim".into(),
        apps: Default::default(),
        review_url: Some("http://localhost:4101".into()),
        review_path: Some("/about".into()),
        has_health_check: true,
        remote_machine: None,
        pr: Some(shelbi_core::IssuePr {
            state: Some(shelbi_core::PrState::Open),
            ci: Some(shelbi_core::PrCi::Passing),
            ..shelbi_core::IssuePr::new(2137, Some("https://github.com/acme/demo/pull/2137".into()))
        }),
        branch: Some("jlong/cold-start".into()),
    }
}

fn row(state: ReviewState) -> ReviewRow {
    ReviewRow {
        task_id: "cold-start".into(),
        title: "Warm the application cache at startup".into(),
        branch: "jlong/cold-start".into(),
        location: (state == ReviewState::Serving).then(|| "hub:4101".into()),
        workspace: Some("review-1".into()),
        state,
        number: None,
        pr: None,
        review_path: Some("/about".into()),
        result: None,
    }
}

const REVIEWER_SCREEN: &str = "\x1b[1m╭──────────────────────────────────────────────╮\x1b[0m\r\n\
\x1b[1m│\x1b[0m \x1b[38;5;208m✻\x1b[0m Welcome to Claude Code                     \x1b[1m│\x1b[0m\r\n\
\x1b[1m╰──────────────────────────────────────────────╯\x1b[0m\r\n\r\n\
> Review jlong/cold-start against its acceptance criteria\r\n\r\n\
\x1b[38;5;208m⏺\x1b[0m The server is up on http://localhost:4101.\r\n\
\x1b[38;5;208m⏺\x1b[0m Both criteria hold: the cache warms on boot, startup is 1.4s.\r\n";

const SHELL_SCREEN: &str = "\x1b[32m➜\x1b[0m  \x1b[36mreview-1\x1b[0m \x1b[34mgit:(\x1b[31mjlong/cold-start\x1b[34m)\x1b[0m git log --oneline -2\r\n\
\x1b[33m4c1f0ab\x1b[0m Warm the application cache at startup\r\n\
\x1b[33m9e27d31\x1b[0m Read the cache through one loader\r\n\
\x1b[32m➜\x1b[0m  \x1b[36mreview-1\x1b[0m \x1b[34mgit:(\x1b[31mjlong/cold-start\x1b[34m)\x1b[0m ";

const DIFF_SCREEN: &str = "\x1b[1mdiff --git a/src/boot.rs b/src/boot.rs\x1b[0m\r\n\
\x1b[36m@@ -12,6 +12,7 @@\x1b[0m fn start(config: &Config) -> Result<()> {\r\n\
     let db = Db::open(&config.db)?;\r\n\
\x1b[32m+    cache::warm(&config)?;\x1b[0m\r\n\
     serve(db, config.port)\r\n";

fn sidebar_model() -> SidebarModel {
    let mut m = SidebarModel::skeleton("demo");
    m.workspaces = vec![WorkspaceRow {
        name: "alpha".into(),
        machine: "hub".into(),
        is_remote: false,
        current_task: Some("search-index".into()),
        agent: Some("developer".into()),
        badge: WorkspaceBadge::Working,
        pause_reason: None,
        pause_detail: None,
        waiting_on: None,
    }];
    m.reviews = vec![row(ReviewState::Serving)];
    m.board_loading = false;
    m
}

struct Run {
    cx: VisualTestAppContext,
    handle: WindowHandle<ShelbiWindow>,
    now: Rc<Cell<Instant>>,
    window: AnyWindowHandle,
    ops: Arc<Ops>,
    out: PathBuf,
    failures: usize,
}

/// Run it, saving frames under `out`; exits non-zero if a check failed.
pub fn run(out: PathBuf) -> ! {
    std::fs::create_dir_all(&out).expect("create the output directory");
    let platform = gpui_platform::current_platform(false);
    let mut cx = VisualTestAppContext::with_asset_source(platform, Arc::new(crate::assets::Assets));
    cx.update(|cx| {
        crate::visual_theme::install_theme(cx);
        crate::assets::load_fonts(cx);
        let entry = |name: &str, label: &str| crate::projects::ProjectEntry {
            name: name.into(),
            label: label.into(),
        };
        cx.set_global(crate::projects::Catalog::with(
            vec![entry("demo", "demo"), entry("shelbi", "Shelbi"), entry("contextstore", "ContextStore")],
            Vec::new(),
        ));
    });
    let sessions = Arc::new(Sessions::default());
    sessions.screens.lock().unwrap().extend([
        ("demo/ws/review-1".to_string(), REVIEWER_SCREEN.as_bytes().to_vec()),
        ("demo/ws/review-1/shell".to_string(), SHELL_SCREEN.as_bytes().to_vec()),
        ("demo/review/review-1/diff".to_string(), DIFF_SCREEN.as_bytes().to_vec()),
    ]);
    let now = Rc::new(Cell::new(Instant::now()));
    let clock = now.clone();
    let ops = Arc::new(Ops::default());
    let review_ops = ops.clone();
    let handle = cx
        .open_offscreen_window(size(px(1200.0), px(700.0)), move |window, cx| {
            let deps = ReviewDeps {
                ops: review_ops,
                sessions: Rc::new(move |_task| SessionDeps {
                    connector: sessions.clone(),
                    relauncher: sessions.clone(),
                    retry: RetryPolicy::default(),
                    reconnect: ReconnectPolicy::default(),
                    clock: Rc::new(Instant::now),
                }),
                diff: DiffDeps::canned_with(
                    crate::views::diff_view::canned::SAMPLE_PATCH,
                    None,
                    crate::views::diff_view::canned::sample_files(),
                    Arc::default(),
                ),
            };
            cx.new(|cx| ShelbiWindow::offscreen("demo", sidebar_model(), deps, Rc::new(move || clock.get()), window, cx))
        })
        .expect("open the offscreen window");
    let window: AnyWindowHandle = handle.into();
    let mut run = Run {
        cx,
        handle,
        now,
        window,
        ops,
        out,
        failures: 0,
    };
    run.all();
    println!("\n{} check(s) failed; frames saved under {}", run.failures, run.out.display());
    std::process::exit(if run.failures == 0 { 0 } else { 1 })
}

impl Run {
    fn update<R>(&mut self, f: impl FnOnce(&mut ReviewView, &mut gpui::Context<ReviewView>) -> R) -> R {
        let view = self.view();
        let r = view.update(&mut self.cx, f);
        self.settle();
        r
    }

    /// Move the column transition's clock on.
    fn advance(&mut self, by: Duration) {
        self.now.set(self.now.get() + by);
        self.settle();
    }

    /// Let background work land and repaint.
    fn settle(&mut self) {
        for _ in 0..20 {
            self.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(10));
            // The canned diff has no wake.
            if let Some(diff) = self.diff() {
                diff.update(&mut self.cx, |d, cx| d.poll_now(cx));
            }
        }
        self.cx
            .update_window(self.window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        self.cx.run_until_parked();
    }

    /// Which of the sidebar and the review panel the column draws now.
    fn column(&mut self) -> (bool, bool) {
        let f = self.handle.update(&mut self.cx, |w, _, _| w.offscreen_column()).unwrap();
        (f.sidebar.is_some(), f.review.is_some())
    }

    fn view(&mut self) -> Entity<ReviewView> {
        self.handle
            .update(&mut self.cx, |w, _, _| w.offscreen_review())
            .unwrap()
            .expect("a review is open")
    }

    fn expect(&mut self, name: &str, ok: bool) {
        if ok {
            println!("ok    {name}");
        } else {
            self.failures += 1;
            println!("FAIL  {name}");
        }
    }

    fn save(&mut self, name: &str) {
        self.settle();
        let image = self.cx.capture_screenshot(self.window).expect("render to image");
        let path = self.out.join(name);
        image.save(&path).expect("save the frame");
        println!("saved {}", path.display());
    }

    /// The built-in diff on show, if it's up.
    fn diff(&mut self) -> Option<Entity<DiffView>> {
        let review = self.handle.update(&mut self.cx, |w, _, _| w.offscreen_review()).ok().flatten()?;
        review.read_with(&self.cx, |v, _| v.diff_on_show().cloned())
    }

    /// Press `keys`, space-separated, in the diff.
    fn diff_keys(&mut self, keys: &str) {
        let diff = self.diff().expect("the diff is up");
        for spec in keys.split(' ') {
            let chord = if spec == "space" {
                KeyChord::new(Key::Char(' '), Mods::NONE)
            } else if spec.chars().count() == 1 {
                KeyChord::new(Key::Char(spec.chars().next().unwrap()), Mods::NONE)
            } else {
                KeyChord::parse(spec).expect("a chord")
            };
            diff.update(&mut self.cx, |d, cx| {
                d.key(chord, cx);
                cx.notify();
            });
        }
        self.settle();
    }

    /// Press `keys` in an open menu, which has the keyboard in the diff's place.
    fn menu_keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(self.window, keys);
        self.settle();
    }

    fn diff_read<R>(&mut self, f: impl FnOnce(&DiffView) -> R) -> R {
        let diff = self.diff().expect("the diff is up");
        diff.read_with(&self.cx, |d, _| f(d))
    }

    /// Shelbi's own diff in the Review view: every state the frames cover.
    fn builtin_diff(&mut self) {
        let mut builtin = info();
        builtin.apps.builtin_diff = true;
        self.update(|v, cx| v.show(builtin, Some(row(ReviewState::Serving)), cx));
        self.update(|v, cx| v.apply(PanelEffect::ShowDiff, cx));
        self.settle();
        let files = self.diff_read(|d| d.state().changeset().files.len());
        self.expect("View Diff opens the built-in view", files == 5);

        // review.rs, its first change and the words that changed in it.
        self.diff_keys("l ] h");
        self.settle();
        self.save("diff-unified.png");
        let path = self.diff_read(|d| d.state().current_file().map(|f| d.state().changeset().files[f].path.clone()));
        self.expect("the cursor is on review.rs", path.as_deref() == Some("crates/shelbi-app/src/review.rs"));

        self.diff_keys("s");
        let split = self.diff_read(|d| d.state().view()) == ViewMode::Split;
        self.expect("s splits", split);
        self.save("diff-split.png");
        self.diff_keys("s");

        self.diff_keys("m \\ \\ j");
        let viewed = self.diff_read(|d| d.state().is_viewed(&d.state().changeset().files[1]));
        self.expect("m marks the file viewed", viewed);
        let list_focus = self.diff_read(DiffView::list_focus);
        self.expect("the list holds the keyboard", list_focus);
        self.save("diff-list-focused.png");
        self.diff_keys("esc \\");
        self.save("diff-list-hidden.png");
        self.diff_keys("\\ esc g g l ] h");

        self.diff_keys("?");
        self.save("diff-help.png");
        self.diff_keys("q");

        self.diff_keys("ctrl-p");
        self.save("diff-palette-files.png");
        self.diff_keys("r e v");
        self.save("diff-palette-files-typed.png");
        self.diff_keys("esc :");
        self.save("diff-palette-commands.png");
        self.diff_keys("esc c");
        self.save("diff-commits-menu.png");
        self.menu_keys("escape");
        self.diff_keys("g b");
        self.save("diff-base-menu.png");
        self.menu_keys("escape");

        self.diff_keys("/ s e l f enter");
        let matches = self.diff_read(|d| d.state().match_count());
        self.expect("the search found its matches", matches > 1);
        self.save("diff-search.png");
        self.diff_keys("esc");

        self.diff_keys("g g");
        self.diff_keys("z M");
        self.diff_keys("l z o");
        self.save("diff-folded.png");
        self.diff_keys("z R");

        self.diff_keys("g g l ] h");
        self.diff_keys("B");
        self.settle();
        self.save("diff-blame.png");
        self.diff_keys("B");

        self.diff_keys("tab");
        self.save("diff-filter.png");
        self.diff_keys("back-tab");

        self.diff_keys("v j");
        self.save("diff-visual.png");
        self.diff_keys("esc");

        // The changed icon: side by side, then as an onion skin.
        self.diff_keys("shift-g");
        self.settle();
        self.settle();
        let mode = self.diff_read(|d| d.state().image_mode());
        self.expect("a changed image opens side by side", mode == ImageMode::SideBySide);
        self.save("diff-image-side-by-side.png");
        self.diff_keys("shift-o");
        let mode = self.diff_read(|d| d.state().image_mode());
        self.expect("O lays the new version over the old", mode == ImageMode::OnionSkin);
        self.save("diff-image-onion-skin.png");
        self.diff_keys("shift-o g g l ] h");

        self.diff_keys("enter W h y space t h i s ?");
        let mode = self.diff_read(|d| d.state().mode().label());
        self.expect("Enter opens the comment editor", mode == "COMMENT");
        self.save("diff-comment.png");
        self.diff_keys("enter");
        self.save("diff-thread.png");
        let comments = self.diff_read(|d| d.state().comments().len());
        self.expect("the comment lands", comments == 1);
        self.diff_keys("D D");

        // Back to the external path the rest of the frames show.
        self.update(|v, cx| v.apply(PanelEffect::ShowChat, cx));
        self.update(|v, cx| v.show(info(), Some(row(ReviewState::Serving)), cx));
    }

    fn all(&mut self) {
        // The sidebar, then the push in. The window shows Machines, which has
        // no row: the Orchestrator row is selected as the keys would.
        self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_select(0, cx)).unwrap();
        self.settle();
        let column = self.column();
        self.expect("the sidebar holds the column", column == (true, false));
        self.save("review-sidebar.png");

        // The nav chip sliding from Orchestrator to Issues, and back.
        self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_select(1, cx)).unwrap();
        self.advance(Duration::from_millis(70));
        self.save("sidebar-slide-mid.png");
        self.advance(Duration::from_millis(600));
        self.save("sidebar-slide.png");
        self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_select(0, cx)).unwrap();
        self.advance(Duration::from_millis(600));

        // Asked for: the panel goes in at once, before the load flow has
        // resolved it, with the row's title and placeholders.
        self.handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_pending("cold-start", window, cx))
            .unwrap();
        self.advance(SLIDE);
        self.advance(SLIDE);
        let pending = self
            .view()
            .read_with(&self.cx, |v, _| v.is_pending() && v.model().is_some_and(|m| m.title == row(ReviewState::Serving).title));
        self.expect("asked for, the panel shows the row's title and placeholders", pending);
        self.save("review-pending.png");
        self.handle
            .update(&mut self.cx, |w, window, cx| w.bench_back(window, cx))
            .unwrap();
        self.advance(SLIDE);
        self.advance(SLIDE);
        self.handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_review(info(), window, cx))
            .unwrap();
        self.advance(SLIDE / 2);
        let column = self.column();
        self.expect("mid-push both share the column", column == (true, true));
        self.save("review-push-mid.png");
        self.advance(SLIDE);

        // A serving review.
        self.update(|v, cx| v.update_row(Some(row(ReviewState::Serving)), cx));
        let column = self.column();
        self.expect("the panel stands in the sidebar's column", column == (false, true));
        let model = self.view().read_with(&self.cx, |v, _| v.model().cloned());
        self.expect(
            "a serving review's model carries its server, health check and URL",
            model.as_ref().is_some_and(|m| {
                m.server.state == ReviewState::Serving
                    && m.server.location.as_deref() == Some("hub:4101")
                    && m.review_url.is_some()
            }),
        );
        self.save("review-serving.png");

        // View Diff.
        self.update(|v, cx| v.apply(PanelEffect::ShowDiff, cx));
        let active = self.view().read_with(&self.cx, |v, _| v.panel().map(|p| p.active()));
        self.expect("View Diff shows the diff session", active == Some(ActiveView::Diff));
        self.save("review-diff.png");

        // View Diff waiting for its diff, then giving up: over a pane with
        // something on it (the Reviewer's screen), which the words must hide.
        self.update(|v, cx| v.apply(PanelEffect::ShowChat, cx));
        let at = Instant::now();
        let waiting = DiffLoad::start(at - Duration::from_secs(2));
        self.update(|v, cx| v.offscreen_diff_wait(waiting, cx));
        self.save("review-diff-loading.png");
        let mut failed = DiffLoad::start(at - Duration::from_secs(20));
        failed.ensure_answered(
            Err("the review worktree at /Users/me/code/demo/.shelbi/wt/review-1 isn't checked out yet".into()),
            at,
        );
        self.update(|v, cx| v.offscreen_diff_wait(failed, cx));
        self.save("review-diff-failed.png");
        self.update(|v, cx| v.apply(PanelEffect::ShowChat, cx));
        self.builtin_diff();

        // Shell: refused by the daemon, then retried into the main area.
        self.ops.no_shell.store(true, Ordering::Relaxed);
        self.update(|v, cx| v.apply(PanelEffect::ShowShell, cx));
        self.advance(Duration::from_millis(600));
        self.save("review-shell-failed.png");
        self.ops.no_shell.store(false, Ordering::Relaxed);
        self.handle
            .update(&mut self.cx, |w, window, cx| {
                if let Some(review) = w.offscreen_review() {
                    review.update(cx, |v, cx| v.view_shortcut(5, window, cx));
                }
            })
            .unwrap();
        self.advance(Duration::from_millis(600));
        let active = self.view().read_with(&self.cx, |v, _| v.panel().map(|p| p.active()));
        self.expect("Shell is the view on show", active == Some(ActiveView::Shell));
        self.save("review-shell.png");
        self.update(|v, cx| v.apply(PanelEffect::ShowChat, cx));

        // Still loading.
        self.update(|v, cx| v.update_row(Some(row(ReviewState::Loading)), cx));
        let state = self.view().read_with(&self.cx, |v, _| v.model().map(|m| m.server.state));
        self.expect("a loading slot reads loading", state == Some(ReviewState::Loading));
        self.save("review-loading.png");
        self.update(|v, cx| v.update_row(Some(row(ReviewState::Serving)), cx));

        // An approve in flight.
        self.update(|v, cx| v.set_merging(true, cx));
        let merging = self.view().read_with(&self.cx, |v, _| v.panel().is_some_and(|p| p.is_merging()));
        self.expect("an approve makes the panel inert", merging);
        self.save("review-merging.png");
        self.update(|v, cx| v.set_merging(false, cx));

        // Back: the reverse push, then the sidebar as it was.
        self.update(|v, cx| v.apply(PanelEffect::Back, cx));
        self.advance(SLIDE / 2);
        self.save("review-back-mid.png");
        self.advance(SLIDE);
        let column = self.column();
        self.expect("Back gives the column back to the sidebar", column == (true, false));
        self.save("review-back.png");

        // Toggle sidebar: it slides out at its full width, clipped, the main
        // area following its edge, then back in.
        use crate::views::sidebar_reveal::REVEAL;
        self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_toggle_sidebar(cx)).unwrap();
        self.settle();
        self.advance(Duration::from_millis(30));
        let at = self.handle.update(&mut self.cx, |w, _, _| w.offscreen_reveal()).unwrap();
        self.expect("hiding, the sidebar is part way out", at.animating && at.position > 0.0 && at.position < 1.0);
        self.save("sidebar-hide-mid.png");
        self.advance(REVEAL);
        let at = self.handle.update(&mut self.cx, |w, _, _| w.offscreen_reveal()).unwrap();
        self.expect("hidden, the sidebar has settled", !at.animating && at.position == 0.0);
        self.save("sidebar-hidden.png");
        self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_toggle_sidebar(cx)).unwrap();
        self.settle();
        self.advance(Duration::from_millis(30));
        self.save("sidebar-show-mid.png");
        // Turned around mid-way: it heads back out from where it stands.
        let before = self.handle.update(&mut self.cx, |w, _, _| w.offscreen_reveal()).unwrap();
        self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_toggle_sidebar(cx)).unwrap();
        self.advance(Duration::from_millis(10));
        let after = self.handle.update(&mut self.cx, |w, _, _| w.offscreen_reveal()).unwrap();
        self.expect(
            "a second toggle mid-way turns it around",
            after.animating && after.position < before.position && after.position > 0.0,
        );
        self.save("sidebar-reverse-mid.png");
        self.advance(REVEAL);
        self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_toggle_sidebar(cx)).unwrap();
        self.settle();
        self.advance(REVEAL);
        let at = self.handle.update(&mut self.cx, |w, _, _| w.offscreen_reveal()).unwrap();
        self.expect("shown again, the sidebar has settled", !at.animating && at.position == 1.0);
        self.save("sidebar-shown.png");

        // The overlays over the shell.
        use crate::views::overlay::ActiveOverlay;
        use shelbi_app::overlay::error_log::Viewer;
        use shelbi_app::overlay::review_confirm::Slot;
        let slot = |name: &str, occupant: Option<&str>| Slot {
            name: name.into(),
            occupant: occupant.map(str::to_string),
            busy: occupant.map(|_| false),
            pending: None,
        };
        let mut log = ActiveOverlay::error_log("demo");
        if let ActiveOverlay::ErrorLog { viewer, .. } = &mut log {
            let entry = |ts: &str, message: &str| shelbi_state::ErrorLogEntry {
                ts: ts.into(),
                message: message.into(),
                source: None,
            };
            *viewer = Some(Viewer::new(vec![
                (entry("2026-10-15T09:12:03Z", "ssh gpu.lan: connection refused"), true),
                (entry("2026-10-15T08:40:51Z", "review-1: health check timed out after 30s"), false),
            ]));
        }
        self.handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_overlay(None, window, cx))
            .unwrap();
        self.advance(Duration::from_millis(60));
        self.save("palette-entering.png");
        self.handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_close_overlay(window, cx))
            .unwrap();
        let wrap = self
            .handle
            .update(&mut self.cx, |_, _, cx| crate::views::overlay::review_reject::wrap(cx))
            .unwrap();
        for (name, overlay) in [
            ("palette.png", None),
            (
                "dialog-review-confirm.png",
                Some(ActiveOverlay::review_confirm(
                    "cold-start",
                    "Warm the application cache at startup",
                    vec![slot("review-1", None), slot("review-2", Some("fix-login"))],
                )),
            ),
            ("dialog-reject.png", Some(typed_reason(ActiveOverlay::reject_reason("cold-start", Some(wrap))))),
            ("dialog-zen.png", Some(ActiveOverlay::zen_intro("demo"))),
            (
                "dialog-zen-checked.png",
                Some(ActiveOverlay::ZenIntro {
                    project: "demo".into(),
                    state: shelbi_app::overlay::zen_intro::IntroState {
                        focus: shelbi_app::overlay::zen_intro::IntroFocus::Checkbox,
                        dont_show_again: true,
                    },
                }),
            ),
            ("dialog-error-log.png", Some(log)),
        ] {
            self.handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_overlay(overlay, window, cx))
                .unwrap();
            self.advance(Duration::from_millis(500));
            self.save(name);
            self.handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_close_overlay(window, cx))
                .unwrap();
        }
        self.results();
    }

    /// An issue of a project with No Git: its card lists the files it changed
    /// in the project's folder.
    fn folder_changes(&mut self) {
        for (name, changes, result) in folder_scenes() {
            let info = folder_info(changes, result);
            self.handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_set_reviews(vec![folder_row(&info), row(ReviewState::Serving)], cx);
                    w.offscreen_open_result(info, window, cx)
                })
                .unwrap();
            self.advance(SLIDE);
            self.save(name);
        }
    }

    /// A result issue's review: its row's summary line, its card in the main
    /// area beside the sidebar (no review workspace), a failed one, and the
    /// failed one's Accept asking first.
    fn results(&mut self) {
        use shelbi_app::review::result::ACCEPT_FAILED_QUESTION;
        use shelbi_core::ResultOutcome;
        for (outcome, name) in [
            (ResultOutcome::Succeeded, "result-succeeded.png"),
            (ResultOutcome::Failed, "result-failed.png"),
        ] {
            self.handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_set_reviews(vec![result_row(outcome), row(ReviewState::Serving)], cx);
                    w.offscreen_open_result(result_info(outcome), window, cx)
                })
                .unwrap();
            self.advance(SLIDE);
            let shown = self.handle.update(&mut self.cx, |w, _, cx| w.offscreen_result_heading(cx)).unwrap();
            let want = if outcome == ResultOutcome::Failed { "✗ Result · failed" } else { "✓ Result · succeeded" };
            self.expect(&format!("the {outcome} result's card is up"), shown.as_deref() == Some(want));
            let column = self.column();
            self.expect("the sidebar keeps its column", column == (true, false));
            self.save(name);
        }
        // The failed one's Accept: the question in place of the buttons'
        // status line, Accept Anyway and Cancel.
        let asking = self
            .handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_result_click(shelbi_app::review::result::ResultControl::Accept, cx))
            .unwrap();
        self.expect(ACCEPT_FAILED_QUESTION, asking);
        self.save("result-failed-confirm.png");
        self.folder_changes();
        self.handle
            .update(&mut self.cx, |w, window, cx| {
                w.offscreen_set_reviews(vec![row(ReviewState::Serving)], cx);
                w.bench_back(window, cx)
            })
            .unwrap();
        self.settle();
    }
}

/// The changes the folder scenes show: the plan's three files, more than the
/// list names, and a folder too big to list.
fn folder_scenes() -> [(&'static str, FolderChanges, bool); 4] {
    let change = |path: &str, kind| Change { path: path.into(), kind };
    let three = FolderChanges {
        total: 3,
        files: vec![
            change("onboarding/checklist.md", ChangeKind::Modified),
            change("onboarding/laptop-setup.md", ChangeKind::Added),
            change("onboarding/old-checklist.md", ChangeKind::Deleted),
        ],
        gave_up: false,
    };
    let many = FolderChanges {
        total: 1_502,
        files: (0..500).map(|n| change(&format!("exports/2026/page-{n:04}.html"), ChangeKind::Added)).collect(),
        gave_up: false,
    };
    [
        ("folder-changes.png", three.clone(), false),
        ("folder-changes-result.png", three, true),
        ("folder-changes-many.png", many, false),
        ("folder-changes-too-big.png", FolderChanges { gave_up: true, ..Default::default() }, false),
    ]
}

/// Result issue `deploy`, its one round `outcome`.
fn result_info(outcome: shelbi_core::ResultOutcome) -> shelbi_app::review::result::ResultInfo {
    use shelbi_core::ResultOutcome;
    let body = match outcome {
        ResultOutcome::Failed => "Deploy of v1.8.2 failed: health checks never passed.\n\n\
            - `api-3` returned 502 for 4 minutes after the swap\n\
            - Rolled back to v1.8.1 (`make rollback`), which is serving again\n",
        _ => "Deployed v1.8.2 to production. Health checks pass.\n\n\
            - Previous version: v1.8.1 (roll back with `make rollback`)\n",
    };
    shelbi_app::review::result::ResultInfo {
        task_id: "deploy".into(),
        title: "Deploy v1.8.2".into(),
        rounds: vec![shelbi_app::review::result::ResultRound {
            round: 1,
            outcome,
            links: vec!["https://status.example.com/deploys/812".into(), "docs:Plans/auth.md".into()],
            body: body.into(),
            workspace: Some("bravo".into()),
            saved_at: chrono::Utc::now() - chrono::Duration::minutes(4),
        }],
        ..Default::default()
    }
}

/// Issue `checklist` of a project with No Git, which changed `changes` in
/// `~/Work/handbook`; with `result`, the worker wrote one too.
fn folder_info(changes: FolderChanges, result: bool) -> shelbi_app::review::result::ResultInfo {
    let rounds = result.then(|| shelbi_app::review::result::ResultRound {
        round: 1,
        outcome: shelbi_core::ResultOutcome::Succeeded,
        links: Vec::new(),
        body: "Split laptop setup out of the checklist, and dropped the old one.".into(),
        workspace: Some("alpha".into()),
        saved_at: chrono::Utc::now() - chrono::Duration::minutes(4),
    });
    shelbi_app::review::result::ResultInfo {
        task_id: "checklist".into(),
        title: "Update the onboarding checklist".into(),
        rounds: rounds.into_iter().collect(),
        result_optional: true,
        folder: Some(shelbi_app::review::result::FolderReview {
            path: "/Users/ada/Work/handbook".into(),
            label: "~/Work/handbook".into(),
            changes: Some(changes),
        }),
        ..Default::default()
    }
}

/// Its sidebar row: the result's summary, or how many files it changed.
fn folder_row(info: &shelbi_app::review::result::ResultInfo) -> ReviewRow {
    use shelbi_app::view::{FilesChanged, ReviewRowResult};
    let changes = info.folder.as_ref().and_then(|f| f.changes.as_ref());
    ReviewRow {
        task_id: info.task_id.clone(),
        title: info.title.clone(),
        state: ReviewState::Serving,
        result: Some(match info.rounds.last() {
            Some(r) => ReviewRowResult { outcome: Some(r.outcome), summary: r.summary().to_string(), files: None },
            None => ReviewRowResult {
                files: changes.map(|c| if c.gave_up { FilesChanged::Unknown } else { FilesChanged::Count(c.total) }),
                ..Default::default()
            },
        }),
        ..Default::default()
    }
}

/// Its sidebar row, as the hub builds it.
fn result_row(outcome: shelbi_core::ResultOutcome) -> ReviewRow {
    let info = result_info(outcome);
    ReviewRow {
        task_id: "deploy".into(),
        title: info.title.clone(),
        branch: String::new(),
        location: None,
        workspace: None,
        state: ReviewState::Serving,
        number: Some(412),
        pr: None,
        review_path: None,
        result: Some(shelbi_app::view::ReviewRowResult {
            outcome: Some(outcome),
            summary: info.rounds[0].summary().to_string(),
            files: None,
        }),
    }
}

/// The reject prompt with a reason typed that runs past the box's width,
/// so the frame shows it wrapping.
fn typed_reason(mut overlay: crate::views::overlay::ActiveOverlay) -> crate::views::overlay::ActiveOverlay {
    use shelbi_state::keymap::{Key, KeyChord, Mods};
    if let crate::views::overlay::ActiveOverlay::RejectReason { prompt, .. } = &mut overlay {
        let reason = "Lots of little discrepancies. Logo is bigger than figma. Buttons along the top are wrong. \
                      Fonts are a weight too heavy.\nThe sidebar is two points too wide.";
        for c in reason.chars() {
            let code = if c == '\n' { Key::Enter } else { Key::Char(c) };
            prompt.handle_key(KeyChord::new(code, Mods::NONE));
        }
    }
    overlay
}
