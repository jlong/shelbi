//! Fits long Markdown into what a tracker takes in one post.

/// The most text put in one post, counted as UTF-16 units. GitHub takes 65,536
/// characters; this leaves room for what a store adds. On Windows the text goes
/// to `gh` on a command line, which holds 32,767.
const MAX_UNITS: usize = if cfg!(windows) { 24_000 } else { 60_000 };

/// The same in bytes: Linux holds one command-line argument to 128 KiB.
const MAX_BYTES: usize = 120_000;

/// A longer fence than this isn't one anybody wrote by hand.
const MAX_FENCE: usize = 64;

/// The size of `text` as (UTF-16 units, bytes).
fn size(text: &str) -> (usize, usize) {
    (text.encode_utf16().count(), text.len())
}

/// `text` then `tail`, as they are when one post holds them. Otherwise `text`
/// is cut, at the end of a line where it can be, with `note` after it to say
/// so, and `tail` follows whole.
pub fn fit(text: &str, tail: &str, note: &str) -> String {
    let whole = format!("{text}{tail}");
    let (units, bytes) = size(&whole);
    if units <= MAX_UNITS && bytes <= MAX_BYTES {
        return whole;
    }
    let (tail_units, tail_bytes) = size(tail);
    if tail_units > MAX_UNITS / 4 || tail_bytes > MAX_BYTES / 4 {
        // Too long to keep whole: cut it like the rest.
        return fit(&whole, "", note);
    }
    let (note_units, note_bytes) = size(note);
    let spare = MAX_FENCE + 8;
    let kept = cut(
        text,
        MAX_UNITS.saturating_sub(tail_units + note_units + spare),
        MAX_BYTES.saturating_sub(tail_bytes + note_bytes + spare),
    );
    // Left open, a code block would swallow the note and the tail.
    let fence = open_fence(kept).map(|fence| format!("\n{fence}")).unwrap_or_default();
    let gap = if tail.is_empty() { "\n" } else { "\n\n" };
    format!("{kept}{fence}\n\n{note}{gap}{tail}")
}

/// The start of `text`, within both limits.
fn cut(text: &str, max_units: usize, max_bytes: usize) -> &str {
    let (mut units, mut end) = (0, 0);
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        let after = at + c.len_utf8();
        if units > max_units || after > max_bytes {
            break;
        }
        end = after;
    }
    let kept = &text[..end];
    match kept.rfind('\n') {
        Some(line_end) if line_end >= end / 2 => &kept[..line_end],
        _ => kept,
    }
    .trim_end()
}

/// The fence that closes the code block `text` ends inside of, if it does.
fn open_fence(text: &str) -> Option<String> {
    let mut open: Option<(char, usize)> = None;
    for line in text.lines() {
        let line = line.trim();
        let Some(mark) = line.chars().next().filter(|c| matches!(c, '`' | '~')) else {
            continue;
        };
        let run = line.chars().take_while(|c| *c == mark).count();
        let rest = &line[run..];
        match open {
            Some((m, n)) if m == mark && run >= n && rest.trim().is_empty() => open = None,
            None if (3..=MAX_FENCE).contains(&run) && !(mark == '`' && rest.contains('`')) => {
                open = Some((mark, run));
            }
            _ => {}
        }
    }
    open.map(|(mark, run)| mark.to_string().repeat(run))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: &str = "_Shortened._";

    fn assert_fits(post: &str) {
        let (units, bytes) = size(post);
        assert!(units <= MAX_UNITS && bytes <= MAX_BYTES, "{units} units, {bytes} bytes");
    }

    #[test]
    fn text_that_fits_is_left_alone() {
        assert_eq!(fit("Done.\n", "\n- a link\n", NOTE), "Done.\n\n- a link\n");
        let exact = "a".repeat(MAX_UNITS);
        assert_eq!(fit(&exact, "", NOTE), exact);
    }

    #[test]
    fn long_text_is_cut_at_a_line_with_the_note_and_the_tail_after_it() {
        let post = fit(&"One more line.\n".repeat(20_000), "- a link\n", NOTE);
        assert_fits(&post);
        assert!(post.len() > MAX_UNITS * 9 / 10, "most of it is kept: {}", post.len());
        assert!(post.ends_with("One more line.\n\n_Shortened._\n\n- a link\n"), "{:?}", &post[post.len() - 80..]);
    }

    #[test]
    fn one_long_line_is_cut_between_characters() {
        for c in ["a", "é", "語", "🦀"] {
            let post = fit(&c.repeat(200_000), "", NOTE);
            assert_fits(&post);
            assert!(post.ends_with(&format!("{c}\n\n_Shortened._\n")));
        }
    }

    #[test]
    fn a_code_block_the_cut_leaves_open_is_closed() {
        for (open, close) in [("```rust", "```"), ("~~~~", "~~~~")] {
            let post = fit(&format!("Log:\n\n{open}\n{}", "a line\n".repeat(50_000)), "", NOTE);
            assert_fits(&post);
            assert!(post.ends_with(&format!("a line\n{close}\n\n_Shortened._\n")), "{open}");
        }
        assert_eq!(open_fence("```\na\n```\nb"), None);
        assert_eq!(open_fence("````\n```\n"), Some("````".into()));
        assert_eq!(open_fence("```not a fence```\n"), None);
    }

    #[test]
    fn a_tail_too_long_to_keep_is_cut_with_the_rest() {
        let post = fit("Done.\n", &"- https://example.com/a\n".repeat(20_000), NOTE);
        assert_fits(&post);
        assert!(post.starts_with("Done.\n- https://example.com/a\n"));
        assert!(post.ends_with("\n\n_Shortened._\n"));
    }
}
