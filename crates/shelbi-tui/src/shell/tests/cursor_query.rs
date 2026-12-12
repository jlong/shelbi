//! A full repaint never asks the terminal where its cursor is
//! (`tui-cursor-query-exit`, Bombadil finding 3). ratatui's `Terminal::clear`
//! sends `CSI 6n` and waits up to 2 s for the answer; a terminal that never
//! gave one (a slow SSH link, an embedded terminal, a test harness) turned
//! every Ctrl+L, resize and focus regained into `Error: ... The cursor
//! position could not be read` and an exit.

use super::*;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::Size as TermSize;

/// A [`TestBackend`] behind a terminal that never answers a cursor-position
/// query: each one fails the way crossterm's timeout does, and is counted.
struct SilentCursorBackend {
    inner: TestBackend,
    queries: usize,
}

impl SilentCursorBackend {
    fn new(width: u16, height: u16) -> Self {
        Self { inner: TestBackend::new(width, height), queries: 0 }
    }
}

/// `TestBackend` can't fail; every error here is the cursor query's.
fn never(e: std::convert::Infallible) -> io::Error {
    match e {}
}

impl Backend for SilentCursorBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content).map_err(never)
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor().map_err(never)
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor().map_err(never)
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.queries += 1;
        Err(io::Error::other("The cursor position could not be read within a normal duration"))
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position).map_err(never)
    }
    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear().map_err(never)
    }
    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type).map_err(never)
    }
    fn size(&self) -> io::Result<TermSize> {
        self.inner.size().map_err(never)
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size().map_err(never)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush().map_err(never)
    }
}

/// Text written over the frame from outside it, which a full repaint wipes.
fn scribble(term: &mut Terminal<SilentCursorBackend>, y: u16, text: &str) {
    let cells: Vec<(u16, u16, Cell)> = text
        .chars()
        .enumerate()
        .map(|(x, ch)| {
            let mut cell = Cell::default();
            cell.set_char(ch);
            (x as u16, y, cell)
        })
        .collect();
    term.backend_mut()
        .inner
        .draw(cells.iter().map(|(x, y, c)| (*x, *y, c)))
        .unwrap();
}

fn screen_text(term: &Terminal<SilentCursorBackend>) -> String {
    let buf = term.backend().inner.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn a_full_repaint_survives_a_terminal_that_never_answers_cursor_queries() {
    let mut st = test_state();
    let mut term = Terminal::new(SilentCursorBackend::new(120, 30)).unwrap();
    draw_frame(&mut term, &mut st).unwrap();
    let stray = "stray text over the frame";

    let ctrl_l = Event::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));
    for (what, ev) in [
        ("Ctrl+L", ctrl_l),
        ("a resize", Event::Resize(120, 30)),
        ("focus regained", Event::FocusGained),
    ] {
        scribble(&mut term, 3, stray);
        st.client.focus_sidebar();
        st.handle_event(ev);
        assert!(st.full_redraw, "{what} asks for a full repaint");
        draw_frame(&mut term, &mut st).unwrap_or_else(|e| panic!("{what}'s repaint failed: {e}"));
        assert!(!screen_text(&term).contains(stray), "{what} still paints every cell again");
    }
    assert_eq!(term.backend().queries, 0, "no repaint asks where the cursor is");
}

/// The control: ratatui's own clear does ask, so the backend above would
/// have caught a `Terminal::clear` creeping back in.
#[test]
fn ratatuis_clear_asks_where_the_cursor_is() {
    let mut term = Terminal::new(SilentCursorBackend::new(20, 5)).unwrap();
    assert!(term.clear().is_err());
    assert_eq!(term.backend().queries, 1);
}
