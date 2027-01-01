//! Reading an answer from a Shelbi of another version.
//!
//! Serde already skips fields it doesn't know. What it can't skip is a *kind*
//! it doesn't know: one workspace in a state this build has never heard of
//! fails the whole sidebar. [`from_slice`] reads around it: where decoding
//! stops, the innermost list entry or field there is left out and the rest is
//! read again, moving outward until what remains can be read. A list loses the
//! entry, a field with a default takes it, and only an answer that makes no
//! sense without the unknown part fails, as it did before.
//!
//! What is left out is gone from the value, so this is for what a window
//! *shows*. Anything a window saves back is read strictly
//! (`Query::saved_back` in [`super::wire`], [`reads_loosely`]), and settings files
//! travel as text.

use serde::de::DeserializeOwned;

use crate::far::Request;

/// How many parts one answer may lose before it's given up on.
const MAX_CUTS: usize = 400;

/// Where an entry of a list or an object is, its key included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    start: usize,
    end: usize,
}

/// Decode `json`, leaving out what this build doesn't know. Entries of the
/// first `keep` levels are never left out: they are the message, not its
/// content. Returns the first error when nothing can be read that way.
pub fn from_slice<T: DeserializeOwned>(json: &[u8], keep: usize) -> Result<T, serde_json::Error> {
    let first = match serde_json::from_slice::<T>(json) {
        Ok(value) => return Ok(value),
        Err(e) => e,
    };
    // Broken or cut short, rather than new.
    if serde_json::from_slice::<serde::de::IgnoredAny>(json).is_err() {
        return Err(first);
    }
    let mut text = json.to_vec();
    let mut at = offset(&text, &first);
    for cuts in 1..=MAX_CUTS {
        let Some(entry) = innermost(&text, at, keep) else {
            return Err(first);
        };
        remove(&mut text, entry);
        match serde_json::from_slice::<T>(&text) {
            Ok(value) => {
                tracing::warn!(cuts, error = %first, "left out what this Shelbi doesn't know of an answer");
                return Ok(value);
            }
            // A syntax error too: it's how serde reads an enum left empty.
            Err(e) => at = offset(&text, &e),
        }
    }
    Err(first)
}

/// Whether the reply to `request` may be read with [`from_slice`]: it is only
/// shown. The others carry settings that come back in a save.
pub fn reads_loosely(request: &Request) -> bool {
    match request {
        Request::Diff(_)
        | Request::Linear(_)
        | Request::Github(_)
        | Request::ImportPreview(_)
        | Request::LocalIssues
        | Request::Docs(_)
        | Request::Switch(_)
        | Request::CheckMachine(_) => true,
        Request::AddWorkspace(_)
        | Request::UpdateWorkspace(_)
        | Request::RemoveWorkspace(_)
        | Request::AddMachine(_)
        | Request::UpdateMachine(_)
        | Request::RecordMachine(_)
        | Request::OpenEditor { .. }
        | Request::ConnectTracker(_)
        | Request::SyncStatuses
        | Request::MoveIssues(_)
        | Request::BoardRules(_)
        | Request::Changelog(_)
        | Request::File(_)
        | Request::Icon(_)
        | Request::CancelJob { .. } => false,
    }
}

/// How many bytes of `text` were read when `error` happened.
fn offset(text: &[u8], error: &serde_json::Error) -> usize {
    let line_start = match error.line() {
        0 | 1 => 0,
        line => text
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .nth(line - 2)
            .map_or(0, |(i, _)| i + 1),
    };
    (line_start + error.column()).min(text.len())
}

/// The innermost entry holding byte offset `at`, below the first `keep` levels.
fn innermost(text: &[u8], at: usize, keep: usize) -> Option<Entry> {
    let mut value = blank(text, 0);
    let mut level = 0;
    let mut found = None;
    while let Some((entry, inner)) = entry_at(text, value, at) {
        level += 1;
        if level > keep {
            found = Some(entry);
        }
        // Stopped at the key: the entry is as far in as it goes.
        if at < inner {
            break;
        }
        value = inner;
    }
    found
}

/// The entry of the list or object at `value` that holds `at`, and where its
/// own value starts. `None` when `value` holds no entries, or none there.
fn entry_at(text: &[u8], value: usize, at: usize) -> Option<(Entry, usize)> {
    let object = match text.get(value)? {
        b'{' => true,
        b'[' => false,
        _ => return None,
    };
    let mut i = blank(text, value + 1);
    loop {
        if matches!(text.get(i)?, b'}' | b']') {
            return None;
        }
        let start = i;
        if object {
            i = blank(text, string_end(text, i)?);
            if *text.get(i)? != b':' {
                return None;
            }
            i = blank(text, i + 1);
        }
        let inner = i;
        let end = value_end(text, inner)?;
        if start <= at && at <= end {
            return Some((Entry { start, end }, inner));
        }
        i = blank(text, end);
        if *text.get(i)? != b',' || start > at {
            return None;
        }
        i = blank(text, i + 1);
    }
}

/// Cut `entry` with one comma beside it.
fn remove(text: &mut Vec<u8>, entry: Entry) {
    let after = blank(text, entry.end);
    if text.get(after) == Some(&b',') {
        text.drain(entry.start..=after);
        return;
    }
    let before = text[..entry.start].iter().rposition(|b| !b.is_ascii_whitespace());
    let start = before.filter(|b| text[*b] == b',').unwrap_or(entry.start);
    text.drain(start..entry.end);
}

fn blank(text: &[u8], mut i: usize) -> usize {
    while text.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
        i += 1;
    }
    i
}

/// Just past the string that starts at `i`.
fn string_end(text: &[u8], i: usize) -> Option<usize> {
    if *text.get(i)? != b'"' {
        return None;
    }
    let mut i = i + 1;
    loop {
        match text.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
}

/// Just past the value that starts at `i`.
fn value_end(text: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = start;
    loop {
        match text.get(i)? {
            b'"' => i = string_end(text, i)?,
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                i += 1;
            }
            _ if depth > 0 => {
                i += 1;
                continue;
            }
            // A number or a word on its own.
            _ => {
                while text.get(i).is_some_and(|b| !matches!(b, b',' | b'}' | b']') && !b.is_ascii_whitespace()) {
                    i += 1;
                }
                return (i > start).then_some(i);
            }
        }
        if depth == 0 {
            return Some(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum State {
        #[default]
        Idle,
        Working {
            on: String,
        },
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Mark {
        Dot { color: String },
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Row {
        name: String,
        #[serde(default)]
        state: State,
        #[serde(default)]
        marks: Vec<Mark>,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Page {
        title: String,
        rows: Vec<Row>,
        #[serde(default)]
        by_name: BTreeMap<String, State>,
    }

    fn page(json: serde_json::Value) -> Result<Page, serde_json::Error> {
        from_slice(&serde_json::to_vec(&json).unwrap(), 0)
    }

    #[test]
    fn an_unknown_kind_costs_its_field_and_its_entry_but_not_the_page() {
        let read = page(serde_json::json!({
            "title": "a, \"b\" ] }",
            "rows": [
                { "name": "one", "state": "hologram" },
                { "name": "two", "state": { "dreaming": { "of": ["sheep", {"n": 1}] } } },
                { "name": "three", "state": { "working": { "on": "x" } },
                  "marks": [{ "kind": "halo", "width": 2 }, { "kind": "dot", "color": "red" }] },
            ],
            "by_name": { "a": "idle", "b": "hologram", "c": "idle" },
        }))
        .unwrap();
        assert_eq!(read.title, "a, \"b\" ] }");
        assert_eq!(
            read.rows,
            [
                Row { name: "one".into(), state: State::Idle, marks: vec![] },
                Row { name: "two".into(), state: State::Idle, marks: vec![] },
                Row {
                    name: "three".into(),
                    state: State::Working { on: "x".into() },
                    marks: vec![Mark::Dot { color: "red".into() }]
                },
            ]
        );
        assert_eq!(read.by_name.keys().collect::<Vec<_>>(), ["a", "c"]);
    }

    #[test]
    fn an_entry_that_lacks_what_it_needs_goes_whole() {
        let read = page(serde_json::json!({
            "title": "t",
            "rows": [{ "state": "idle" }, { "name": "kept" }, { "name": 7 }, 12, null, "x"],
        }))
        .unwrap();
        assert_eq!(read.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["kept"]);
    }

    #[test]
    fn an_answer_that_makes_no_sense_without_it_fails_with_the_first_error() {
        let error = page(serde_json::json!({ "title": { "new": "shape" }, "rows": [] })).unwrap_err();
        assert!(error.to_string().contains("expected a string"), "{error}");
        assert!(from_slice::<Page>(br#"{"title": "t", "rows": ["#, 0).is_err(), "cut short isn't a kind");
    }

    #[test]
    fn the_message_s_own_levels_stay() {
        #[derive(Debug, Deserialize)]
        struct Envelope {
            #[serde(default)]
            body: Option<Page>,
        }
        let json = br#"{"body": {"title": 3, "rows": []}}"#;
        assert!(from_slice::<Envelope>(json, 1).is_err());
        assert!(from_slice::<Envelope>(json, 0).unwrap().body.is_none());
    }

    #[test]
    fn a_text_of_many_lines_reads_the_same() {
        let json = serde_json::to_vec_pretty(&serde_json::json!({
            "title": "t",
            "rows": [{ "name": "a", "state": "hologram" }, { "name": "b", "state": "hologram" }],
        }))
        .unwrap();
        let read: Page = from_slice(&json, 0).unwrap();
        assert_eq!(read.rows.len(), 2);
    }
}
