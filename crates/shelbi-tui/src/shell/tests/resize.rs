//! A resize between the shell's layout and its draw never panics
//! (`tui-resize-panic`, Bombadil finding 1). Dragging a window edge sends a
//! burst of resizes; one landing after `draw_frame` read the size but before
//! `term.draw` autoresized left the old layout painting into a smaller buffer
//! (`index outside of buffer`, from the sidebar footer's buttons).

use super::*;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::Size as TermSize;
use std::cell::{Cell as StdCell, RefCell};

/// A [`TestBackend`] whose window changes size partway through a frame: its
/// first `before` size reads answer `from`, every later one `to`. The inner
/// backend follows the size last reported, so ratatui's own buffer and the
/// backend's always agree, the way a real terminal's do.
struct ResizingBackend {
    inner: RefCell<TestBackend>,
    from: TermSize,
    to: TermSize,
    before: usize,
    reads: StdCell<usize>,
}

impl ResizingBackend {
    fn new(from: (u16, u16), to: (u16, u16), before: usize) -> Self {
        Self {
            inner: RefCell::new(TestBackend::new(from.0, from.1)),
            from: TermSize::new(from.0, from.1),
            to: TermSize::new(to.0, to.1),
            before,
            reads: StdCell::new(0),
        }
    }

    /// The window as the terminal reports it now.
    fn current(&self) -> TermSize {
        if self.reads.get() < self.before {
            self.from
        } else {
            self.to
        }
    }

    /// The inner backend, at the size last reported.
    fn synced(&mut self) -> &mut TestBackend {
        let size = self.current();
        let inner = self.inner.get_mut();
        if inner.size().unwrap() != size {
            inner.resize(size.width, size.height);
        }
        inner
    }
}

impl Backend for ResizingBackend {
    type Error = std::convert::Infallible;

    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.synced().draw(content)
    }
    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.synced().hide_cursor()
    }
    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.synced().show_cursor()
    }
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        self.synced().get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.synced().set_cursor_position(position)
    }
    fn clear(&mut self) -> Result<(), Self::Error> {
        self.synced().clear()
    }
    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        self.synced().clear_region(clear_type)
    }
    fn size(&self) -> Result<TermSize, Self::Error> {
        let size = self.current();
        self.reads.set(self.reads.get() + 1);
        Ok(size)
    }
    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.synced().window_size()
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.synced().flush()
    }
}

/// The shell's state with the nav sidebar up, so its footer buttons (where
/// the panic was found) sit on the bottom rows.
fn sidebar_state() -> ShellState {
    let mut st = test_state();
    st.sidebar_model = Some(SidebarModel::skeleton("proj"));
    st
}

/// The window resizes at every point a frame can read its size: before the
/// layout, between the layout and the draw, and after the draw. Shrinking (a
/// stale layout would paint past the buffer) and growing both draw a whole
/// frame, laid out at the size it draws into.
#[test]
fn a_resize_between_layout_and_draw_never_panics() {
    let sizes = [((120, 40), (80, 24)), ((80, 24), (120, 40)), ((120, 40), (30, 6)), ((60, 20), (2, 1))];
    for (from, to) in sizes {
        for before in 0..=4 {
            let mut st = sidebar_state();
            let mut term = Terminal::new(ResizingBackend::new(from, from, 0)).unwrap();
            // A first frame at the old size, so the next one starts from it.
            draw_frame(&mut term, &mut st).unwrap();
            *term.backend_mut() = ResizingBackend::new(from, to, before);
            draw_frame(&mut term, &mut st)
                .unwrap_or_else(|e| panic!("{from:?} -> {to:?} after {before} reads: {e}"));
            // The input layout is the one drawn, inside the frame's area
            // (the size the draw read; a later read is the next frame's).
            let frame = term.get_frame().area();
            assert_eq!(st.full_area(), ShellLayout::new(frame, false, st.sidebar_width()).area);
            assert!(
                frame.contains(Position::new(st.full_area().right() - 1, st.full_area().bottom() - 1)),
                "{from:?} -> {to:?} after {before}: {:?} inside {frame:?}",
                st.full_area(),
            );
        }
    }
}

/// A burst of resizes, as dragging a window edge sends, each landing at a
/// different point in its frame.
#[test]
fn a_resize_burst_draws_every_frame() {
    let mut st = sidebar_state();
    let mut term = Terminal::new(ResizingBackend::new((100, 30), (100, 30), 0)).unwrap();
    draw_frame(&mut term, &mut st).unwrap();
    let mut last = (100u16, 30u16);
    for i in 0..400u16 {
        let next = (20 + (i * 37) % 160, 3 + (i * 11) % 60);
        *term.backend_mut() = ResizingBackend::new(last, next, (i % 3) as usize);
        draw_frame(&mut term, &mut st).unwrap();
        last = next;
    }
}

/// Catalog row 23: with four panes, the window resizes at every point a
/// frame can read its size, every frame. No panic, and every pane, divider
/// and band lands inside the frame it was drawn in, laid out once.
#[test]
fn resizing_every_frame_with_four_panes_never_panics() {
    use shelbi_app::panes::SplitDir;
    let mut st = sidebar_state();
    let mut term = Terminal::new(ResizingBackend::new((200, 60), (200, 60), 0)).unwrap();
    draw_frame(&mut term, &mut st).unwrap();
    for how in [SplitDir::Right, SplitDir::Down, SplitDir::Right] {
        st.panes.split(how, std::env::temp_dir()).unwrap();
        draw_frame(&mut term, &mut st).unwrap();
    }
    assert_eq!(st.panes.layout().len(), 4);
    let mut last = (200u16, 60u16);
    for i in 0..400u16 {
        let next = (1 + (i * 37) % 220, 1 + (i * 11) % 70);
        *term.backend_mut() = ResizingBackend::new(last, next, (i % 3) as usize);
        draw_frame(&mut term, &mut st).unwrap_or_else(|e| panic!("{last:?} -> {next:?}: {e}"));
        let frame = term.get_frame().area();
        let laid = st.panes.laid();
        let inside = |x: u16, y: u16, w: u16, h: u16| {
            w == 0 || h == 0 || (x + w <= frame.right() && y + h <= frame.bottom())
        };
        for (id, r) in &laid.solved.panes {
            assert!(inside(r.x, r.y, r.w, r.h), "{id:?} {r:?} outside {frame:?}");
        }
        for d in &laid.solved.dividers {
            assert!(inside(d.rect.x, d.rect.y, d.rect.w, d.rect.h), "{d:?} outside {frame:?}");
        }
        if let Some(band) = laid.band {
            assert!(inside(band.x, band.y, band.width, band.height), "{band:?} outside {frame:?}");
        }
        assert_eq!(st.panes.layout().len(), 4, "a resize never changes the layout");
        last = next;
    }
}
