//! Settings ▸ Terminal's preview session: the desktop Terminal frame's
//! (`2264:7445`) Claude Code session as a canned ANSI byte stream. Each
//! client feeds it to its own terminal emulator and draws the result with
//! the same code that draws its sessions: the desktop app with its font,
//! size and ANSI colors, the TUI in the host terminal's own palette.
//!
//! Where the frame binds a line to an ANSI variable, the stream sets the
//! same color by SGR: the mascot bold (bright) red, "Claude Code" and the
//! input prompt bold white, the tool's argument cyan or yellow, tool output
//! dim, the diff's removed line red and its added line green, the mode line
//! bright magenta (the frame's bold magenta). What the frame paints a
//! literal white (the request, the tool names) is the default foreground,
//! bold for the tool names, so it stays legible in light, where ANSI white
//! is a gray. The frame's 16px gaps between turns are a blank row; its 4px
//! and 8px gaps have no row of their own. The prompt block (dividers, the
//! prompt with the cursor, the mode line, the hint) sits at the bottom of
//! the grid, as in the frame, when the grid is tall enough, and right after
//! the transcript when it isn't.
//!
//! The stream never leaves a line to the terminal's own wrap, which breaks
//! wherever the grid's last column falls (a lone `,` or `.` on a row of its
//! own) and puts rows under the transcript that the prompt block, placed
//! by row count, would then draw over. A transcript line wider than the
//! grid wraps the way Claude Code wraps it: at a space, its continuation
//! indented under the line's text (past its `●`, its `⎿`, or a diff line's
//! number and sign). A word too long for a row is cut at the grid's edge.
//! The banner and the prompt block are cut, never wrapped.

/// One styled run: its SGR parameters (empty for the defaults) and its
/// text.
type Span = (&'static str, &'static str);

const DEFAULT: &str = "";
const BOLD: &str = "1";
const BOLD_WHITE: &str = "1;97";
const WHITE: &str = "37";
const CYAN: &str = "36";
const YELLOW: &str = "33";
const RED: &str = "31";
const GREEN: &str = "32";
const BRIGHT_RED: &str = "91";
const BRIGHT_GREEN: &str = "92";
const BOLD_BRIGHT_GREEN: &str = "1;92";
const BRIGHT_MAGENTA: &str = "95";
const DIM: &str = "2";
const DIVIDER: &str = "2;90";

/// The mascot's three rows (block elements, as Claude Code prints them),
/// padded to one width so the identity lines up beside it.
const MASCOT: [&str; 3] = [" ▐▛███▜▌  ", "▝▜█████▛▘ ", "  ▘▘ ▝▝   "];

/// The transcript under the banner, a line per entry (an empty line is the
/// frame's gap between turns).
const TRANSCRIPT: &[&[Span]] = &[
    &[],
    &[(BOLD, "❯ "), (DEFAULT, "Add Ctrl+K as another command palette shortcut.")],
    &[],
    &[(DEFAULT, "● I’ll add Ctrl+K while keeping the existing Ctrl+P binding.")],
    &[(WHITE, "  First, I’ll check how the shortcuts are defined.")],
    &[],
    &[(BRIGHT_GREEN, "● "), (BOLD, "Read"), (CYAN, "(crates/shelbi-state/src/keymap/actions.rs)")],
    &[(DIM, "  ⎿  Read 80 lines")],
    &[],
    &[(BRIGHT_GREEN, "● "), (BOLD, "Update"), (CYAN, "(crates/shelbi-state/src/keymap/actions.rs)")],
    &[(DIM, "  ⎿  Added 1 line, removed 1 line")],
    &[(WHITE, "     185   GlobalAction::Quit => &[\"ctrl-c\"],")],
    &[(WHITE, "     186   GlobalAction::ZenToggle => &[\"alt-z\"],")],
    &[(RED, "     187 - GlobalAction::OpenPalette => &[\"ctrl-p\"],")],
    &[(GREEN, "     187 + GlobalAction::OpenPalette => &[\"ctrl-p\", \"ctrl-k\"],")],
    &[(WHITE, "     188   GlobalAction::FocusSidebar => &[\"ctrl-h\"],")],
    &[],
    &[(BRIGHT_GREEN, "● "), (BOLD, "Bash"), (YELLOW, "(cargo test -p shelbi-state keymap)")],
    &[(DIM, "  ⎿  Running unittests src/lib.rs")],
    &[(WHITE, "     running 46 tests")],
    &[(WHITE, "     test keymap::tests::defaults ... "), (GREEN, "ok")],
    &[(WHITE, "     test keymap::tests::parse_chord ... "), (GREEN, "ok")],
    &[(DIM, "     …")],
    &[(WHITE, "     test result: "), (BOLD_BRIGHT_GREEN, "ok. 46 passed; 0 failed")],
    &[],
    &[(DEFAULT, "● Done. Both shortcuts now open the command palette.")],
    &[(WHITE, "  • Ctrl+K — added")],
    &[(WHITE, "  • Ctrl+P — unchanged")],
    &[(WHITE, "  • All 46 keymap tests pass")],
    &[],
    &[(DIM, "✻ Worked for 38s")],
];

/// Rows the prompt block takes: a divider, the prompt, a divider, the mode
/// line and the hint.
const PROMPT_ROWS: u16 = 5;

/// The stream for a `cols` x `rows` grid, drawn from a clear screen.
pub fn stream(cols: u16, rows: u16) -> Vec<u8> {
    session(&wrapped(TRANSCRIPT.iter().copied(), cols), cols, rows)
}

/// The transcript lines the short session keeps: the request, the diff
/// (cyan, dim, red, green) and the test run (yellow, bright green), so it
/// shows every color the full one does.
const SHORT: [usize; 8] = [0, 1, 9, 10, 13, 14, 17, 23];

/// Rows the short session takes, where none of its lines wraps: the
/// banner, [`SHORT`], a blank row and the prompt block.
pub const SHORT_ROWS: u16 = (MASCOT.len() + SHORT.len()) as u16 + 1 + PROMPT_ROWS;

/// The short session's transcript lines.
fn short_lines() -> impl Iterator<Item = &'static [Span]> {
    SHORT.iter().map(|i| TRANSCRIPT[*i])
}

/// A short version of the session, for a page with little room (the TUI's),
/// for a `cols`-wide grid [`SHORT_ROWS`] tall.
pub fn short(cols: u16) -> Vec<u8> {
    session(&wrapped(short_lines(), cols), cols, SHORT_ROWS)
}

/// The session for a `cols` x `rows` grid of any size, its lines wrapped
/// to `cols`, the prompt block at its foot: the whole one when it fits,
/// else the whole one less as many of its lines as it must lose, last first,
/// keeping the short session's ([`SHORT`]: every color the whole one
/// shows) so the box stays full. A grid too short even for the short one
/// (as Settings' 240pt preview is at most sizes) shows the short one's top:
/// the banner and as many of its rows as fit, with no prompt block and the
/// cursor hidden, so the colors stay in view rather than scrolling off
/// above the prompt. The transcript never runs into the prompt block.
pub fn fitted(cols: u16, rows: u16) -> Vec<u8> {
    let room = (rows as usize).saturating_sub(MASCOT.len() + 1 + PROMPT_ROWS as usize);
    let height = |line: &[Span]| wrap(line, cols as usize).len();
    let mut kept: Vec<usize> = (0..TRANSCRIPT.len()).collect();
    let mut used: usize = kept.iter().map(|&i| height(TRANSCRIPT[i])).sum();
    for i in (0..TRANSCRIPT.len()).rev() {
        if used <= room {
            break;
        }
        if !SHORT.contains(&i) {
            kept.retain(|&k| k != i);
            used -= height(TRANSCRIPT[i]);
        }
    }
    if used <= room {
        return session(&wrapped(kept.iter().map(|&i| TRANSCRIPT[i]), cols), cols, rows);
    }
    let short = wrapped(short_lines(), cols);
    let room = (rows as usize).saturating_sub(MASCOT.len());
    let mut out = String::from("\x1b[?25l");
    out.push_str(&banner(cols));
    for row in short.iter().take(room) {
        out.push_str("\r\n");
        draw(&mut out, row);
    }
    out.into_bytes()
}

/// One row of the grid: its styled runs, at most the grid's width.
type Row = Vec<(&'static str, String)>;

/// `lines` as the grid's rows, each wrapped to `cols`.
fn wrapped<'a>(lines: impl Iterator<Item = &'a [Span]>, cols: u16) -> Vec<Row> {
    lines.flat_map(|line| wrap(line, cols as usize)).collect()
}

/// A line's text, a char and its style at a time.
fn styled_chars(line: &[(&'static str, &str)]) -> Vec<(&'static str, char)> {
    line.iter().flat_map(|(sgr, text)| text.chars().map(move |c| (*sgr, c))).collect()
}

/// Where a line's text starts, which its wrapped rows line up under: past
/// its leading spaces, then its marker (`❯`, `●`, `⎿`, `•`, `✻`) or a diff
/// line's number and sign, and the spaces after it.
fn hanging_indent(chars: &[char]) -> usize {
    let skip = |mut i: usize, pred: &dyn Fn(char) -> bool| {
        while i < chars.len() && pred(chars[i]) {
            i += 1;
        }
        i
    };
    let mut i = skip(0, &|c| c == ' ');
    match chars.get(i) {
        Some('❯' | '●' | '⎿' | '•' | '✻') => i = skip(i + 1, &|c| c == ' '),
        Some(c) if c.is_ascii_digit() => {
            i = skip(skip(i, &|c| c.is_ascii_digit()), &|c| c == ' ');
            if matches!(chars.get(i), Some('-' | '+')) && chars.get(i + 1) == Some(&' ') {
                i = skip(i + 1, &|c| c == ' ');
            }
        }
        _ => {}
    }
    i
}

/// `line` as rows at most `cols` wide: broken at the last space that fits,
/// each row after the first indented to the line's text
/// ([`hanging_indent`], at most half the row); a word wider than a row is
/// cut at its edge. An empty line is one empty row.
fn wrap(line: &[Span], cols: usize) -> Vec<Row> {
    let cols = cols.max(1);
    let chars = styled_chars(line);
    let text: Vec<char> = chars.iter().map(|(_, c)| *c).collect();
    if text.len() <= cols {
        return vec![runs(&chars)];
    }
    let indent = hanging_indent(&text).min(cols / 2);
    let mut rows = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let lead = if rows.is_empty() { 0 } else { indent };
        let room = cols - lead;
        let content_from = if rows.is_empty() { indent } else { start };
        let end = if text.len() - start <= room {
            text.len()
        } else {
            // The last space within the row, past the line's indent, that
            // leaves a word before it; else the row's edge.
            (content_from.max(start) + 1..=start + room)
                .rev()
                .find(|&i| text[i] == ' ' && text[i - 1] != ' ')
                .unwrap_or(start + room)
        };
        let mut row: Row = Vec::new();
        if lead > 0 {
            row.push((DEFAULT, " ".repeat(lead)));
        }
        row.extend(runs(&chars[start..end]));
        rows.push(row);
        start = end;
        while start < text.len() && text[start] == ' ' {
            start += 1;
        }
    }
    rows
}

/// Consecutive chars of one style as one run.
fn runs(chars: &[(&'static str, char)]) -> Row {
    let mut row: Row = Vec::new();
    for &(sgr, c) in chars {
        match row.last_mut() {
            Some((s, text)) if *s == sgr => text.push(c),
            _ => row.push((sgr, c.to_string())),
        }
    }
    row
}

/// `line` cut at `cols`.
fn clipped(line: &[(&'static str, &str)], cols: u16) -> Row {
    let chars = styled_chars(line);
    runs(&chars[..chars.len().min(cols as usize)])
}

/// Write `row`'s runs.
fn draw(out: &mut String, row: &Row) {
    for (sgr, text) in row {
        span(out, (sgr, text));
    }
}

/// The banner: the mascot with the session's identity beside it, cut at
/// `cols`.
fn banner(cols: u16) -> String {
    let mut out = String::new();
    let identity: [Span; 3] = [
        (BOLD_WHITE, "Claude Code"),
        (WHITE, "Sonnet · Shelbi"),
        (CYAN, "~/Workspaces/shelbi"),
    ];
    for (row, (mascot, id)) in MASCOT.iter().zip(identity).enumerate() {
        if row > 0 {
            out.push_str("\r\n");
        }
        draw(&mut out, &clipped(&[(BRIGHT_RED, mascot), (DEFAULT, "  "), id], cols));
    }
    out
}

/// The banner, `transcript`'s rows, then the prompt block, for a `cols` x
/// `rows` grid.
fn session(transcript: &[Row], cols: u16, rows: u16) -> Vec<u8> {
    let mut out = banner(cols);
    for row in transcript {
        out.push_str("\r\n");
        draw(&mut out, row);
    }
    let used = (MASCOT.len() + transcript.len()) as u16;
    // The prompt block at the foot of the grid, or after a blank row when
    // the transcript leaves no room.
    if used + 1 + PROMPT_ROWS <= rows {
        out.push_str(&format!("\x1b[{};1H", rows - PROMPT_ROWS + 1));
    } else {
        out.push_str("\r\n\r\n");
    }
    let divider = "─".repeat(cols as usize);
    let block: [&[(&str, &str)]; 5] = [
        &[(DIVIDER, &divider)],
        &[(BOLD_WHITE, "❯ ")],
        &[(DIVIDER, &divider)],
        &[(BRIGHT_MAGENTA, "⏵⏵ accept edits on "), (DIM, "(shift+tab to cycle)")],
        &[(DIM, "? for shortcuts")],
    ];
    for (i, line) in block.iter().enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        draw(&mut out, &clipped(line, cols));
    }
    // The cursor waits in the prompt, after `❯ `: three rows up.
    out.push_str("\x1b[3A\x1b[3G");
    out.into_bytes()
}

/// Write `text` in `sgr`'s style, then reset.
fn span(out: &mut String, (sgr, text): (&str, &str)) {
    if sgr.is_empty() {
        out.push_str(text);
    } else {
        out.push_str(&format!("\x1b[{sgr}m{text}\x1b[0m"));
    }
}

/// Rows the whole session takes, prompt block included, with no blank rows
/// to spare, on a grid wide enough that none of its lines wraps (80
/// columns): a grid this tall shows all of it.
pub const ROWS: u16 = (MASCOT.len() + TRANSCRIPT.len()) as u16 + 1 + PROMPT_ROWS;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_short_session_keeps_every_color_and_fits_its_rows() {
        let text = String::from_utf8(short(80)).unwrap();
        for sgr in ["\x1b[91m", "\x1b[1;97m", "\x1b[36m", "\x1b[2m", "\x1b[31m", "\x1b[32m", "\x1b[33m", "\x1b[1;92m", "\x1b[95m"] {
            assert!(text.contains(sgr), "{sgr:?} in {text:?}");
        }
        assert!(text.contains(&format!("\x1b[{};1H", SHORT_ROWS - PROMPT_ROWS + 1)), "the prompt at its foot");
        assert_eq!(SHORT_ROWS, 17);
    }

    #[test]
    fn a_fitted_session_keeps_its_top_in_a_short_grid() {
        // Shorter than the short session: the banner and the transcript's
        // first lines, no prompt block, the cursor hidden.
        let text = String::from_utf8(fitted(60, 10)).unwrap();
        assert!(text.starts_with("\x1b[?25l"), "{text:?}");
        assert_eq!(text.matches("\r\n").count(), 9, "ten rows, never more");
        assert!(text.contains("Claude Code") && text.contains("\x1b[31m"), "the banner and the diff's red");
        assert!(!text.contains("? for shortcuts"));
        // Exactly tall enough for the short session: just it; taller, more
        // of the whole one; tall enough for all of it, all of it.
        assert_eq!(fitted(80, SHORT_ROWS), short(80));
        let more = String::from_utf8(fitted(80, SHORT_ROWS + 4)).unwrap();
        assert!(more.contains("First, I’ll check") && !more.contains("Worked"), "{more:?}");
        assert_eq!(fitted(80, ROWS + 2), stream(80, ROWS + 2));
    }

    #[test]
    fn a_narrow_grid_wraps_at_a_space_under_the_line_s_text() {
        let text = |row: &Row| row.iter().map(|(_, t)| t.as_str()).collect::<String>();
        let rows: Vec<String> = wrapped(TRANSCRIPT.iter().copied(), 52).iter().map(text).collect();
        for row in &rows {
            assert!(row.chars().count() <= 52, "{row:?}");
            let lead = row.trim_start();
            assert!(!lead.starts_with([',', '.', ';', ')']), "a row starts with punctuation: {rows:#?}");
        }
        // Prose continues under its text, past the `●`.
        let at = rows.iter().position(|r| r.starts_with("● I’ll add Ctrl+K")).unwrap();
        assert!(rows[at + 1].starts_with("  ") && !rows[at + 1].starts_with("   "), "{rows:#?}");
        // A diff line continues under its code, past its number and sign,
        // keeping its color.
        let at = rows.iter().position(|r| r.starts_with("     187 + ")).unwrap();
        assert_eq!(rows[at + 1], format!("{}\"ctrl-k\"],", " ".repeat(11)), "{rows:#?}");
        let styled = wrapped(TRANSCRIPT.iter().copied(), 52);
        assert!(styled[at + 1].iter().any(|(sgr, t)| *sgr == GREEN && t.contains("ctrl-k")));
        // Nothing lost: the words are all there.
        let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
        let all: Vec<String> = TRANSCRIPT.iter().flat_map(|l| words(&l.iter().map(|(_, t)| *t).collect::<String>())).collect();
        assert_eq!(rows.iter().flat_map(|r| words(r)).collect::<Vec<_>>(), all);
        // Wide enough, a line is one row, as written.
        assert_eq!(wrapped(TRANSCRIPT.iter().copied(), 80).len(), TRANSCRIPT.len());
    }

    #[test]
    fn a_word_wider_than_the_row_is_cut_at_its_edge() {
        let rows = wrap(&[(DEFAULT, "● abcdefghijklmnop")], 8);
        let text: Vec<String> = rows.iter().map(|r| r.iter().map(|(_, t)| t.as_str()).collect()).collect();
        assert!(text.iter().all(|r| r.chars().count() <= 8), "{text:?}");
        assert_eq!(text.concat().replace(' ', ""), "●abcdefghijklmnop");
    }

    #[test]
    fn the_fitted_session_counts_wrapped_rows_before_placing_its_prompt() {
        // 52 columns: the whole session wraps to more rows than ROWS, so a
        // grid ROWS tall loses its last lines, the prompt at its foot.
        let whole = wrapped(TRANSCRIPT.iter().copied(), 52).len() as u16 + MASCOT.len() as u16 + 1 + PROMPT_ROWS;
        assert!(whole > ROWS);
        let text = String::from_utf8(fitted(52, ROWS)).unwrap();
        assert!(!text.contains("Worked for 38s"), "the last line goes first");
        assert!(text.contains("First, I’ll check"), "the session's top stays");
        assert!(text.contains(&format!("\x1b[{};1H", ROWS - PROMPT_ROWS + 1)));
        // Tall enough for the wrapped whole: all of it.
        let text = String::from_utf8(fitted(52, whole)).unwrap();
        assert!(text.contains("All 46 keymap tests pass") && text.contains(&format!("\x1b[{};1H", whole - PROMPT_ROWS + 1)));
        // The banner and the prompt block are cut, never wrapped.
        let text = String::from_utf8(stream(10, 60)).unwrap();
        assert!(!text.contains("Workspaces") && !text.contains("cycle"), "{text:?}");
    }

    #[test]
    fn a_grid_rows_tall_holds_the_session_with_the_prompt_at_its_foot() {
        let text = String::from_utf8(stream(80, ROWS)).unwrap();
        // The prompt block moves to the grid's last five rows.
        assert!(text.contains(&format!("\x1b[{};1H", ROWS - PROMPT_ROWS + 1)), "{text:?}");
        assert!(text.contains(&"─".repeat(80)));
        // A shorter grid runs the prompt on after the transcript instead.
        let short = String::from_utf8(stream(20, 12)).unwrap();
        assert!(!short.contains(";1H"), "{short:?}");
        assert!(short.contains("? for shortcuts"));
    }
}
