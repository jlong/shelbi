//! conhost as the reference emulator for what Shelbi's emulator builds from
//! ConPTY's output (Windows only).
//!
//! ConPTY is a whole emulator: an app's output goes into conhost's own screen
//! buffer, and conhost re-sends the terminal a *redraw* of that buffer, sending
//! only the cells it thinks changed and moving the terminal's cursor relative
//! to where it thinks it left it. If conhost and `alacritty_terminal` ever
//! disagree about where a byte puts the cursor (a glyph's width, the wrap at
//! the last column), every later relative move lands one cell off, and the
//! cells it skips are never repainted: the "typed character drawn one column to
//! the left" glitch.
//!
//! So conhost's own buffer is the oracle. Each case re-runs this test binary as
//! the child of a real ConPTY (`oracle_child`, inert unless its env is set).
//! The child writes a script to its console, the way Node/libuv does
//! (`WriteConsoleW`, VT processing on), and then dumps conhost's screen buffer
//! and cursor to a file. The parent feeds everything ConPTY sent into the same
//! `alacritty_terminal` configuration a session uses and requires the two
//! screens and cursors to match.
#![cfg(windows)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};

const SCRIPT_ENV: &str = "SHELBI_ORACLE_SCRIPT";
const DUMP_ENV: &str = "SHELBI_ORACLE_DUMP";

/// Separates a script's frames: the child sleeps between them, so conhost
/// paints each as its own redraw rather than coalescing the lot.
const FRAME: char = '\u{1}';

/// A frame that begins with this asks the parent to resize the pseudoconsole
/// (the child names itself [`RESIZE_TITLE`] and waits for the resize).
const RESIZE: char = '\u{2}';
const RESIZE_TITLE: &str = "\x1b]0;shelbi-oracle-resize\x07";

// ---------------------------------------------------------------- child side

/// The ConPTY child. Inert in a normal test run.
#[test]
fn oracle_child() {
    let (Ok(script), Ok(dump)) = (std::env::var(SCRIPT_ENV), std::env::var(DUMP_ENV)) else {
        return;
    };
    let script = std::fs::read_to_string(script).unwrap();
    child::run(&script, Path::new(&dump));
}

mod child {
    use super::FRAME;
    use std::path::Path;
    use std::time::Duration;
    use windows_sys::Win32::System::Console::*;

    pub fn run(script: &str, dump: &Path) {
        unsafe {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            let mut mode = 0;
            GetConsoleMode(out, &mut mode);
            // What libuv asks for on a console: VT processing on, the rest as
            // conhost defaults (processed output, wrap at EOL).
            SetConsoleMode(out, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            for (i, frame) in script.split(FRAME).enumerate() {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(80));
                }
                let frame = match frame.strip_prefix(super::RESIZE) {
                    Some(rest) => {
                        let title: Vec<u16> = super::RESIZE_TITLE.encode_utf16().collect();
                        let mut n = 0;
                        WriteConsoleW(
                            out,
                            title.as_ptr().cast(),
                            title.len() as u32,
                            &mut n,
                            std::ptr::null(),
                        );
                        std::thread::sleep(Duration::from_millis(1000));
                        rest
                    }
                    None => frame,
                };
                let wide: Vec<u16> = frame.encode_utf16().collect();
                let mut written = 0;
                WriteConsoleW(
                    out,
                    wide.as_ptr().cast(),
                    wide.len() as u32,
                    &mut written,
                    std::ptr::null(),
                );
            }
            // Let conhost paint the last frame before its buffer is read.
            std::thread::sleep(Duration::from_millis(150));

            let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            GetConsoleScreenBufferInfo(out, &mut info);
            let win = info.srWindow;
            let cols = (win.Right - win.Left + 1) as usize;
            let rows = (win.Bottom - win.Top + 1) as usize;
            let mut cells: Vec<CHAR_INFO> = vec![std::mem::zeroed(); cols * rows];
            let mut region = win;
            ReadConsoleOutputW(
                out,
                cells.as_mut_ptr(),
                COORD {
                    X: cols as i16,
                    Y: rows as i16,
                },
                COORD { X: 0, Y: 0 },
                &mut region,
            );
            // Text, one row per line, one char per cell: the trailing half of
            // a wide glyph is `WIDE_TAIL`, as in the parent's render.
            let mut text = String::new();
            for row in cells.chunks(cols) {
                let mut units = Vec::new();
                for cell in row {
                    if cell.Attributes & COMMON_LVB_TRAILING_BYTE != 0 {
                        units.push(shelbi_session::emulator::WIDE_TAIL as u16);
                        continue;
                    }
                    units.push(cell.Char.UnicodeChar);
                }
                text.push_str(&String::from_utf16_lossy(&units));
                text.push('\n');
            }
            let cursor = info.dwCursorPosition;
            let header = format!("{} {}\n", cursor.X - win.Left, cursor.Y - win.Top);
            std::fs::write(dump, header + &text).unwrap();
        }
        // Give ConPTY time to send the final frame, then leave before the
        // test harness prints its own result lines into the console.
        std::thread::sleep(Duration::from_millis(150));
        std::process::exit(0);
    }
}

// --------------------------------------------------------------- parent side

#[derive(Clone)]
struct NullSink;
impl alacritty_terminal::event::EventListener for NullSink {}

struct Size(usize, usize);
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.1
    }
    fn screen_lines(&self) -> usize {
        self.1
    }
    fn columns(&self) -> usize {
        self.0
    }
}

/// One screen: rows of text (trailing blanks trimmed) and the cursor.
#[derive(Debug, PartialEq, Eq)]
struct Screen {
    rows: Vec<String>,
    cursor: (usize, usize),
}

impl std::fmt::Display for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "cursor col={} row={}", self.cursor.0, self.cursor.1)?;
        for (i, row) in self.rows.iter().enumerate() {
            writeln!(f, "{i:2}|{row}|")?;
        }
        Ok(())
    }
}

fn conhost_screen(dump: &str) -> Screen {
    let mut lines = dump.lines();
    let mut head = lines.next().unwrap().split(' ');
    let x = head.next().unwrap().parse().unwrap();
    let y = head.next().unwrap().parse().unwrap();
    Screen {
        rows: lines.map(|l| l.trim_end().to_string()).collect(),
        cursor: (x, y),
    }
}

/// Feed `bytes` at `cols`x`rows`, resizing to `resize.1`x`resize.2` once `resize.0`
/// bytes are in (where the session would have resized its emulator).
fn alacritty_screen(
    bytes: &[u8],
    cols: usize,
    rows: usize,
    resize: Option<(usize, u16, u16)>,
) -> Screen {
    let config = Config {
        kitty_keyboard: true,
        ..Config::default()
    };
    let mut term = Term::new(config, &Size(cols, rows), NullSink);
    let mut parser: Processor = Processor::new();
    let (mut cols, mut rows) = (cols, rows);
    match resize {
        Some((at, c, r)) => {
            parser.advance(&mut term, &bytes[..at]);
            (cols, rows) = (c as usize, r as usize);
            term.resize(Size(cols, rows));
            parser.advance(&mut term, &bytes[at..]);
        }
        None => parser.advance(&mut term, bytes),
    }
    let grid = term.grid();
    let mut out = Vec::new();
    for line in 0..rows as i32 {
        let row = &grid[Line(line)];
        let mut s = String::new();
        for col in 0..cols {
            let cell = &row[Column(col)];
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                s.push(shelbi_session::emulator::WIDE_TAIL);
                continue;
            }
            if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                s.push(' ');
                continue;
            }
            s.push(cell.c);
            if let Some(zw) = cell.zerowidth() {
                s.extend(zw);
            }
        }
        out.push(s.trim_end().to_string());
    }
    let point = grid.cursor.point;
    Screen {
        rows: out,
        cursor: (point.column.0, point.line.0 as usize),
    }
}

/// Run `script` (frames split by [`FRAME`]) through a real ConPTY of
/// `cols`x`rows` and return (conhost's screen, alacritty's screen, raw bytes).
fn run_case(name: &str, cols: u16, rows: u16, script: &str) -> (Screen, Screen, Vec<u8>) {
    run_case_resizing(name, cols, rows, script, None)
}

/// [`run_case`], resizing the pseudoconsole to `resize` when the script asks
/// (a frame starting with [`RESIZE`]).
fn run_case_resizing(
    name: &str,
    cols: u16,
    rows: u16,
    script: &str,
    resize: Option<(u16, u16)>,
) -> (Screen, Screen, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("script.txt");
    let dump_path: PathBuf = dir.path().join("dump.txt");
    std::fs::write(&script_path, script).unwrap();

    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(std::env::current_exe().unwrap());
    cmd.args(["oracle_child", "--exact", "--nocapture", "--test-threads=1"]);
    cmd.env(SCRIPT_ENV, &script_path);
    cmd.env(DUMP_ENV, &dump_path);
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader().unwrap();
    let writer = Arc::new(Mutex::new(pair.master.take_writer().unwrap()));
    let output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let reader_thread = {
        let output = output.clone();
        let writer = writer.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let mut out = output.lock().unwrap();
                let before = out.len();
                out.extend_from_slice(&buf[..n]);
                // conhost asks for the cursor at startup (it inherits it) and
                // waits for the answer: the terminal starts at the origin.
                let tail_from = before.saturating_sub(3);
                if out[tail_from..].windows(4).any(|w| w == b"\x1b[6n") {
                    let _ = writer.lock().unwrap().write_all(b"\x1b[1;1R");
                }
            }
        })
    };

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut resized_at = None;
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        if let (Some((c, r)), None) = (resize, resized_at) {
            // Resize and note the offset under the output lock, so the bytes
            // before it were read at the old size, as in a session.
            let out = output.lock().unwrap();
            let asked = out
                .windows(RESIZE_TITLE.len())
                .any(|w| w == RESIZE_TITLE.as_bytes());
            if asked {
                pair.master
                    .resize(PtySize {
                        rows: r,
                        cols: c,
                        pixel_width: 0,
                        pixel_height: 0,
                    })
                    .unwrap();
                resized_at = Some((out.len(), c, r));
            }
        }
        assert!(Instant::now() < deadline, "{name}: child timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Close the pseudoconsole so conhost flushes and the reader sees EOF.
    drop(writer);
    drop(pair.master);
    let _ = reader_thread.join();

    let dump = std::fs::read_to_string(&dump_path)
        .unwrap_or_else(|e| panic!("{name}: the child left no dump: {e}"));
    let bytes = output.lock().unwrap().clone();
    let conhost = conhost_screen(&dump);
    let alacritty = alacritty_screen(&bytes, cols as usize, rows as usize, resized_at);
    (conhost, alacritty, bytes)
}

fn assert_agree(name: &str, cols: u16, rows: u16, script: &str) {
    let (conhost, alacritty, bytes) = run_case(name, cols, rows, script);
    if conhost != alacritty {
        panic!(
            "{name}: alacritty disagrees with conhost\n--- conhost\n{conhost}--- alacritty\n{alacritty}--- ConPTY sent\n{}",
            String::from_utf8_lossy(&bytes).escape_debug()
        );
    }
}

/// Glyphs Claude Code draws, one per row, each followed by a marker whose
/// column shows how wide each side thinks the glyph is.
#[test]
fn claude_code_glyphs() {
    let glyphs = "❯⏵●✻✳✶✽✢·⎿✓✔⏺↯⧉※…";
    let mut script = String::from("\x1b[H\x1b[2J");
    for g in glyphs.chars() {
        script.push_str(&format!("{g}|\r\n"));
    }
    assert_agree("claude_code_glyphs", 40, 20, &script);
}

/// Frames that leave the cursor after a glyph in the last column, then move it
/// somewhere else and draw: conhost picks relative moves from where it thinks
/// the cursor is, so a disagreement about the wrap shows up here.
#[test]
fn last_column_then_draw_elsewhere() {
    let w = 40;
    let full = "x".repeat(w);
    let notice = format!("{:>w$}", "Update installed · Restart");
    let cases = [
        // A full row, then (next frame) a glyph on the row below at col 2.
        format!("\x1b[H\x1b[2J{full}\x1b[2;1H❯ {FRAME}\x1b[2;3HI"),
        // The screenshot's shape: a right-aligned notice on the row above
        // the prompt, the prompt drawn, then the keystroke's redraw.
        format!("\x1b[H\x1b[2J\x1b[5;1H{notice}\r\n❯ {FRAME}\x1b[6;3HI{FRAME}\x1b[6;4H do"),
        // The notice redrawn in the same frame as the keystroke.
        format!("\x1b[H\x1b[2J\x1b[6;1H❯ {FRAME}\x1b[5;1H{notice}\x1b[6;3HI"),
        // Last column then the same row, earlier.
        format!("\x1b[H\x1b[2J\x1b[3;1H{full}{FRAME}\x1b[3;5Habc"),
        // Last column, then a frame that only changes the row below's col 3.
        format!("\x1b[H\x1b[2J\x1b[3;1H{full}\x1b[4;1H❯ {FRAME}\x1b[3;1H{full}\x1b[4;3HI"),
    ];
    check_cases(w as u16, 10, &cases);
}

/// Run each script and require conhost and alacritty to agree on every one.
/// `ORACLE_SHOW=1` prints what ConPTY sent for each.
fn check_cases(cols: u16, rows: u16, cases: &[String]) {
    let named: Vec<Case> = cases
        .iter()
        .enumerate()
        .map(|(i, s)| (format!("case {i}"), s.clone(), None))
        .collect();
    check_named(cols, rows, &named);
}

/// A named script and the resize it asks for, if any (see [`run_case_resizing`]).
type Case = (String, String, Option<(u16, u16)>);

/// [`check_cases`] with a name and an optional resize (see
/// [`run_case_resizing`]) per case.
fn check_named(cols: u16, rows: u16, cases: &[Case]) {
    let mut failures = Vec::new();
    for (name, script, resize) in cases {
        let (conhost, alacritty, bytes) = run_case_resizing(name, cols, rows, script, *resize);
        let sent = String::from_utf8_lossy(&bytes).escape_debug().to_string();
        if std::env::var_os("ORACLE_SHOW").is_some() {
            eprintln!("{name}: {sent}");
        }
        if conhost != alacritty {
            failures.push(format!(
                "{name}\n--- conhost\n{conhost}--- alacritty\n{alacritty}--- ConPTY sent\n{sent}\n"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Ink's repaint: erase the previous block's lines bottom-up, then write the
/// new block, each line ended by `\n` (so the cursor rests below it).
fn ink_frame(prev_lines: usize, lines: &[String]) -> String {
    let mut s = String::new();
    for i in 0..prev_lines {
        s.push_str("\x1b[2K");
        if i + 1 < prev_lines {
            s.push_str("\x1b[1A");
        }
    }
    if prev_lines > 0 {
        s.push_str("\x1b[G");
    }
    for line in lines {
        s.push_str(line);
        s.push('\n');
    }
    s
}

/// Claude Code's bottom block repainted as the user types under a spinner:
/// full-width borders (a glyph in the last column, then `\n`), the prompt, a
/// status line, then the caret parked on the prompt with relative moves.
#[test]
fn ink_repaint_while_typing() {
    let w = 40usize;
    let border = "─".repeat(w);
    let spinner = ['·', '✢', '✳', '✶', '✻', '✽'];
    let typed = "I do see";
    let block = |i: usize, input: &str| {
        vec![
            format!("{} Crunching… ({i}s)", spinner[i % spinner.len()]),
            String::new(),
            border.clone(),
            format!("❯ {input}"),
            border.clone(),
            "  ⏵⏵ auto mode on · 1 monitor".to_string(),
        ]
    };
    // Park the caret on the prompt row, after the input: up 3 rows from below
    // the block, then to its column.
    let park = |input: &str| format!("\x1b[3A\x1b[{}G", 3 + input.chars().count());
    let unpark = "\x1b[3B";
    let mut cases = Vec::new();
    for paced in [true, false] {
        let mut script = String::from("\x1b[H\x1b[2J\x1b[3;1H");
        let mut prev = 0;
        for i in 0..=typed.len() {
            let input = &typed[..i];
            if i > 0 {
                script.push_str(unpark);
            }
            let lines = block(i, input);
            script.push_str(&ink_frame(prev, &lines));
            script.push_str(&park(input));
            prev = lines.len();
            if paced {
                script.push(FRAME);
            }
        }
        cases.push(script);
    }
    check_cases(w as u16, 12, &cases);
}

/// A client switch resizes the session's pseudoconsole mid-session (the most
/// recently active client's size wins): conhost reflows its buffer and repaints
/// while Shelbi's emulator reflows its own. Then the user types.
#[test]
fn resize_then_type() {
    let w = 40usize;
    let block = |w: usize, input: &str| {
        vec![
            "✻ Crunching… (3s)".to_string(),
            String::new(),
            "─".repeat(w),
            format!("❯ {input}"),
            "─".repeat(w),
            "  ⏵⏵ auto mode on".to_string(),
        ]
    };
    let park = |input: &str| format!("\x1b[3A\x1b[{}G", 3 + input.chars().count());
    let mut cases = Vec::new();
    for (to_cols, to_rows) in [(50u16, 12u16), (30, 12), (40, 8), (40, 16)] {
        for repaint in [true, false] {
            let start = block(w, "");
            let mut script = String::from("\x1b[H\x1b[2J\x1b[3;1H");
            script.push_str(&ink_frame(0, &start));
            script.push_str(&park(""));
            script.push(FRAME);
            script.push(RESIZE);
            let nw = to_cols as usize;
            if repaint {
                // Ink: back below the block, erase it, draw it at the new width.
                script.push_str("\x1b[3B");
                script.push_str(&ink_frame(start.len(), &block(nw, "")));
                script.push_str(&park(""));
            }
            for input in ["I", "I ", "I d"] {
                script.push(FRAME);
                // Redraw just the prompt row in place, caret after the input.
                script.push_str(&format!("\x1b[G\x1b[2K❯ {input}"));
            }
            let name = format!("{to_cols}x{to_rows} repaint={repaint}");
            cases.push((name, script, Some((to_cols, to_rows))));
        }
    }
    check_named(w as u16, 12, &cases);
}

/// The screenshot's frame: the only change is a notice that ends in the last
/// column of the row above the prompt, while the caret stays parked on the
/// prompt; then the user types. conhost has to move the terminal's cursor from
/// the end of the notice back to the caret.
#[test]
fn notice_at_right_edge_then_type() {
    let w = 40usize;
    let mut cases = Vec::new();
    for notice in [
        "✓ Update installed · Restart",
        "Update installed · Restart",
        "x",
    ] {
        let notice = format!("{notice:>w$}");
        for (row, caret) in [(6, 3), (6, 10), (7, 3), (4, 3), (6, 40)] {
            let mut s = format!("\x1b[H\x1b[2J\x1b[6;1H❯ \x1b[{row};{caret}H{FRAME}");
            // The notice appears; the app puts the caret back where it was.
            s.push_str(&format!("\x1b[5;1H{notice}\x1b[{row};{caret}H{FRAME}"));
            // A keystroke: only the caret's cell changes.
            s.push('I');
            cases.push(s);
        }
    }
    check_cases(w as u16, 10, &cases);
}

/// A frame that ends with the console's own cursor in the last column (a
/// full-width line written and its `\n` not yet), which conhost shows the
/// terminal by sending the glyph and then a backspace; then the app carries on.
#[test]
fn frame_ends_in_last_column() {
    let w = 40usize;
    let border = "─".repeat(w);
    let cases = [
        // Ink continues: newline, the prompt, the caret parked.
        format!("\x1b[H\x1b[2J\x1b[5;1H{border}{FRAME}\n❯ I\x1b[6;4H"),
        // The rest of the line arrives in the next frame, then a keystroke.
        format!("\x1b[H\x1b[2J\x1b[6;1H❯ \x1b[5;1H{border}{FRAME}\x1b[6;3H{FRAME}I"),
        // A keystroke drawn at the caret right after, no move of the app's own.
        format!("\x1b[H\x1b[2J\x1b[6;1H❯ \x1b[5;1H{border}{FRAME}\x1b[6;3HI{FRAME}\x1b[6;4H do"),
        // Text continues on the same logical line (wraps).
        format!("\x1b[H\x1b[2J\x1b[5;1H{border}{FRAME}abc"),
        // A relative move away while wrap is pending.
        format!("\x1b[H\x1b[2J\x1b[5;1H{border}{FRAME}\x1b[1B\x1b[38DI"),
        format!("\x1b[H\x1b[2J\x1b[5;1H{border}{FRAME}\r\n❯ I"),
    ];
    check_cases(w as u16, 10, &cases);
}

/// [`frame_ends_in_last_column`] on the screen's bottom row, where the pending
/// wrap is also a pending scroll.
#[test]
fn bottom_row_ends_in_last_column() {
    let (w, h) = (40usize, 10usize);
    let border = "─".repeat(w);
    let text = "y".repeat(w);
    let cases = [
        format!("\x1b[H\x1b[2J\x1b[{h};1H{border}{FRAME}\n❯ I"),
        format!("\x1b[H\x1b[2J\x1b[{h};1H{text}{FRAME}\x1b[{h};3HI{FRAME}J"),
        format!(
            "\x1b[H\x1b[2J\x1b[{h};1H{text}{FRAME}abc{FRAME}\x1b[{};3HI{FRAME}J",
            h - 1
        ),
        format!(
            "\x1b[H\x1b[2J\x1b[{};1H❯ \x1b[{h};1H{text}{FRAME}\x1b[{};3HI{FRAME}J",
            h - 1,
            h - 1
        ),
        // Text that wraps onto the bottom row and fills it, frame by frame.
        format!(
            "\x1b[H\x1b[2J\x1b[{};1H{text}{text}{FRAME}\x1b[{};3HI{FRAME}J",
            h - 1,
            h - 1
        ),
        format!("\x1b[H\x1b[2J\x1b[{h};1H{text}{FRAME}\x1b[A\x1b[37DI{FRAME}J"),
    ];
    check_cases(w as u16, h as u16, &cases);
}

/// Glyphs whose width terminals often disagree on, one per row with a marker
/// after it. Run by hand (`--ignored`) to survey; it is expected to find some.
#[test]
#[ignore = "a survey of width disagreements, not a pass/fail check"]
fn width_survey() {
    let glyphs = [
        "😀",
        "✔️",
        "✔",
        "⏺",
        "⏺️",
        "⚠",
        "⚠️",
        "👍🏽",
        "👨‍👩‍👧",
        "中",
        "ｱ",
        "é",
        "é",
        "",
        "↵",
        "⌘",
        "⎿",
        "⏵⏵",
        "▶",
        "▶️",
        "☐",
        "☑",
        "✗",
        "🤖",
        "★",
        "→",
        "│",
        "╭",
        "─",
    ];
    let mut cases = Vec::new();
    for chunk in glyphs.chunks(8) {
        let mut s = String::from("\x1b[H\x1b[2J");
        for g in chunk {
            s.push_str(&format!("{g}|\r\n"));
        }
        cases.push(s);
    }
    check_cases(40, 10, &cases);
}
