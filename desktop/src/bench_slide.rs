//! `shelbi-desktop --bench-slide` (feature `visual-check`): time the frames
//! of the focus card's slide between two busy terminals (`pane-focus-slide`).
//!
//! The real window shell ([`ShelbiWindow`]) offscreen at 1600x1000, split
//! into the main pane and two shells whose programs print `--lines <n>`
//! styled lines before every frame. The focus goes from the one shell to the
//! other `--runs <n>` times, on a clock of 60 frames a second, and each
//! frame's time is the window's render, layout and paint on the main thread;
//! the output is read before the clock starts. After each slide as many
//! frames are timed at rest, so both kinds see the same terminals and the
//! same load on the machine.
//!
//! ```sh
//! cargo run --release --features visual-check -- --bench-slide [--runs 40] [--lines 4] [--opacity 85 --blur 20]
//! ```

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{px, size, AnyWindowHandle, AppContext, VisualTestAppContext, WindowHandle};
use shelbi_app::panes::facts::{EditorFact, MenuFacts};
use shelbi_app::panes::launch::Availability;
use shelbi_app::panes::{Direction, LaunchKind, PaneCommand, PaneId, PaneLaunch, WorkspacePlace};
use shelbi_app::session::{ConnectFailure, GridSize, PaneActivity, RetryPolicy, SessionRef};
use shelbi_app::view::SidebarModel;
use shelbi_client::SessionEvent;
use shelbi_term::Size;

use crate::app::ShelbiWindow;
use crate::elements::terminal::session::{Connected, SessionIo};
use crate::panes::{PaneEnv, PaneFacts, PaneLink, TestPanes};
use crate::theme::window::Translucency;
use crate::views::session_view::SessionConnector;

const FRAME: Duration = Duration::from_millis(16);

struct NullIo;

impl SessionIo for NullIo {
    fn input(&self, _: Vec<u8>) {}
    fn paste(&self, _: String, _: bool) {}
    fn resize(&self, _: Size) {}
}

type Streams = Arc<Mutex<Vec<UnboundedSender<SessionEvent>>>>;

/// Panes whose programs print what the bench sends.
struct Shells(Streams);

impl PaneEnv for Shells {
    fn facts(&self, _: &str) -> Result<PaneFacts, String> {
        Ok(PaneFacts {
            menu: MenuFacts {
                has_project: true,
                shell: Some("zsh".into()),
                editor: EditorFact { detail: "Vim".into(), available: Availability::Ready },
                runners: Vec::new(),
                agents: Vec::new(),
            },
            home: "/Users/me".into(),
            checkout: Some("/Users/me/src/demo".into()),
        })
    }

    fn workspace_place(&self, _: &str, ws: &str) -> Result<WorkspacePlace, String> {
        Ok(WorkspacePlace { dir: format!("/Users/me/src/demo/{ws}").into(), machine: None })
    }

    fn machine_host(&self, _: &str, _: &str) -> Option<String> {
        None
    }

    fn link(&self, _: &str, _: &PaneId, _: &PaneLaunch, _: GridSize, _: bool) -> PaneLink {
        PaneLink {
            connector: Arc::new(Shells(self.0.clone())),
            end: Arc::new(|| Ok(())),
            end_in_background: false,
        }
    }

    fn probe(&self, _: &str, _: &PaneId, _: Option<&str>) -> Result<crate::panes::store::Found, String> {
        Err("the bench restores no panes".into())
    }

    fn activity(&self, _: &str, _: &PaneId, _: Option<&str>) -> PaneActivity {
        PaneActivity::Unknown
    }

    fn layout_path(&self, _: &shelbi_app::source::ProjectKey) -> Option<PathBuf> {
        None
    }
}

impl SessionConnector for Shells {
    fn connect(&self, _: &str, _: &SessionRef, _: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let (tx, rx) = unbounded();
        self.0.lock().unwrap().push(tx);
        Ok(Connected {
            link: Box::new(NullIo),
            events: rx,
            size: Size::new(80, 60),
            name: "bench/pane".into(),
            cwd: None,
            runner: None,
        })
    }
}

/// `lines` lines of a busy agent's output, from number `n`.
fn output(n: usize, lines: usize) -> Vec<u8> {
    (n..n + lines)
        .map(|n| match n % 3 {
            0 => format!("\x1b[38;5;208m⏺\x1b[0m Reading \x1b[1msrc/cache/warm_{n}.rs\x1b[0m to check the boot path\r\n"),
            1 => format!("  \x1b[32m+\x1b[0m  cache::warm(&config, Shard::new({n}))?;  \x1b[2m// keep it fast\x1b[0m\r\n"),
            _ => format!("\x1b[48;5;236m  {n} matches across \x1b[4m{}\x1b[24m files  \x1b[0m read once each\r\n", n % 97),
        })
        .collect::<String>()
        .into_bytes()
}

struct Bench {
    cx: VisualTestAppContext,
    handle: WindowHandle<ShelbiWindow>,
    now: Rc<Cell<Instant>>,
    streams: Streams,
    lines: usize,
    printed: usize,
}

impl Bench {
    /// Both programs print, then the next frame is drawn: its time.
    fn frame(&mut self) -> Duration {
        let data = output(self.printed, self.lines);
        self.printed += self.lines;
        for tx in self.streams.lock().unwrap().iter() {
            let _ = tx.unbounded_send(SessionEvent::Output { seq: self.printed as u64, data: data.clone() });
        }
        self.cx.run_until_parked();
        self.now.set(self.now.get() + FRAME);
        let window: AnyWindowHandle = self.handle.into();
        let start = Instant::now();
        self.cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
        start.elapsed()
    }

    fn pane(&mut self, cmd: PaneCommand) {
        self.handle.update(&mut self.cx, |w, window, cx| w.run_pane_command(cmd, window, cx)).unwrap();
    }

    fn sliding(&mut self) -> bool {
        self.handle.update(&mut self.cx, |w, _, _| w.bench_card_slides()).unwrap()
    }

    /// Split down from the focused pane and run a shell in the new one.
    fn shell(&mut self, how: PaneCommand) {
        self.pane(how);
        for _ in 0..60 {
            self.frame();
        }
        self.handle.update(&mut self.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx)).unwrap();
        for _ in 0..60 {
            self.frame();
        }
    }
}

fn report(label: &str, frames: &mut [Duration]) {
    frames.sort();
    let at = |p: usize| frames[(frames.len() - 1) * p / 100].as_secs_f64() * 1000.0;
    println!("{label:<8} {:>5} frames   p50 {:5.2}   p95 {:5.2}   p99 {:5.2}   max {:5.2} ms", frames.len(), at(50), at(95), at(99), at(100));
}

/// Run it and exit.
pub fn run(args: &[String]) -> ! {
    let (mut runs, mut lines, mut look) = (40usize, 4usize, Translucency::default());
    for pair in args.chunks(2) {
        let n: usize = pair.get(1).and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{} needs a number", pair[0]));
        match pair[0].as_str() {
            "--runs" => runs = n,
            "--lines" => lines = n,
            "--opacity" => look = Translucency::clamped(n as i32, look.blur.into()),
            "--blur" => look = Translucency::clamped(look.opacity.into(), n as i32),
            other => panic!("unknown option `{other}`"),
        }
    }
    let home = PathBuf::from(format!("/tmp/shbslide-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("create the sandbox home");
    // SAFETY: single-threaded here, before gpui or any reader thread starts.
    unsafe {
        std::env::set_var("SHELBI_HOME", &home);
        for var in ["SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR", "SHELBI_PROJECT"] {
            std::env::remove_var(var);
        }
    }
    let streams = Streams::default();
    let platform = gpui_platform::current_platform(false);
    let mut cx = VisualTestAppContext::with_asset_source(platform, Arc::new(crate::assets::Assets));
    let env = Shells(streams.clone());
    cx.update(|cx| {
        crate::visual_theme::install_theme(cx);
        crate::theme::window::set(look, cx);
        crate::assets::load_fonts(cx);
        crate::elements::terminal::TerminalSettings::init(cx);
        cx.set_global(TestPanes(Arc::new(env)));
    });
    let (review, workspace) = crate::bench_push::fake_deps(Duration::ZERO, 1);
    let mut model = SidebarModel::skeleton("bench");
    model.board_loading = false;
    let now = Rc::new(Cell::new(Instant::now()));
    let clock = now.clone();
    let handle = cx
        .open_offscreen_window(size(px(1600.0), px(1000.0)), move |window, cx| {
            cx.new(|cx| {
                let mut w = ShelbiWindow::offscreen("bench", model, review, Rc::new(move || clock.get()), window, cx);
                w.bench_workspace_deps(workspace);
                w
            })
        })
        .expect("open the offscreen window");
    let mut b = Bench { cx, handle, now, streams, lines, printed: 0 };
    b.frame();
    b.shell(PaneCommand::SplitRight);
    b.shell(PaneCommand::SplitDown);
    assert_eq!(b.streams.lock().unwrap().len(), 2, "two shells are running");

    let (mut slide, mut rest) = (Vec::new(), Vec::new());
    for run in 0..runs {
        b.pane(PaneCommand::Focus(if run % 2 == 0 { Direction::Up } else { Direction::Down }));
        // The first frame sends the card off.
        let mut frames = vec![b.frame()];
        while b.sliding() {
            frames.push(b.frame());
        }
        assert!(frames.len() > 5, "the card slid");
        rest.extend((0..frames.len()).map(|_| b.frame()));
        slide.append(&mut frames);
    }
    println!("bench-slide: {runs} slides between two terminals printing {lines} lines a frame");
    report("at rest", &mut rest);
    report("sliding", &mut slide);
    let _ = std::fs::remove_dir_all(&home);
    std::process::exit(0)
}
