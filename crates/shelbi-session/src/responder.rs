//! The startup query responder — the crux of a client-less session.
//!
//! In the remove-tmux architecture the `shelbi __session` process spawns an
//! agent into a PTY it owns with **no rendering client attached yet**. A
//! full-screen agent's first act is to interrogate the terminal: cursor
//! position (DSR 6n), device attributes (DA1/DA2), foreground/background colors
//! (OSC 10/11), and — for agents that use the Kitty keyboard protocol, which
//! Claude Code does for Shift+Enter — the Kitty progressive-enhancement flags
//! (`CSI ? u`).
//!
//! tmux answers these today because the PTY is tmux's. Once Shelbi owns the PTY,
//! Shelbi must answer, from the session process, whether or not a UI is
//! attached: Codex stalls (and on older builds exits) without a cursor-position
//! reply, and Claude Code's Shift+Enter fidelity depends on the Kitty handshake.
//!
//! The responder is a pure byte-stream scanner: it watches the child's output
//! for query sequences and returns the replies to write back onto the PTY master
//! (the child's stdin). It is deliberately independent of the render emulator,
//! reading only a [`CursorSource`] (the live emulator cursor) and a
//! [`ColorState`] (the configured theme's colors until a client reports its
//! own).
//!
//! Ported from the Phase 0 `rt-spike-agents` responder, which proved it end to
//! end against real Claude Code and Codex.
//!
//! A program that wants to follow the theme while it runs turns on DEC private
//! mode **2031** (color-scheme updates). The responder tracks it, answers the
//! DECRQM probe for it (`CSI ? 2031 $ p`) and the one-off query
//! (`CSI ? 996 n`), and the session sends the program `CSI ? 997 ; 1 n` (dark)
//! or `; 2 n` (light) when its colors change
//! ([`ColorState::take_notification`]). Claude Code's `auto` theme asks for the
//! background again only when it hears that.
//!
//! The same scan also notes the last **OSC 7** (`file://host/path`) naming
//! this machine, the freshest answer to the session's `cwd` request (see
//! [`crate::cwd`]). It is not a query, so nothing is written back for it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

use shelbi_proto::{ClientColors, Rgb};

use crate::vt::{Token, Tokenizer};

/// Shared, lock-free view of the active Kitty keyboard-protocol flags. The
/// responder updates it as the child pushes/pops/sets; an input encoder reads it
/// to decide whether Shift+Enter is `CSI 13;2u` or a bare CR.
#[derive(Clone, Default)]
pub struct KittyFlags(Arc<AtomicU8>);

impl KittyFlags {
    /// Current flag byte.
    pub fn get(&self) -> u8 {
        self.0.load(Ordering::Relaxed)
    }
    fn set(&self, v: u8) {
        self.0.store(v, Ordering::Relaxed);
    }
    /// bit 0 of the Kitty flags = "disambiguate escape codes", which is what
    /// makes Shift+Enter distinguishable from Enter.
    pub fn disambiguate_active(&self) -> bool {
        self.get() & 0x01 != 0
    }
}

/// The default foreground and background the session answers color queries
/// with, and whether the program asked to hear when they change (DEC private
/// mode 2031).
///
/// It starts at the colors the session was launched with (the configured
/// theme's, or [`DARK`] when it was given none) and follows the client that is
/// showing the session ([`Shared::report_colors`](crate::session::Shared::report_colors)).
/// The pair is packed into one atomic, so the PTY reader thread reads it
/// without locking and never sees half a change.
#[derive(Clone)]
pub struct ColorState {
    colors: Arc<AtomicU64>,
    /// Mode 2031, as the program last set it.
    updates: Arc<AtomicBool>,
    /// The colors the program last knew about: a change is told once, however
    /// many clients report it.
    told: Arc<AtomicU64>,
}

/// Light grey on black: the colors of a session launched with none.
pub const DARK: ClientColors = ClientColors {
    foreground: Rgb { r: 0xcc, g: 0xcc, b: 0xcc },
    background: Rgb { r: 0, g: 0, b: 0 },
};

impl Default for ColorState {
    fn default() -> Self {
        Self::new(DARK)
    }
}

impl ColorState {
    /// Answer with `colors` until a client reports its own.
    pub fn new(colors: ClientColors) -> Self {
        Self {
            colors: Arc::new(AtomicU64::new(pack(colors))),
            updates: Arc::new(AtomicBool::new(false)),
            told: Arc::new(AtomicU64::new(pack(colors))),
        }
    }

    /// Answer every later query with `colors`. Returns whether they are new.
    pub fn set(&self, colors: ClientColors) -> bool {
        self.colors.swap(pack(colors), Ordering::SeqCst) != pack(colors)
    }

    /// The colors queries are answered with now.
    pub fn get(&self) -> ClientColors {
        unpack(self.colors.load(Ordering::SeqCst))
    }

    /// What to tell the program about the colors as they are now: nothing
    /// when they haven't changed since the last call, or when it didn't ask
    /// (mode 2031 is off). Call it holding the child's writer and write what
    /// it returns there, so changes that race are told once each, in order.
    pub fn take_notification(&self) -> Option<Vec<u8>> {
        let now = self.colors.load(Ordering::SeqCst);
        if self.told.swap(now, Ordering::SeqCst) == now {
            return None;
        }
        self.updates.load(Ordering::SeqCst).then(|| scheme_report(unpack(now)))
    }
}

/// `CSI ? 997 ; Ps n`: 1 for a dark color scheme, 2 for a light one.
fn scheme_report(colors: ClientColors) -> Vec<u8> {
    let ps = if colors.is_dark() { 1 } else { 2 };
    format!("\x1b[?997;{ps}n").into_bytes()
}

fn pack(c: ClientColors) -> u64 {
    let rgb = |c: Rgb| u64::from(u32::from_be_bytes([0, c.r, c.g, c.b]));
    rgb(c.foreground) << 24 | rgb(c.background)
}

fn unpack(v: u64) -> ClientColors {
    let [_, _, fr, fg, fb, br, bg, bb] = v.to_be_bytes();
    ClientColors {
        foreground: Rgb { r: fr, g: fg, b: fb },
        background: Rgb { r: br, g: bg, b: bb },
    }
}

/// An xterm `rgb:RRRR/GGGG/BBBB` string, doubling each 8-bit channel to 16-bit
/// as terminals report.
fn rgb_string(c: Rgb) -> String {
    format!("rgb:{0:02x}{0:02x}/{1:02x}{1:02x}/{2:02x}{2:02x}", c.r, c.g, c.b)
}

/// A query the responder recognized and the bytes it decided to reply with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Short label for logging / tests.
    pub query: &'static str,
    /// Raw reply bytes to write back onto the PTY master.
    pub reply: Vec<u8>,
}

/// Where the cursor is, 1-based, so a DSR-6 reply reflects reality. The session
/// reads this off its own headless emulator.
pub trait CursorSource {
    /// `(row, col)`, both 1-based.
    fn cursor_1based(&self) -> (u16, u16);
}

/// A fixed cursor, for tests.
pub struct FixedCursor(pub u16, pub u16);
impl CursorSource for FixedCursor {
    fn cursor_1based(&self) -> (u16, u16) {
        (self.0, self.1)
    }
}

/// DEC private mode 2031: tell the program when the color scheme changes.
const COLOR_UPDATES: &[u8] = b"2031";

/// The scanning state machine. One per session, fed every chunk of child output.
pub struct Responder {
    // Tracks sequences across read boundaries, on the same transitions the
    // output splitter uses, and retains only a capped run of bytes to read.
    tokenizer: Tokenizer,
    queries: Queries,
    /// The last local OSC 7 seen since [`take_reported_dir`](Self::take_reported_dir).
    reported_dir: Option<PathBuf>,
}

impl Responder {
    /// Build a responder sharing the given Kitty-flag and color state.
    pub fn new(kitty: KittyFlags, colors: ColorState) -> Self {
        Self {
            tokenizer: Tokenizer::default(),
            queries: Queries {
                kitty,
                colors,
                kitty_stack: Vec::new(),
            },
            reported_dir: None,
        }
    }

    /// The directory the last local OSC 7 in the scanned output reported, if
    /// one arrived since the last call. A remote-host OSC 7 is never recorded.
    pub fn take_reported_dir(&mut self) -> Option<PathBuf> {
        self.reported_dir.take()
    }

    /// Handle to the shared Kitty flags (for the input encoder).
    pub fn flags(&self) -> KittyFlags {
        self.queries.kitty.clone()
    }

    /// Scan one chunk of child output. Returns the replies to write back to the
    /// PTY master, in order. Recognized query bytes are *not* stripped — the
    /// render emulator still sees (and harmlessly ignores) them.
    pub fn scan<C: CursorSource>(&mut self, chunk: &[u8], cursor: &C) -> Vec<Answer> {
        let mut answers = Vec::new();
        for &b in chunk {
            let answer = match self.tokenizer.advance(b) {
                Some(Token::Csi { params, final_byte }) => {
                    self.queries.on_csi(params, final_byte, cursor)
                }
                Some(Token::Osc { body }) => {
                    if body.starts_with(b"7;") {
                        if let Some(dir) =
                            crate::cwd::parse_osc7(body, crate::cwd::local_hostname())
                        {
                            self.reported_dir = Some(dir);
                        }
                    }
                    self.queries.on_osc(body)
                }
                // A full reset (`reset`, after a program died without
                // cleaning up) turns the mode off with everything else.
                Some(Token::Reset) => {
                    self.queries.colors.updates.store(false, Ordering::SeqCst);
                    None
                }
                None => None,
            };
            answers.extend(answer);
        }
        answers
    }
}

/// What the responder knows and tracks, separate from the tokenizer whose
/// buffer the sequence being handled is borrowed from.
struct Queries {
    kitty: KittyFlags,
    colors: ColorState,
    kitty_stack: Vec<u8>,
}

impl Queries {
    fn on_csi<C: CursorSource>(
        &mut self,
        params: &[u8],
        final_byte: u8,
        cursor: &C,
    ) -> Option<Answer> {
        let answer = |query, reply: Vec<u8>| Some(Answer { query, reply });
        match final_byte {
            b'n' => match params {
                b"5" => answer("DSR-5 status", b"\x1b[0n".to_vec()),
                b"6" => {
                    let (r, c) = cursor.cursor_1based();
                    answer(
                        "DSR-6 cursor position",
                        format!("\x1b[{r};{c}R").into_bytes(),
                    )
                }
                b"?6" => {
                    let (r, c) = cursor.cursor_1based();
                    answer(
                        "DECXCPR extended cursor",
                        format!("\x1b[?{r};{c};1R").into_bytes(),
                    )
                }
                b"?996" => answer("color scheme", scheme_report(self.colors.get())),
                _ => None,
            },
            // DECSET / DECRST: a list of modes at once.
            b'h' | b'l' => {
                let mut modes = params.strip_prefix(b"?")?.split(|&b| b == b';');
                if modes.any(|m| m == COLOR_UPDATES) {
                    self.colors.updates.store(final_byte == b'h', Ordering::SeqCst);
                }
                None
            }
            // DECRQM, answered with DECRPM: 1 is set, 2 reset (0 would be
            // "not recognized").
            b'p' if params.strip_prefix(b"?").and_then(|p| p.strip_suffix(b"$")) == Some(COLOR_UPDATES) => {
                let ps = if self.colors.updates.load(Ordering::SeqCst) { 1 } else { 2 };
                answer("DECRQM color-scheme updates", format!("\x1b[?2031;{ps}$y").into_bytes())
            }
            b'c' => {
                if params.is_empty() || params == b"0" {
                    // Primary DA: claim a VT220 with sixel-ish extensions.
                    answer("DA1 primary attributes", b"\x1b[?62;22c".to_vec())
                } else if params == b">" || params == b">0" {
                    // Secondary DA: report a terminal version.
                    answer("DA2 secondary attributes", b"\x1b[>1;9500;0c".to_vec())
                } else {
                    None
                }
            }
            b'q' if params == b">0" || params == b">" => {
                answer("XTVERSION", b"\x1bP>|shelbi\x1b\\".to_vec())
            }
            b'u' => self.on_kitty(params),
            _ => None,
        }
    }

    fn on_kitty(&mut self, params: &[u8]) -> Option<Answer> {
        // CSI ? u              -> query current flags: reply CSI ? <flags> u
        // CSI > flags u        -> push flags
        // CSI < number u       -> pop <number> entries
        // CSI = flags ; mode u -> set flags (mode 1=set,2=add,3=remove)
        if params == b"?" {
            let reply = format!("\x1b[?{}u", self.kitty.get());
            return Some(Answer {
                query: "Kitty keyboard flags query",
                reply: reply.into_bytes(),
            });
        }
        if let Some(rest) = params.strip_prefix(b">") {
            let flags = parse_u8(rest).unwrap_or(0);
            self.kitty_stack.push(self.kitty.get());
            self.kitty.set(flags);
        } else if let Some(rest) = params.strip_prefix(b"<") {
            let n = parse_u8(rest).unwrap_or(1).max(1);
            for _ in 0..n {
                let prev = self.kitty_stack.pop().unwrap_or(0);
                self.kitty.set(prev);
            }
        } else if let Some(rest) = params.strip_prefix(b"=") {
            let mut it = rest.split(|&b| b == b';');
            let flags = it.next().and_then(parse_u8).unwrap_or(0);
            let mode = it.next().and_then(parse_u8).unwrap_or(1);
            let cur = self.kitty.get();
            let next = match mode {
                2 => cur | flags,
                3 => cur & !flags,
                _ => flags,
            };
            self.kitty.set(next);
        }
        None
    }

    fn on_osc(&self, body: &[u8]) -> Option<Answer> {
        // Only answer the "?" color *queries*; ignore sets.
        if !body.ends_with(b";?") {
            return None;
        }
        let (query, code, color) = if body.starts_with(b"10;") {
            ("OSC 10 foreground color", 10, self.colors.get().foreground)
        } else if body.starts_with(b"11;") {
            ("OSC 11 background color", 11, self.colors.get().background)
        } else {
            return None;
        };
        Some(Answer {
            query,
            reply: format!("\x1b]{code};{}\x07", rgb_string(color)).into_bytes(),
        })
    }
}

fn parse_u8(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::MAX_RESIDUAL;

    fn resp() -> Responder {
        Responder::new(KittyFlags::default(), ColorState::default())
    }

    #[test]
    fn answers_cursor_position_report() {
        let mut r = resp();
        let a = r.scan(b"\x1b[6n", &FixedCursor(12, 34));
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].reply, b"\x1b[12;34R");
    }

    #[test]
    fn answers_primary_and_secondary_device_attributes() {
        let mut r = resp();
        assert_eq!(r.scan(b"\x1b[c", &FixedCursor(1, 1))[0].reply, b"\x1b[?62;22c");
        assert_eq!(r.scan(b"\x1b[0c", &FixedCursor(1, 1))[0].reply, b"\x1b[?62;22c");
        assert_eq!(
            r.scan(b"\x1b[>c", &FixedCursor(1, 1))[0].reply,
            b"\x1b[>1;9500;0c"
        );
    }

    #[test]
    fn answers_status_report() {
        let mut r = resp();
        assert_eq!(r.scan(b"\x1b[5n", &FixedCursor(1, 1))[0].reply, b"\x1b[0n");
    }

    const LIGHT: ClientColors = ClientColors {
        foreground: Rgb { r: 0, g: 0, b: 0 },
        background: Rgb { r: 0xff, g: 0xff, b: 0xff },
    };

    fn scan(r: &mut Responder, bytes: &[u8]) -> Vec<Vec<u8>> {
        r.scan(bytes, &FixedCursor(1, 1)).into_iter().map(|a| a.reply).collect()
    }

    #[test]
    fn color_updates_are_probed_set_and_reset() {
        let mut r = resp();
        assert_eq!(scan(&mut r, b"\x1b[?2031$p"), [b"\x1b[?2031;2$y"]);
        assert!(scan(&mut r, b"\x1b[?2031h").is_empty(), "setting it is not a query");
        assert_eq!(scan(&mut r, b"\x1b[?2031$p"), [b"\x1b[?2031;1$y"]);
        assert!(scan(&mut r, b"\x1b[?2031l").is_empty());
        assert_eq!(scan(&mut r, b"\x1b[?2031$p"), [b"\x1b[?2031;2$y"]);
        // In a list with other modes, split across reads.
        scan(&mut r, b"\x1b[?1004;20");
        scan(&mut r, b"31;2004h");
        assert_eq!(scan(&mut r, b"\x1b[?2031$p"), [b"\x1b[?2031;1$y"]);
        // Other modes, the ANSI mode of the same number and other probes
        // leave it alone.
        for other in [b"\x1b[?1004l".as_slice(), b"\x1b[2031l", b"\x1b[?20310l", b"\x1b[?1004$p"] {
            assert!(scan(&mut r, other).is_empty());
        }
        assert_eq!(scan(&mut r, b"\x1b[?2031$p"), [b"\x1b[?2031;1$y"]);
        // A full reset turns it off.
        scan(&mut r, b"\x1bc");
        assert_eq!(scan(&mut r, b"\x1b[?2031$p"), [b"\x1b[?2031;2$y"]);
    }

    #[test]
    fn the_color_scheme_query_reports_light_or_dark() {
        let colors = ColorState::default();
        let mut r = Responder::new(KittyFlags::default(), colors.clone());
        assert_eq!(scan(&mut r, b"\x1b[?996n"), [b"\x1b[?997;1n"]);
        colors.set(LIGHT);
        assert_eq!(scan(&mut r, b"\x1b[?996n"), [b"\x1b[?997;2n"]);
    }

    #[test]
    fn a_color_change_is_told_once_and_only_while_the_mode_is_on() {
        let colors = ColorState::default();
        let mut r = Responder::new(KittyFlags::default(), colors.clone());
        colors.set(LIGHT);
        assert_eq!(colors.take_notification(), None, "the program didn't ask");

        scan(&mut r, b"\x1b[?2031h");
        assert_eq!(colors.take_notification(), None, "nothing changed since");
        colors.set(DARK);
        assert_eq!(colors.take_notification().as_deref(), Some(b"\x1b[?997;1n".as_slice()));
        colors.set(DARK);
        assert_eq!(colors.take_notification(), None, "the same colors again");
        colors.set(LIGHT);
        assert_eq!(colors.take_notification().as_deref(), Some(b"\x1b[?997;2n".as_slice()));
        // Another light theme: still light, but its colors are new.
        let mut paper = LIGHT;
        paper.background.b = 0xe0;
        colors.set(paper);
        assert_eq!(colors.take_notification().as_deref(), Some(b"\x1b[?997;2n".as_slice()));

        scan(&mut r, b"\x1b[?2031l");
        colors.set(DARK);
        assert_eq!(colors.take_notification(), None);
    }

    #[test]
    fn color_query_uses_dark_default_then_client_colors() {
        let colors = ColorState::default();
        let mut r = Responder::new(KittyFlags::default(), colors.clone());
        // A session launched with no colors answers with the dark default.
        let bg = r.scan(b"\x1b]11;?\x07", &FixedCursor(1, 1));
        assert_eq!(bg[0].reply, b"\x1b]11;rgb:0000/0000/0000\x07");
        // Client reports a light background; later queries reflect it.
        colors.set(LIGHT);
        let bg2 = r.scan(b"\x1b]11;?\x07", &FixedCursor(1, 1));
        assert_eq!(bg2[0].reply, b"\x1b]11;rgb:ffff/ffff/ffff\x07");
        // A set (no "?") is never answered.
        assert!(r
            .scan(b"\x1b]11;rgb:1234/1234/1234\x07", &FixedCursor(1, 1))
            .is_empty());
    }

    #[test]
    fn a_local_osc7_is_noted_and_never_answered() {
        // An absolute path in URL form: `/C:/...` on Windows.
        let drive = if cfg!(windows) { "/C:" } else { "" };
        let dir = |p: &str| PathBuf::from(format!("{}{p}", drive.trim_start_matches('/')));
        let mut r = resp();
        assert_eq!(r.take_reported_dir(), None);
        // Split across reads, ST-terminated: noted once complete.
        let head = format!("\x1b]7;file://{drive}/srv/a");
        assert!(r.scan(head.as_bytes(), &FixedCursor(1, 1)).is_empty());
        assert_eq!(r.take_reported_dir(), None);
        assert!(r.scan(b"pp\x1b\\$ ", &FixedCursor(1, 1)).is_empty());
        assert_eq!(r.take_reported_dir(), Some(dir("/srv/app")));
        assert_eq!(r.take_reported_dir(), None, "taken once");
        // The last of several wins.
        let both = format!("\x1b]7;file://localhost{drive}/one\x07\x1b]7;file://{drive}/two\x07");
        r.scan(both.as_bytes(), &FixedCursor(1, 1));
        assert_eq!(r.take_reported_dir(), Some(dir("/two")));
    }

    #[test]
    fn osc7_from_another_host_is_not_noted() {
        let mut r = resp();
        r.scan(b"\x1b]7;file://far-away.example/home/me\x07", &FixedCursor(1, 1));
        assert_eq!(r.take_reported_dir(), None);
    }

    #[test]
    fn answers_osc_with_st_terminator() {
        let mut r = resp();
        let a = r.scan(b"\x1b]10;?\x1b\\", &FixedCursor(1, 1));
        assert_eq!(a[0].query, "OSC 10 foreground color");
    }

    #[test]
    fn tracks_kitty_push_pop_and_answers_query() {
        let mut r = resp();
        let flags = r.flags();
        assert_eq!(r.scan(b"\x1b[?u", &FixedCursor(1, 1))[0].reply, b"\x1b[?0u");
        assert!(!flags.disambiguate_active());
        r.scan(b"\x1b[>1u", &FixedCursor(1, 1));
        assert!(flags.disambiguate_active());
        r.scan(b"\x1b[<1u", &FixedCursor(1, 1));
        assert!(!flags.disambiguate_active());
    }

    #[test]
    fn query_split_across_two_reads_is_answered() {
        let mut r = resp();
        assert!(r.scan(b"ab\x1b[6", &FixedCursor(5, 7)).is_empty());
        assert_eq!(r.scan(b"n", &FixedCursor(5, 7))[0].reply, b"\x1b[5;7R");
    }

    #[test]
    fn plain_output_yields_no_answers() {
        let mut r = resp();
        assert!(r
            .scan(b"hello \x1b[1mworld\x1b[0m\r\n", &FixedCursor(1, 1))
            .is_empty());
    }

    /// The audit's wedge: an ESC that isn't ST aborts the OSC, here in the same
    /// read as the query that follows and in separate ones.
    #[test]
    fn a_query_after_an_esc_interrupted_osc_is_answered() {
        let mut r = resp();
        let a = r.scan(b"\x1b]0;x\x1b[31m\x1b[6n", &FixedCursor(3, 4));
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].reply, b"\x1b[3;4R");

        let mut r = resp();
        assert!(r.scan(b"\x1b]0;x\x1b[31m", &FixedCursor(3, 4)).is_empty());
        assert_eq!(r.tokenizer.residual_len(), "31".len());
        assert_eq!(
            r.scan(b"\x1b[6n", &FixedCursor(3, 4))[0].reply,
            b"\x1b[3;4R"
        );
    }

    #[test]
    fn can_and_sub_abort_a_sequence_and_answer_what_follows() {
        for abort in [0x18u8, 0x1a] {
            let mut r = resp();
            // Aborted before its final byte or terminator, so never a query.
            assert!(r
                .scan(
                    &[b"\x1b[6".as_slice(), &[abort], b"n"].concat(),
                    &FixedCursor(1, 1)
                )
                .is_empty());
            assert!(r
                .scan(
                    &[b"\x1b]11;?".as_slice(), &[abort]].concat(),
                    &FixedCursor(1, 1)
                )
                .is_empty());
            assert_eq!(r.scan(b"\x1b[6n", &FixedCursor(1, 1)).len(), 1);
        }
    }

    #[test]
    fn an_esc_interrupted_color_query_is_not_answered() {
        let mut r = resp();
        assert!(r.scan(b"\x1b]11;?\x1b[0m", &FixedCursor(1, 1)).is_empty());
    }

    #[test]
    fn esc_inside_a_csi_starts_the_query_it_introduces() {
        let mut r = resp();
        let a = r.scan(b"\x1b[3\x1b[6n", &FixedCursor(1, 2));
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].reply, b"\x1b[1;2R");
    }

    #[test]
    fn st_split_across_reads_still_answers_the_osc() {
        let mut r = resp();
        assert!(r.scan(b"\x1b]10;?\x1b", &FixedCursor(1, 1)).is_empty());
        assert_eq!(
            r.scan(b"\\", &FixedCursor(1, 1))[0].query,
            "OSC 10 foreground color"
        );
    }

    #[test]
    fn residual_never_grows_past_the_cap() {
        // Each opener would hold every later byte if it were left to run: a
        // string with no terminator, and a CSI whose final byte never comes.
        for (opener, filler) in [(b"\x1b]0;".as_slice(), b'x'), (b"\x1b[".as_slice(), b';')] {
            let mut r = resp();
            assert!(r.scan(opener, &FixedCursor(1, 1)).is_empty());
            let chunk = [filler; 8192];
            for _ in 0..16 {
                assert!(r.scan(&chunk, &FixedCursor(1, 1)).is_empty());
                assert!(r.tokenizer.residual_len() <= MAX_RESIDUAL);
            }
            // An ESC still gets the responder out, and the next query answers.
            assert_eq!(r.scan(b"\x1b[6n", &FixedCursor(1, 1)).len(), 1);
        }
    }

    #[test]
    fn a_query_too_long_to_retain_is_not_answered() {
        let mut r = resp();
        let mut body = b"\x1b]11;".to_vec();
        body.resize(MAX_RESIDUAL + 16, b'x');
        body.extend_from_slice(b";?\x07");
        assert!(r.scan(&body, &FixedCursor(1, 1)).is_empty());
        assert_eq!(r.scan(b"\x1b]11;?\x07", &FixedCursor(1, 1)).len(), 1);
    }
}
