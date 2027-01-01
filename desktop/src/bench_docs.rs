//! `shelbi-desktop --bench-docs` (feature `visual-check`): time the document
//! editor's frames on documents of about 100, 1,800 and 5,000 lines
//! (`long-docs-slow`).
//!
//! The real window shell ([`ShelbiWindow`]) offscreen at 1440x1024 with the
//! Documentation open over a fake hub, and real text shaping. The documents
//! are made up ([`sample`]). For each size:
//!
//! - `still`: a frame with nothing changed but the caret's blink;
//! - `scroll`: a wheel step of 60 points, from the top and back;
//! - `key top`, `key middle`, `key end`: a letter typed into a paragraph of
//!   the first, the middle and the last section.
//!
//! A frame's time is the event and the window's whole draw on the main
//! thread. Beside it go the editor's own share (layout, prepaint, paint) and
//! what it did (texts shaped, rows painted), which a busy machine can't
//! change.
//!
//! ```sh
//! cargo run --release --features visual-check -- --bench-docs [--steps 60] [--lines 5000] [--opacity 85 --blur 20]
//! ```

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    point, px, size, AnyWindowHandle, AppContext, Entity, EntityInputHandler, Modifiers, PlatformInput, ScrollDelta, ScrollWheelEvent,
    TouchPhase, VisualTestAppContext, WindowHandle,
};
use shelbi_app::markdown_edit::Doc;
use shelbi_app::nav::View;
use shelbi_app::view::SidebarModel;

use crate::app::{HostCall, ShelbiWindow};
use crate::theme::window::Translucency;
use crate::views::doc_editor::work::{self, Work};
use crate::views::doc_editor::{sample, DocEditor};
use crate::views::docs::{fake::ask_of, fake::FakeHub, DocsPorts};

const PROJECT: &str = "bench";
const WIDTH: f32 = 1440.0;
const HEIGHT: f32 = 1024.0;

struct Options {
    steps: usize,
    lines: Vec<usize>,
    look: Translucency,
}

fn parse(args: &[String]) -> Options {
    let mut o = Options { steps: 60, lines: Vec::new(), look: Translucency::default() };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut num = || -> usize { it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{a} needs a number")) };
        match a.as_str() {
            "--steps" => o.steps = num(),
            "--lines" => o.lines.push(num()),
            "--opacity" => o.look = Translucency::clamped(num() as i32, o.look.blur.into()),
            "--blur" => o.look = Translucency::clamped(o.look.opacity.into(), num() as i32),
            other => panic!("unknown option `{other}`"),
        }
    }
    if o.lines.is_empty() {
        o.lines = vec![100, 1800, 5000];
    }
    o
}

fn write_fixtures(home: &Path, sections: usize) {
    let projects = home.join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::create_dir_all(home.join("docs")).unwrap();
    for n in 1..=sections {
        let shade = (n * 40 % 200) as u8;
        let picture = image::RgbaImage::from_pixel(320, 100, image::Rgba([80, shade, 200, 255]));
        picture.save(home.join("docs").join(sample::image(n))).unwrap();
    }
    std::fs::write(
        projects.join(format!("{PROJECT}.yaml")),
        format!(
            "name: Bench\nrepo: ''\ndefault_branch: main\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\nagents:\n  developer:\n    runner: claude\nmachines:\n  - name: hub\n    kind: local\n    work_dir: {}\nworkspaces:\n  - name: alpha\n    machine: hub\n",
            home.join("work").display()
        ),
    )
    .unwrap();
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn mid(mut of: Vec<Duration>) -> f64 {
    of.sort();
    of.get(of.len() / 2).map_or(0.0, |d| ms(*d))
}

/// One kind of frame, timed again and again.
#[derive(Default)]
struct Sweep {
    frames: Vec<Duration>,
    parts: [Vec<Duration>; 3],
    /// The most any one frame did.
    most: Work,
}

impl Sweep {
    fn report(&self, lines: usize, label: &str) {
        let mut sorted = self.frames.clone();
        sorted.sort();
        let at = |p: f64| ms(sorted[((sorted.len() - 1) as f64 * p).round() as usize]);
        println!(
            "{:>6} {:<11} {:>8.2} {:>8.2} {:>8.2} {:>8.2} {:>8.2} {:>8.2} {:>8} {:>8} {:>8}",
            lines,
            label,
            at(0.0),
            at(0.5),
            at(0.9),
            mid(self.parts[0].clone()),
            mid(self.parts[1].clone()),
            mid(self.parts[2].clone()),
            self.most.shaped,
            self.most.painted,
            self.most.laid_out,
        );
    }
}

struct Bench {
    cx: VisualTestAppContext,
    handle: WindowHandle<ShelbiWindow>,
}

impl Bench {
    fn window(&self) -> AnyWindowHandle {
        self.handle.into()
    }

    fn draw(&mut self) {
        self.cx.update_window(self.window(), |_, window, cx| window.draw(cx).clear(cx)).unwrap();
    }

    /// Draw until nothing is left to follow a frame.
    fn settle(&mut self) {
        for _ in 0..4 {
            self.cx.run_until_parked();
            self.draw();
        }
    }

    /// `n` frames, each after what `f` does.
    fn sweep(&mut self, n: usize, mut f: impl FnMut(&mut Self, usize)) -> Sweep {
        let mut out = Sweep::default();
        for i in 0..n {
            work::take();
            work::take_spent();
            let start = Instant::now();
            f(self, i);
            self.draw();
            out.frames.push(start.elapsed());
            for (part, spent) in out.parts.iter_mut().zip(work::take_spent()) {
                part.push(spent);
            }
            let did = work::take();
            out.most.shaped = out.most.shaped.max(did.shaped);
            out.most.painted = out.most.painted.max(did.painted);
            out.most.laid_out = out.most.laid_out.max(did.laid_out);
        }
        out
    }

    fn wheel(&mut self, dy: f32, phase: TouchPhase) {
        let event = PlatformInput::ScrollWheel(ScrollWheelEvent {
            position: point(px(WIDTH * 0.6), px(HEIGHT * 0.6)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(dy))),
            modifiers: Modifiers::default(),
            touch_phase: phase,
        });
        self.cx.update_window(self.window(), |_, window, cx| window.dispatch_event(event, cx)).unwrap();
    }

    fn with_editor(&mut self, editor: &Entity<DocEditor>, f: impl FnOnce(&mut DocEditor, &mut gpui::Window, &mut gpui::Context<DocEditor>)) {
        self.cx.update_window(self.window(), |_, window, cx| editor.update(cx, |e, cx| f(e, window, cx))).unwrap();
    }
}

/// Run it and exit.
pub fn run(args: &[String]) -> ! {
    let opts = parse(args);
    let home = PathBuf::from(format!("/tmp/shbdocs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("create the sandbox home");
    // SAFETY: single-threaded here, before gpui or any reader thread starts.
    unsafe {
        std::env::set_var("SHELBI_HOME", &home);
        for name in ["SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR", "SHELBI_PROJECT"] {
            std::env::remove_var(name);
        }
    }
    write_fixtures(&home, opts.lines.iter().map(|&l| sample::sections(l)).max().unwrap_or(1));

    let mut hub = FakeHub::sample();
    if let Some(status) = hub.status.as_mut() {
        status.root = home.join("docs").display().to_string();
    }
    let path = |lines: usize| format!("long-{lines}.md");
    for &lines in &opts.lines {
        hub.entries.insert(path(lines), (false, format!("Long {lines}"), sample::document(lines)));
    }
    let hub = Arc::new(Mutex::new(hub));

    let platform = gpui_platform::current_platform(false);
    let mut cx = VisualTestAppContext::with_asset_source(platform, Arc::new(crate::assets::Assets));
    cx.update(|cx| {
        crate::visual_theme::install_theme(cx);
        crate::theme::window::set(opts.look, cx);
        crate::assets::load_fonts(cx);
        crate::elements::terminal::TerminalSettings::init(cx);
        cx.set_global(DocsPorts { ask: ask_of(&hub), store: shelbi_app::settings::store::Disk::store(PROJECT) });
    });
    let (review, workspace) = crate::bench_push::fake_deps(Duration::ZERO, 1);
    let mut model = SidebarModel::skeleton(PROJECT);
    model.board_loading = false;
    let handle = cx
        .open_offscreen_window(size(px(WIDTH), px(HEIGHT)), move |window, cx| {
            cx.new(|cx| {
                let mut w = ShelbiWindow::offscreen(PROJECT, model, review, Rc::new(Instant::now), window, cx);
                w.bench_workspace_deps(workspace);
                w
            })
        })
        .expect("open the offscreen window");
    handle.update(&mut cx, |w, window, cx| w.bench_perform(HostCall::ShowView(View::Docs), window, cx)).unwrap();
    let mut b = Bench { cx, handle };
    b.settle();
    let docs = b.handle.update(&mut b.cx, |w, _, _| w.offscreen_docs()).unwrap().expect("the Documentation");

    println!(
        "{:>6} {:<11} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}",
        "lines", "frame (ms)", "min", "p50", "p90", "layout", "prepaint", "paint", "shaped", "painted", "laid out"
    );
    for &lines in &opts.lines {
        let text = sample::document(lines);
        let parses = (0..20)
            .map(|_| {
                let start = Instant::now();
                std::hint::black_box(Doc::parse(&text));
                start.elapsed()
            })
            .collect();

        let start = Instant::now();
        b.cx.update_window(b.window(), |_, window, cx| docs.update(cx, |v, cx| v.reveal(&path(lines), window, cx))).unwrap();
        let editor = loop {
            b.settle();
            if let Some(editor) = docs.read_with(&b.cx, |v, _| v.doc_editor()) {
                break editor;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "the document never opened");
            std::thread::sleep(Duration::from_millis(10));
        };
        // The pictures load on other threads.
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(20));
            b.settle();
        }
        b.with_editor(&editor, |e, window, cx| e.focus_at(false, window, cx));
        b.settle();
        println!("{:>6} {:<11} {:>17.2}", text.lines().count(), "parse", mid(parses));
        let lines = text.lines().count();

        b.sweep(opts.steps, |b, _| b.with_editor(&editor, |_, _, cx| cx.notify())).report(lines, "still");

        let half = opts.steps / 2;
        b.sweep(half * 2, |b, i| {
            let phase = if i == 0 { TouchPhase::Started } else { TouchPhase::Moved };
            b.wheel(if i < half { -60.0 } else { 60.0 }, phase);
        })
        .report(lines, "scroll");
        b.wheel(0.0, TouchPhase::Ended);

        let starts: Vec<usize> = text.match_indices(" starts with a paragraph").map(|(at, _)| at).collect();
        for (label, at) in [("key top", starts[0]), ("key middle", starts[starts.len() / 2]), ("key end", starts[starts.len() - 1])] {
            b.with_editor(&editor, |e, window, cx| e.go_to(at, window, cx));
            b.settle();
            b.sweep(opts.steps, |b, _| b.with_editor(&editor, |e, window, cx| e.replace_text_in_range(None, "x", window, cx)))
                .report(lines, label);
            // Take them out again, so the next place is where it was.
            for _ in 0..opts.steps {
                let window = b.window();
                b.cx.dispatch_keystroke(window, gpui::Keystroke::parse("backspace").unwrap());
            }
            b.settle();
        }
    }
    let _ = std::fs::remove_dir_all(&home);
    std::process::exit(0)
}
