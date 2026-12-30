//! The terminal-view widget: paints a session's client-side emulator
//! ([`shelbi_term::view::TerminalView`]) into a sub-rectangle of the shell and
//! encodes local key / mouse / paste / focus events into the bytes the bound
//! session consumes.
//!
//! This mirrors the single-session `shelbi session attach` client
//! (`shelbi-cli/src/commands/session_attach.rs`): the same emulator, the same
//! cell → ratatui style mapping, the same `TerminalView::placement` clip/letterbox, and
//! the same input encoding. The difference is that here the view lives in the
//! shell's main area beside a sidebar rather than owning the whole screen, and
//! the color mapping gains a truecolor → 256 downgrade for terminals (or outer
//! multiplexers) that do not carry 24-bit color (plan, "Running inside tmux or
//! Screen"). The two could later share one widget; they are kept separate for
//! now to avoid churn on the in-review attach client.

use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::{Color as VtColor, NamedColor};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton as CtMouseButton,
    MouseEvent as CtMouseEvent, MouseEventKind,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color as RatColor, Modifier, Style};

use shelbi_app::clipboard::{PaneClipboard, READ_PROMPT};
use shelbi_client::SessionEvent;
use shelbi_term::gesture::MouseGesture;
use shelbi_term::input::{self, Key, Modifiers};
use shelbi_term::render::{display_char, CellAttrs, Underline};
use shelbi_term::selection;
use shelbi_term::view::TerminalView;
use shelbi_term::Size;

use crate::theme::TerminalPaint;

use crate::theme::rgb_to_xterm256;

/// What a mouse event over the pane resolved to. The gesture rules (a drag
/// selects, a click reaches the program, Shift and Alt override) are
/// `shelbi-term`'s, shared with the desktop app.
pub use shelbi_term::gesture::MouseOutcome;

/// One session rendered into the main area.
pub struct TerminalPane {
    view: TerminalView,
    /// The session's own size (what the PTY is currently locked to). The pane
    /// clips or letterboxes this into whatever area it is drawn in.
    session_size: Size,
    /// A pending terminal bell to ring on the next frame.
    pub bell: bool,
    /// Set once the session's child has exited.
    pub exited: Option<shelbi_proto::Exited>,
    /// Lifecycle of the current mouse gesture (selection vs. click).
    gesture: MouseGesture,
    /// What the session's programs ask of the clipboard.
    pub clipboard: PaneClipboard,
}

impl TerminalPane {
    pub fn new(session_size: Size) -> Self {
        Self {
            view: TerminalView::new(session_size),
            session_size,
            bell: false,
            exited: None,
            gesture: MouseGesture::default(),
            clipboard: PaneClipboard::default(),
        }
    }

    /// A pane with no session behind it, showing `bytes` fed to a fresh
    /// `size` emulator (Settings ▸ Terminal's preview): drawn by the same
    /// [`TerminalPane::render`] as a live session.
    pub(crate) fn canned(size: Size, bytes: &[u8]) -> Self {
        let mut pane = Self::new(size);
        pane.view.feed(bytes);
        pane
    }

    /// The session's current grid size (what the PTY is locked to). Used by
    /// tests to assert the pane reflowed to a requested viewport size.
    #[cfg(test)]
    pub(crate) fn session_size(&self) -> Size {
        self.session_size
    }

    /// The last `n` non-empty lines on screen, oldest first: what a split
    /// pane's ended card shows of a program that exited while watched.
    pub fn last_lines(&self, n: usize) -> Vec<String> {
        let mut rows: Vec<String> = self
            .view
            .screen_text()
            .rows
            .into_iter()
            .map(|r| r.trim_end().to_string())
            .filter(|r| !r.trim().is_empty())
            .collect();
        let skip = rows.len().saturating_sub(n);
        rows.drain(..skip);
        rows
    }

    /// Whether the program is on the alternate screen (an editor, a pager, a
    /// full-screen tool): a split pane's shell is busy then.
    pub fn on_alt_screen(&self) -> bool {
        self.view.emulator().on_alt_screen()
    }

    /// Whether the session has put anything on the terminal yet.
    pub fn has_drawn(&self) -> bool {
        self.view.emulator().has_content()
    }

    /// True while the view is scrolled up into scrollback (or searching), i.e.
    /// Shelbi — not the agent — owns navigation keys.
    pub fn in_scrollback(&self) -> bool {
        self.view.scroll_offset() > 0 || self.view.search_current().is_some()
    }

    /// Apply one session event. Returns `true` if the screen changed.
    pub fn apply_event(&mut self, ev: SessionEvent) -> bool {
        match ev {
            SessionEvent::Resync { replay, .. } => {
                self.view.feed(&replay);
                true
            }
            SessionEvent::Output { data, .. } => {
                self.view.feed(&data);
                true
            }
            SessionEvent::Resized { cols, rows, .. } | SessionEvent::SizeChanged { cols, rows } => {
                self.session_size = Size::new(cols.max(1), rows.max(1));
                self.view.resize(self.session_size);
                true
            }
            // A pane here has no title to show it in.
            SessionEvent::Title(_) | SessionEvent::Foreground(_) => false,
            SessionEvent::Bell => {
                self.bell = true;
                false
            }
            // Settled right after the pump, where it is known whether the user
            // is in this pane (`SessionManager::settle_clipboard`).
            SessionEvent::ClipboardRequest(request) => {
                self.clipboard.requested(request);
                false
            }
            SessionEvent::ClipboardCancel(id) => self.clipboard.cancelled(id),
            SessionEvent::Exited(e) => {
                self.exited = Some(e);
                // Whoever asked is gone with it.
                self.clipboard = PaneClipboard::default();
                true
            }
        }
    }

    /// Derive the key-encoding modes from the emulator's current terminal mode.
    pub fn key_encoding(&self) -> input::KeyEncoding {
        self.view.emulator().key_encoding()
    }

    /// Encode a key press into PTY bytes, snapping the view back to the live
    /// bottom first. Returns `None` for keys outside the emulator's vocabulary.
    pub fn encode_key(&mut self, k: &KeyEvent) -> Option<Vec<u8>> {
        let (key, mods) = map_key(k)?;
        let enc = self.key_encoding();
        let bytes = input::encode_key(key, mods, enc);
        if bytes.is_empty() {
            return None;
        }
        self.view.on_user_input();
        // A key sent to the session dismisses any lingering selection highlight
        // (one of the three things that end it; the others are the next click
        // and new output). Copy chords never reach here — the shell consumes
        // them before forwarding (see `is_copy_key`).
        self.view.clear_selection();
        Some(bytes)
    }

    /// The current non-empty selection as text, for an explicit copy (Cmd+C /
    /// Ctrl+Shift+C). `None` when there is no selection, or it is empty (a bare
    /// click), so the copy chord is a harmless no-op rather than clobbering the
    /// clipboard with an empty string.
    pub fn selection_copy(&self) -> Option<String> {
        if self.view.selection().is_none_or(|s| s.is_empty()) {
            return None;
        }
        self.view.selection_text().filter(|t| !t.is_empty())
    }

    pub fn encode_focus(&self, focused: bool) -> Option<Vec<u8>> {
        input::encode_focus(focused, self.view.emulator().focus_reporting())
    }

    /// Scroll Shelbi's scrollback (a no-op on the alternate screen, enforced by
    /// `TerminalView`).
    pub fn scroll_up(&mut self, lines: usize) {
        self.view.scroll_up(lines);
    }
    pub fn scroll_down(&mut self, lines: usize) {
        self.view.scroll_down(lines);
    }
    pub fn scroll_to_bottom(&mut self) {
        self.view.scroll_to_bottom();
    }

    /// Start (or refine) a literal search across scrollback, from the newest
    /// match on screen. Returns the match count.
    pub fn search(&mut self, query: &str) -> usize {
        self.view.start_search(query, true)
    }
    /// The next match back into history (`n`), wrapping to the newest. The
    /// shared stepping the desktop binds to Enter.
    pub fn search_older(&mut self) {
        self.view.search_prev();
    }
    /// The next match toward the live bottom (`N`), wrapping to the oldest.
    pub fn search_newer(&mut self) {
        self.view.search_next();
    }
    pub fn clear_search(&mut self) {
        self.view.clear_search();
    }

    /// Handle a mouse event whose coordinates are already pane-relative
    /// (0-based, column/row inside the draw area). `viewer` is the size of that
    /// draw area. The session's grid (sized to the most-recently-active client,
    /// which may not be us) is letterboxed or clipped into `viewer`, and that
    /// same placement translates the click back to a session cell, so a click
    /// in the letterbox margin or outside a clipped window maps to nothing. The
    /// gesture rules live in [`shelbi_term::gesture`].
    pub fn on_mouse(
        &mut self,
        m: &CtMouseEvent,
        pane_col: u16,
        pane_row: u16,
        viewer: Size,
    ) -> MouseOutcome {
        let Some(ev) = map_mouse(m, pane_col, pane_row) else {
            return MouseOutcome::Ignored;
        };
        let placement = self.view.placement(self.session_size, viewer);
        self.gesture.handle(&mut self.view, &ev, &placement)
    }

    /// Paint the pane into `area`, clipping or letterboxing the session grid.
    /// Returns the viewer cursor position when it is visible.
    pub fn render(&self, buf: &mut Buffer, area: Rect, truecolor: bool) -> Option<(u16, u16)> {
        let cursor = render_grid(buf, area, &self.view, self.session_size, truecolor);
        if !self.clipboard.asking() {
            return cursor;
        }
        let prompt = render_read_prompt(buf, area);
        cursor.filter(|(_, y)| *y < prompt.top())
    }
}

/// The question a program's read of the clipboard waits on, over the bottom
/// rows of `area`. Returns the rows it took.
fn render_read_prompt(buf: &mut Buffer, area: Rect) -> Rect {
    let style = Style::default().add_modifier(Modifier::REVERSED);
    let text = format!("{READ_PROMPT} Paste here to allow it, Esc to deny.");
    let lines = crate::linear_rows::wrap(&text, usize::from(area.width.saturating_sub(2)).max(1));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX).min(area.height);
    let rows = Rect { y: area.bottom() - height, height, ..area };
    for (y, line) in (rows.top()..rows.bottom()).zip(&lines) {
        for x in rows.left()..rows.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.reset();
                cell.set_style(style);
            }
        }
        buf.set_stringn(rows.x + 1, y, line, usize::from(rows.width.saturating_sub(1)), style);
    }
    rows
}

/// Paint the session's visible grid into `buf` over `area`.
fn render_grid(
    buf: &mut Buffer,
    area: Rect,
    view: &TerminalView,
    session_size: Size,
    truecolor: bool,
) -> Option<(u16, u16)> {
    let viewer = Size::new(area.width, area.height);
    let placement = view.placement(session_size, viewer);
    // Blank the whole area first: letterbox margins and any stale cells.
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.reset();
            }
        }
    }

    // A palette theme paints the session in its own colors (its 16, its
    // background and foreground, its selection); Roadster leaves them to the
    // terminal.
    let theme = crate::theme::installed().frame().map(|f| f.terminal);

    let emu = view.emulator();
    let grid = emu.grid();
    let offset = emu.display_offset() as i32;
    // The selection's grid-line coordinates line up with `display_iter`'s point
    // lines (both are screen-relative: line 0 is the top of the visible grid),
    // so a cell is highlighted exactly when the selection contains its point.
    let selection = view.selection();

    for indexed in grid.display_iter() {
        let srow = indexed.point.line.0 + offset;
        if srow < 0 {
            continue;
        }
        // Outside a clipped window (which keeps the bottom of a taller
        // session's content in view, not its top).
        let Some((vcol, vrow)) = placement.session_to_viewer(indexed.point.column.0 as u16, srow as u16)
        else {
            continue;
        };
        let (vx, vy) = (area.left() + vcol, area.top() + vrow);
        let Some(out) = buf.cell_mut((vx, vy)) else {
            continue;
        };
        let cell = indexed.cell;
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            out.set_symbol("");
            continue;
        }
        // A control character (the `'\t'` a tab leaves in its first cell)
        // panics ratatui's width check in debug builds and shifts the row on
        // the real terminal; it paints as a blank.
        out.set_char(display_char(cell.c));
        let mut style = cell_style(cell, truecolor, theme.as_ref());
        if selection
            .is_some_and(|s| s.contains(indexed.point.line.0, indexed.point.column.0 as u16))
        {
            style = match &theme {
                // The theme's own selection colors.
                Some(t) => style.fg(t.selection_foreground).bg(t.selection_background),
                // Reverse video is the toolkit- and theme-independent
                // highlight (the same device the detach hint uses), so the
                // selection reads on any palette without choosing a
                // background color.
                None => style.add_modifier(Modifier::REVERSED),
            };
        }
        out.set_style(style);
    }

    if emu.mode().contains(TermMode::SHOW_CURSOR) {
        let cp = grid.cursor.point;
        let crow = cp.line.0 + offset;
        if crow >= 0 {
            if let Some((vcol, vrow)) = placement.session_to_viewer(cp.column.0 as u16, crow as u16) {
                return Some((area.left() + vcol, area.top() + vrow));
            }
        }
    }
    None
}

/// Translate an alacritty cell into a ratatui style. When `truecolor` is false,
/// explicit RGB is quantized to the xterm-256 palette so the pane renders on a
/// terminal (or through an outer multiplexer) that cannot carry 24-bit color.
/// Under a palette theme (`theme`), the 16 named colors and the default
/// foreground and background are the theme's.
fn cell_style(cell: &Cell, truecolor: bool, theme: Option<&TerminalPaint>) -> Style {
    let conv = |c| match theme {
        Some(t) => themed_color(c, t, truecolor),
        None => conv_color(c, truecolor),
    };
    let (mut fg, mut bg) = (conv(cell.fg), conv(cell.bg));
    let a = CellAttrs::from_flags(cell.flags);
    if a.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let mut style = Style::default().fg(fg).bg(bg);
    if a.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if a.dim {
        style = style.add_modifier(Modifier::DIM);
    }
    if a.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if a.underline != Underline::None {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if a.hidden {
        style = style.add_modifier(Modifier::HIDDEN);
    }
    if a.strikethrough {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    style
}

fn conv_color(c: VtColor, truecolor: bool) -> RatColor {
    match c {
        VtColor::Named(n) => named_to_rat(n),
        VtColor::Indexed(i) => RatColor::Indexed(i),
        VtColor::Spec(rgb) => {
            if truecolor {
                RatColor::Rgb(rgb.r, rgb.g, rgb.b)
            } else {
                RatColor::Indexed(rgb_to_xterm256(rgb.r, rgb.g, rgb.b))
            }
        }
    }
}

/// A session color under a palette theme: the named and the first 16
/// indexed colors are the theme's, the default foreground and background
/// its own; the rest of the 256 and exact RGB are as the program asked.
fn themed_color(c: VtColor, t: &TerminalPaint, truecolor: bool) -> RatColor {
    use NamedColor::*;
    let ansi = |i: usize| t.ansi[i];
    match c {
        VtColor::Named(n) => match n {
            Black | DimBlack => ansi(0),
            Red | DimRed => ansi(1),
            Green | DimGreen => ansi(2),
            Yellow | DimYellow => ansi(3),
            Blue | DimBlue => ansi(4),
            Magenta | DimMagenta => ansi(5),
            Cyan | DimCyan => ansi(6),
            White | DimWhite => ansi(7),
            BrightBlack => ansi(8),
            BrightRed => ansi(9),
            BrightGreen => ansi(10),
            BrightYellow => ansi(11),
            BrightBlue => ansi(12),
            BrightMagenta => ansi(13),
            BrightCyan => ansi(14),
            BrightWhite => ansi(15),
            Background => t.background,
            Cursor => t.cursor,
            Foreground | BrightForeground | DimForeground => t.foreground,
        },
        VtColor::Indexed(i) if i < 16 => ansi(usize::from(i)),
        other => conv_color(other, truecolor),
    }
}

/// The sixteen ANSI colors as a session's cells draw them (regular 0 to 7,
/// then bright 8 to 15): the host terminal's own palette. Settings ▸
/// Terminal paints its swatches with these.
pub(crate) fn ansi_swatches() -> [RatColor; 16] {
    use NamedColor::*;
    [
        Black, Red, Green, Yellow, Blue, Magenta, Cyan, White,
        BrightBlack, BrightRed, BrightGreen, BrightYellow, BrightBlue, BrightMagenta, BrightCyan, BrightWhite,
    ]
    .map(named_to_rat)
}

fn named_to_rat(n: NamedColor) -> RatColor {
    use NamedColor::*;
    match n {
        Black | DimBlack => RatColor::Black,
        Red | DimRed => RatColor::Red,
        Green | DimGreen => RatColor::Green,
        Yellow | DimYellow => RatColor::Yellow,
        Blue | DimBlue => RatColor::Blue,
        Magenta | DimMagenta => RatColor::Magenta,
        Cyan | DimCyan => RatColor::Cyan,
        White | DimWhite => RatColor::Gray,
        BrightBlack => RatColor::DarkGray,
        BrightRed => RatColor::LightRed,
        BrightGreen => RatColor::LightGreen,
        BrightYellow => RatColor::LightYellow,
        BrightBlue => RatColor::LightBlue,
        BrightMagenta => RatColor::LightMagenta,
        BrightCyan => RatColor::LightCyan,
        BrightWhite => RatColor::White,
        Foreground | Background | Cursor | BrightForeground | DimForeground => RatColor::Reset,
    }
}

/// Map a crossterm key event to shelbi-term's neutral key + modifiers. Returns
/// `None` for keys the encoder has no representation for.
pub(crate) fn map_key(k: &KeyEvent) -> Option<(Key, Modifiers)> {
    let mut mods = Modifiers {
        shift: k.modifiers.contains(KeyModifiers::SHIFT),
        alt: k.modifiers.contains(KeyModifiers::ALT),
        ctrl: k.modifiers.contains(KeyModifiers::CONTROL),
        sup: k.modifiers.contains(KeyModifiers::SUPER),
    };
    let key = match k.code {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => {
            mods.shift = true;
            Key::Tab
        }
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Esc => Key::Escape,
        KeyCode::Delete => Key::Delete,
        KeyCode::Insert => Key::Insert,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::F(n) => Key::Function(n),
        _ => return None,
    };
    // A plain typed character already encodes its shift; a lone Shift modifier
    // would make the kitty encoder emit a modified key.
    if matches!(key, Key::Char(_)) && mods.shift && !mods.ctrl && !mods.alt && !mods.sup {
        mods.shift = false;
    }
    Some((key, mods))
}

fn map_mouse(m: &CtMouseEvent, col: u16, row: u16) -> Option<input::MouseEvent> {
    let mods = Modifiers {
        shift: m.modifiers.contains(KeyModifiers::SHIFT),
        alt: m.modifiers.contains(KeyModifiers::ALT),
        ctrl: m.modifiers.contains(KeyModifiers::CONTROL),
        sup: m.modifiers.contains(KeyModifiers::SUPER),
    };
    let btn = |b: CtMouseButton| match b {
        CtMouseButton::Left => input::MouseButton::Left,
        CtMouseButton::Middle => input::MouseButton::Middle,
        CtMouseButton::Right => input::MouseButton::Right,
    };
    let (action, button) = match m.kind {
        MouseEventKind::Down(b) => (input::MouseAction::Press, btn(b)),
        MouseEventKind::Up(b) => (input::MouseAction::Release, btn(b)),
        MouseEventKind::Drag(b) => (input::MouseAction::Drag, btn(b)),
        MouseEventKind::ScrollUp => (input::MouseAction::Press, input::MouseButton::WheelUp),
        MouseEventKind::ScrollDown => (input::MouseAction::Press, input::MouseButton::WheelDown),
        // Motion with no button: forwarded to a program in any-event tracking.
        MouseEventKind::Moved => (input::MouseAction::Move, input::MouseButton::Left),
        _ => return None,
    };
    Some(input::MouseEvent {
        action,
        button,
        col,
        row,
        mods,
    })
}

/// Whether a crossterm key event is Ctrl+Space, the one key the shell reserves
/// from the agent (it moves focus to the sidebar until overlays land).
pub(crate) fn is_focus_key(k: &KeyEvent) -> bool {
    k.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(k.code, KeyCode::Char(' ') | KeyCode::Char('@'))
}

/// Whether this key event should be acted on (a press/repeat, not a release).
pub(crate) fn is_actionable(k: &KeyEvent) -> bool {
    !matches!(k.kind, KeyEventKind::Release)
}

/// Whether `k` is a "copy the selection" chord: Cmd+C (macOS, when the terminal
/// passes `super+c` through rather than handling it itself) or the portable
/// Ctrl+Shift+C. A plain Ctrl+C (no Shift) is deliberately *not* matched, so an
/// interrupt still reaches the agent. The shell consumes a matched chord
/// whether or not a selection exists, so it never forwards a stray `c` /
/// Ctrl+C to the session.
pub(crate) fn is_copy_key(k: &KeyEvent) -> bool {
    if !matches!(k.code, KeyCode::Char('c') | KeyCode::Char('C')) {
        return false;
    }
    let m = k.modifiers;
    m.contains(KeyModifiers::SUPER)
        || (m.contains(KeyModifiers::CONTROL) && m.contains(KeyModifiers::SHIFT))
}

/// Build the OSC 52 copy sequence for `text`.
pub(crate) fn osc52(text: &str) -> Vec<u8> {
    selection::osc52_copy(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::Rgb;
    use crossterm::event::KeyModifiers as KM;

    #[test]
    fn truecolor_rgb_passes_through_but_quantizes_when_off() {
        let cell = Cell {
            c: 'x',
            fg: VtColor::Spec(Rgb { r: 10, g: 200, b: 30 }),
            bg: VtColor::Named(NamedColor::Background),
            flags: Flags::empty(),
            extra: None,
        };
        // Truecolor on: RGB is pinned exactly.
        let s = cell_style(&cell, true, None);
        assert_eq!(s.fg, Some(RatColor::Rgb(10, 200, 30)));
        // Truecolor off: downgraded to an xterm-256 index.
        let s = cell_style(&cell, false, None);
        match s.fg {
            Some(RatColor::Indexed(_)) => {}
            other => panic!("expected a 256-color index, got {other:?}"),
        }
    }

    #[test]
    fn rgb_to_256_hits_known_anchors() {
        assert_eq!(rgb_to_xterm256(0, 0, 0), 16, "pure black → cube origin");
        assert_eq!(rgb_to_xterm256(255, 255, 255), 231, "pure white → cube corner");
        assert_eq!(rgb_to_xterm256(255, 0, 0), 196, "pure red → cube red");
        // A mid gray prefers the grayscale ramp (232..=255), not the cube.
        let g = rgb_to_xterm256(128, 128, 128);
        assert!((232..=255).contains(&g), "mid gray uses the gray ramp, got {g}");
    }

    #[test]
    fn inverse_swaps_fg_and_bg() {
        let cell = Cell {
            c: 'x',
            fg: VtColor::Named(NamedColor::Red),
            bg: VtColor::Named(NamedColor::Blue),
            flags: Flags::INVERSE,
            extra: None,
        };
        let s = cell_style(&cell, true, None);
        assert_eq!(s.fg, Some(RatColor::Blue));
        assert_eq!(s.bg, Some(RatColor::Red));
    }

    /// Under a palette theme a session's named colors, its first 16
    /// indexed ones and its default colors are the theme's; RGB the program
    /// asked for stays as asked.
    #[test]
    fn a_palette_theme_paints_the_session_in_its_own_colors() {
        use shelbi_app::theme::{catalog, Appearance, ClientTheme, ThemeChoice};
        crate::theme::install(
            ClientTheme::default().with_slot(Appearance::Dark, ThemeChoice::parse("tokyo-night").unwrap()),
        );
        let t = crate::theme::installed().frame().expect("a palette paints its frame").terminal;
        let term = catalog::palette("tokyo-night").unwrap().terminal();
        let rgb = |c: shelbi_app::theme::Rgb| RatColor::Rgb(c.r, c.g, c.b);
        assert_eq!(t.ansi[1], rgb(term.ansi[1]));
        let cell = |fg, bg| Cell { c: 'x', fg, bg, flags: Flags::empty(), extra: None };
        let s = cell_style(&cell(VtColor::Named(NamedColor::Red), VtColor::Named(NamedColor::Background)), true, Some(&t));
        assert_eq!((s.fg, s.bg), (Some(rgb(term.ansi[1])), Some(rgb(term.background))));
        let s = cell_style(&cell(VtColor::Indexed(12), VtColor::Named(NamedColor::Foreground)), true, Some(&t));
        assert_eq!((s.fg, s.bg), (Some(rgb(term.ansi[12])), Some(rgb(term.foreground))));
        let asked = VtColor::Spec(Rgb { r: 10, g: 200, b: 30 });
        assert_eq!(cell_style(&cell(asked, VtColor::Indexed(200)), true, Some(&t)).fg, Some(RatColor::Rgb(10, 200, 30)));
        assert_eq!(cell_style(&cell(asked, VtColor::Indexed(200)), true, Some(&t)).bg, Some(RatColor::Indexed(200)));

        // A drawn pane's default background is the theme's.
        let mut pane = TerminalPane::new(Size::new(4, 1));
        pane.view.feed(b"ab");
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        pane.render(&mut buf, area, true);
        assert_eq!(buf[(0, 0)].bg, rgb(term.background), "the theme's background");
        crate::theme::uninstall_for_test();
        assert!(crate::theme::installed().frame().is_none(), "Roadster leaves the session to the terminal");
    }

    /// A tab leaves a literal `'\t'` in the cell where it starts. Copied into the ratatui
    /// buffer unfiltered, the flush panicked a debug build ("control character
    /// passed to cell_width without filtering") and, in a release build,
    /// reached the real terminal and shifted the rest of the row.
    #[test]
    fn control_characters_in_the_screen_paint_as_blanks_and_keep_the_row_aligned() {
        use alacritty_terminal::index::{Column, Line};
        use ratatui::{backend::TestBackend, Terminal};

        let size = Size::new(24, 3);
        let mut pane = TerminalPane::new(size);
        // A tab from column 0, two tabs after text, and BEL, BS and a UTF-8
        // C1 control (U+0085) between letters.
        pane.view.feed(b"a\tb\r\nname\tsize\tx\r\nq\x07r\x08s\xc2\x85t");
        let grid = pane.view.emulator().grid();
        assert_eq!(grid[Line(0)][Column(1)].c, '\t', "precondition: the cell holds the tab");

        // The real flush path: `draw` diffs the buffer and measures every
        // cell, which is where a control character panicked.
        let mut term = Terminal::new(TestBackend::new(size.cols, size.rows)).unwrap();
        term.draw(|f| {
            let area = f.area();
            pane.render(f.buffer_mut(), area, true);
        })
        .unwrap();
        let buf = term.backend().buffer();
        let row = |y: u16| (0..size.cols).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>();
        assert_eq!(row(0).trim_end(), "a       b", "the cell after the tab lands on column 8");
        assert_eq!(row(1).trim_end(), "name    size    x", "tabs after text stop at 8 and 16");
        assert_eq!(row(2).trim_end(), "qst", "BEL and BS act on the cursor; the C1 control leaves no cell");
        for y in 0..size.rows {
            for x in 0..size.cols {
                let sym = buf[(x, y)].symbol();
                assert!(!sym.chars().any(char::is_control), "control character at ({x},{y}): {sym:?}");
            }
        }
    }

    #[test]
    fn ctrl_space_is_the_reserved_focus_key() {
        assert!(is_focus_key(&KeyEvent::new(KeyCode::Char(' '), KM::CONTROL)));
        // Many terminals deliver Ctrl+Space as Ctrl+@ (NUL).
        assert!(is_focus_key(&KeyEvent::new(KeyCode::Char('@'), KM::CONTROL)));
        // A plain space, or Ctrl+other, is not the focus key — it reaches the agent.
        assert!(!is_focus_key(&KeyEvent::new(KeyCode::Char(' '), KM::NONE)));
        assert!(!is_focus_key(&KeyEvent::new(KeyCode::Char('a'), KM::CONTROL)));
    }

    #[test]
    fn shift_enter_encodes_through_kitty_when_the_session_requests_it() {
        // A fresh pane: feed the sequence that turns on the kitty keyboard
        // protocol (CSI > 1 u pushes a flags stack with DISAMBIGUATE set).
        let mut pane = TerminalPane::new(Size::new(20, 5));
        pane.view.feed(b"\x1b[>1u");
        let bytes = pane
            .encode_key(&KeyEvent::new(KeyCode::Enter, KM::SHIFT))
            .expect("Shift+Enter encodes to something");
        assert_eq!(bytes, b"\x1b[13;2u", "Shift+Enter rides the kitty CSU form");
    }

    #[test]
    fn plain_enter_is_a_carriage_return_without_kitty() {
        let mut pane = TerminalPane::new(Size::new(20, 5));
        let bytes = pane
            .encode_key(&KeyEvent::new(KeyCode::Enter, KM::NONE))
            .unwrap();
        assert_eq!(bytes, b"\r");
    }

    #[test]
    fn wheel_scrolls_scrollback_and_marks_handled() {
        let mut pane = TerminalPane::new(Size::new(10, 2));
        // Two screens of lines so there is history to scroll into.
        for i in 0..20 {
            pane.view.feed(format!("line{i}\r\n").as_bytes());
        }
        assert!(!pane.in_scrollback());
        let ev = CtMouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 0,
            row: 0,
            modifiers: KM::NONE,
        };
        match pane.on_mouse(&ev, 0, 0, Size::new(10, 2)) {
            MouseOutcome::Handled => {}
            _ => panic!("wheel without program reporting is Shelbi's scrollback"),
        }
        assert!(pane.in_scrollback(), "scrolled up into history");
    }

    /// Enable SGR mouse reporting in the pane's emulator (what a program such as
    /// an editor does when it wants the mouse).
    fn enable_sgr_mouse(pane: &mut TerminalPane) {
        // DECSET 1000 (report button events) + 1006 (SGR extended coordinates).
        pane.view.feed(b"\x1b[?1000h\x1b[?1006h");
    }

    fn mouse(kind: MouseEventKind, col: u16, row: u16, mods: KM) -> CtMouseEvent {
        CtMouseEvent { kind, column: col, row, modifiers: mods }
    }

    #[test]
    fn program_mouse_click_translates_through_a_letterbox() {
        // Session 80x24 shown in a 100x30 viewer: 10-col / 3-row letterbox
        // margins. A program-owned click at viewer cell (15, 5) maps to session
        // cell (5, 2) → SGR 1-based (6, 3). The press is buffered (we don't yet
        // know if it will become a drag); the release with no motion forwards
        // the click as a press immediately followed by a release.
        let mut pane = TerminalPane::new(Size::new(80, 24));
        enable_sgr_mouse(&mut pane);
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 15, 5, KM::NONE);
        assert!(
            matches!(pane.on_mouse(&down, 15, 5, Size::new(100, 30)), MouseOutcome::Handled),
            "the press is buffered until we know click-vs-drag"
        );
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 15, 5, KM::NONE);
        match pane.on_mouse(&up, 15, 5, Size::new(100, 30)) {
            MouseOutcome::Forward(bytes) => assert_eq!(bytes, b"\x1b[<0;6;3M\x1b[<0;6;3m".to_vec()),
            other => panic!("a program click forwards press+release on release, got {other:?}"),
        }
        // A click in the letterbox margin covers no session cell → nothing is
        // forwarded.
        let margin_down = mouse(MouseEventKind::Down(CtMouseButton::Left), 2, 5, KM::NONE);
        pane.on_mouse(&margin_down, 2, 5, Size::new(100, 30));
        let margin_up = mouse(MouseEventKind::Up(CtMouseButton::Left), 2, 5, KM::NONE);
        assert!(
            matches!(pane.on_mouse(&margin_up, 2, 5, Size::new(100, 30)), MouseOutcome::Ignored),
            "a click in the letterbox margin maps to no session cell"
        );
    }

    #[test]
    fn program_mouse_click_translates_through_a_clip() {
        // Session 120x40 clipped into an 80x24 viewer (a blank screen, so the
        // window keeps the top-left). The bottom-right visible cell (79, 23)
        // maps straight through; the click forwards on release.
        let mut pane = TerminalPane::new(Size::new(120, 40));
        enable_sgr_mouse(&mut pane);
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 79, 23, KM::NONE);
        assert!(matches!(
            pane.on_mouse(&down, 79, 23, Size::new(80, 24)),
            MouseOutcome::Handled
        ));
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 79, 23, KM::NONE);
        match pane.on_mouse(&up, 79, 23, Size::new(80, 24)) {
            MouseOutcome::Forward(bytes) => {
                assert_eq!(bytes, b"\x1b[<0;80;24M\x1b[<0;80;24m".to_vec())
            }
            other => panic!("a clipped-window click should forward, got {other:?}"),
        }
    }

    /// dt-terminal-bottom-clipped: a session sized by a taller client shows
    /// its bottom rows (an agent's prompt and status line) in a shorter pane,
    /// and a click on the pane's last row reaches the session's last row.
    #[test]
    fn a_clipped_taller_session_renders_and_maps_its_bottom_rows() {
        let mut pane = TerminalPane::new(Size::new(20, 40));
        enable_sgr_mouse(&mut pane);
        pane.view.feed(b"top\x1b[39;1H> prompt\r\nstatus line\x1b[39;3H");
        let area = Rect::new(0, 0, 20, 10);
        let mut buf = Buffer::empty(area);
        let cursor = pane.render(&mut buf, area, true);
        let row = |y: u16| (0..20).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>().trim_end().to_string();
        assert_eq!(row(8), "> prompt");
        assert_eq!(row(9), "status line");
        assert_eq!(cursor, Some((2, 8)));
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 9, KM::NONE);
        pane.on_mouse(&down, 0, 9, Size::new(20, 10));
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 0, 9, KM::NONE);
        match pane.on_mouse(&up, 0, 9, Size::new(20, 10)) {
            MouseOutcome::Forward(bytes) => assert_eq!(bytes, b"\x1b[<0;1;40M\x1b[<0;1;40m".to_vec()),
            other => panic!("the click forwards at the session's last row, got {other:?}"),
        }
    }

    #[test]
    fn plain_drag_selects_even_when_the_program_wants_the_mouse() {
        // The headline behavior: with the program reporting the mouse, a plain
        // (no-modifier) left drag is Shelbi's selection, never forwarded, and
        // the release copies.
        let mut pane = TerminalPane::new(Size::new(20, 3));
        enable_sgr_mouse(&mut pane);
        pane.view.feed(b"hello world");
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 0, KM::NONE);
        assert!(matches!(
            pane.on_mouse(&down, 0, 0, Size::new(20, 3)),
            MouseOutcome::Handled
        ));
        let drag = mouse(MouseEventKind::Drag(CtMouseButton::Left), 4, 0, KM::NONE);
        assert!(
            matches!(pane.on_mouse(&drag, 4, 0, Size::new(20, 3)), MouseOutcome::Handled),
            "a drag selects locally, never forwarded, even with program reporting on"
        );
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 4, 0, KM::NONE);
        match pane.on_mouse(&up, 4, 0, Size::new(20, 3)) {
            MouseOutcome::Copy(text) => assert_eq!(text, "hello"),
            other => panic!("a finished plain drag copies the selection, got {other:?}"),
        }
    }

    #[test]
    fn alt_drag_forwards_to_the_program() {
        // The escape hatch: Alt+drag hands the whole gesture to a reporting
        // program (press, motion, release all forwarded) and selects nothing.
        let mut pane = TerminalPane::new(Size::new(20, 3));
        enable_sgr_mouse(&mut pane);
        // Button-event tracking, as vim asks for: the drag's motion is
        // reported too (under click-only reporting it isn't).
        pane.view.feed(b"\x1b[?1002h");
        pane.view.feed(b"hello world");
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 0, KM::ALT);
        // Press: SGR button 0 + Alt bit (8) at 1-based (1,1).
        match pane.on_mouse(&down, 0, 0, Size::new(20, 3)) {
            MouseOutcome::Forward(bytes) => assert_eq!(bytes, b"\x1b[<8;1;1M".to_vec()),
            other => panic!("Alt+press forwards to the program, got {other:?}"),
        }
        let drag = mouse(MouseEventKind::Drag(CtMouseButton::Left), 4, 0, KM::ALT);
        match pane.on_mouse(&drag, 4, 0, Size::new(20, 3)) {
            // motion bit (32) + button 0 + Alt (8) = 40, at 1-based (5,1).
            MouseOutcome::Forward(bytes) => assert_eq!(bytes, b"\x1b[<40;5;1M".to_vec()),
            other => panic!("Alt+drag forwards to the program, got {other:?}"),
        }
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 4, 0, KM::ALT);
        assert!(
            matches!(pane.on_mouse(&up, 4, 0, Size::new(20, 3)), MouseOutcome::Forward(_)),
            "Alt+release forwards too"
        );
        assert!(
            pane.selection_copy().is_none(),
            "Alt+drag never builds a Shelbi selection"
        );
    }

    #[test]
    fn selection_persists_until_a_key_is_sent() {
        // After a drag-select the highlight stays (selection_copy still yields
        // the text) through a copy chord, and a key sent to the session clears
        // it.
        let mut pane = TerminalPane::new(Size::new(20, 3));
        pane.view.feed(b"hello world");
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 0, KM::NONE);
        pane.on_mouse(&down, 0, 0, Size::new(20, 3));
        let drag = mouse(MouseEventKind::Drag(CtMouseButton::Left), 4, 0, KM::NONE);
        pane.on_mouse(&drag, 4, 0, Size::new(20, 3));
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 4, 0, KM::NONE);
        assert!(matches!(pane.on_mouse(&up, 4, 0, Size::new(20, 3)), MouseOutcome::Copy(_)));
        // Highlight (and copyable text) survive the release.
        assert_eq!(pane.selection_copy().as_deref(), Some("hello"));
        // A key sent to the session dismisses it.
        pane.encode_key(&KeyEvent::new(KeyCode::Char('x'), KM::NONE));
        assert!(pane.selection_copy().is_none(), "a session keypress clears the selection");
    }

    #[test]
    fn a_new_click_clears_the_previous_highlight() {
        let mut pane = TerminalPane::new(Size::new(20, 3));
        pane.view.feed(b"hello world");
        // Select "hello".
        pane.on_mouse(&mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 0, KM::NONE), 0, 0, Size::new(20, 3));
        pane.on_mouse(&mouse(MouseEventKind::Drag(CtMouseButton::Left), 4, 0, KM::NONE), 4, 0, Size::new(20, 3));
        pane.on_mouse(&mouse(MouseEventKind::Up(CtMouseButton::Left), 4, 0, KM::NONE), 4, 0, Size::new(20, 3));
        assert!(pane.selection_copy().is_some());
        // A fresh press elsewhere clears the old highlight.
        pane.on_mouse(&mouse(MouseEventKind::Down(CtMouseButton::Left), 8, 0, KM::NONE), 8, 0, Size::new(20, 3));
        assert!(pane.selection_copy().is_none(), "a new click clears the highlight");
    }

    #[test]
    fn selected_cells_render_reversed() {
        let mut pane = TerminalPane::new(Size::new(20, 1));
        pane.view.feed(b"hello world");
        // Select "hello" (cols 0..=4).
        pane.on_mouse(&mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 0, KM::NONE), 0, 0, Size::new(20, 1));
        pane.on_mouse(&mouse(MouseEventKind::Drag(CtMouseButton::Left), 4, 0, KM::NONE), 4, 0, Size::new(20, 1));
        assert!(matches!(
            pane.on_mouse(&mouse(MouseEventKind::Up(CtMouseButton::Left), 4, 0, KM::NONE), 4, 0, Size::new(20, 1)),
            MouseOutcome::Copy(_)
        ));
        let area = Rect::new(0, 0, 20, 1);
        let mut buf = Buffer::empty(area);
        pane.render(&mut buf, area, true);
        let reversed = |x: u16| buf[(x, 0)].modifier.contains(Modifier::REVERSED);
        for x in 0..=4 {
            assert!(reversed(x), "selected cell {x} should be reverse-video");
        }
        assert!(!reversed(5), "the space after the selection is not highlighted");
        assert!(!reversed(6), "'w' past the selection is not highlighted");
    }

    #[test]
    fn copy_key_recognizes_cmd_c_and_ctrl_shift_c_only() {
        // Cmd+C (SUPER) and Ctrl+Shift+C are copy chords.
        assert!(is_copy_key(&KeyEvent::new(KeyCode::Char('c'), KM::SUPER)));
        assert!(is_copy_key(&KeyEvent::new(KeyCode::Char('c'), KM::CONTROL | KM::SHIFT)));
        assert!(is_copy_key(&KeyEvent::new(KeyCode::Char('C'), KM::CONTROL | KM::SHIFT)));
        // A bare Ctrl+C (interrupt) is NOT — it must still reach the agent.
        assert!(!is_copy_key(&KeyEvent::new(KeyCode::Char('c'), KM::CONTROL)));
        // A plain typed `c` is not a copy chord.
        assert!(!is_copy_key(&KeyEvent::new(KeyCode::Char('c'), KM::NONE)));
    }

    #[test]
    fn shift_drag_selects_in_shelbi_even_when_the_program_wants_the_mouse() {
        // The program enabled mouse reporting, but Shift+drag is always Shelbi's
        // (selection), never forwarded.
        let mut pane = TerminalPane::new(Size::new(20, 3));
        enable_sgr_mouse(&mut pane);
        pane.view.feed(b"hello world");
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 0, KM::SHIFT);
        assert!(
            matches!(pane.on_mouse(&down, 0, 0, Size::new(20, 3)), MouseOutcome::Handled),
            "Shift+press starts a Shelbi selection rather than forwarding to the program"
        );
        let drag = mouse(MouseEventKind::Drag(CtMouseButton::Left), 4, 0, KM::SHIFT);
        assert!(
            matches!(pane.on_mouse(&drag, 4, 0, Size::new(20, 3)), MouseOutcome::Handled),
            "Shift+drag extends the selection, never forwarded"
        );
        // Releasing completes the selection and hands back the copied text.
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 4, 0, KM::SHIFT);
        match pane.on_mouse(&up, 4, 0, Size::new(20, 3)) {
            MouseOutcome::Copy(text) => assert_eq!(text, "hello"),
            other => panic!("a finished Shift+drag should copy the selection, got {other:?}"),
        }
    }

    #[test]
    fn a_completed_selection_copies_the_expected_osc52_sequence() {
        // A plain drag (the program is not reporting the mouse) selects "hello"
        // and the release yields the OSC 52 copy sequence: ESC ] 52 ; c ;
        // base64("hello") ST.
        let mut pane = TerminalPane::new(Size::new(20, 3));
        pane.view.feed(b"hello world");
        let down = mouse(MouseEventKind::Down(CtMouseButton::Left), 0, 0, KM::NONE);
        pane.on_mouse(&down, 0, 0, Size::new(20, 3));
        let drag = mouse(MouseEventKind::Drag(CtMouseButton::Left), 4, 0, KM::NONE);
        pane.on_mouse(&drag, 4, 0, Size::new(20, 3));
        let up = mouse(MouseEventKind::Up(CtMouseButton::Left), 4, 0, KM::NONE);
        let text = match pane.on_mouse(&up, 4, 0, Size::new(20, 3)) {
            MouseOutcome::Copy(text) => text,
            other => panic!("a finished drag should copy, got {other:?}"),
        };
        assert_eq!(text, "hello");
        // base64("hello") == "aGVsbG8=".
        assert_eq!(osc52(&text), b"\x1b]52;c;aGVsbG8=\x1b\\".to_vec());
    }

    #[test]
    fn search_finds_text_in_scrollback() {
        let mut pane = TerminalPane::new(Size::new(20, 2));
        for i in 0..10 {
            pane.view.feed(format!("row {i} needle{i}\r\n").as_bytes());
        }
        let count = pane.search("needle");
        assert!(count >= 1, "found at least one match for a scrolled-off term");
        let newest = pane.view.search_current().expect("a current match");
        // `n` steps back into history, `N` returns.
        pane.search_older();
        assert!(pane.view.search_current().unwrap().line < newest.line);
        pane.search_newer();
        assert_eq!(pane.view.search_current(), Some(newest));
    }
}
