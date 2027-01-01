//! Checking a recorded message against this build: what the recorded-answer
//! and recorded-request tests use (`recorded/`).
//!
//! Reading a recording isn't enough: every field has a default, so a renamed
//! field still reads, as an empty one. So the test decodes the recording with
//! this build, encodes it again, and [`lost`] finds any value the recording
//! held that didn't come back. Only adding passes: the encoding may hold more
//! than the recording (a field added since, at its default), never less.

use serde_json::Value;

/// The first value `recorded` holds that `again` (the same message decoded
/// by this build and encoded again) lost or changed, by its path
/// (`$.columns[0].id`), with what each side has. `None`: nothing was lost.
///
/// An object may gain keys; a recorded `null` may be missing. Arrays keep
/// their length and each element. Anything else is equal or lost.
pub fn lost(recorded: &Value, again: &Value) -> Option<String> {
    walk("$", recorded, again)
}

fn walk(path: &str, recorded: &Value, again: &Value) -> Option<String> {
    match (recorded, again) {
        (Value::Object(was), Value::Object(now)) => was.iter().find_map(|(key, value)| match now.get(key) {
            Some(now) => walk(&format!("{path}.{key}"), value, now),
            None if value.is_null() => None,
            None => Some(format!("{path}.{key}: recorded {value}, now missing")),
        }),
        (Value::Array(was), Value::Array(now)) if was.len() == now.len() => was
            .iter()
            .zip(now)
            .enumerate()
            .find_map(|(i, (was, now))| walk(&format!("{path}[{i}]"), was, now)),
        _ if recorded == again => None,
        _ => Some(format!("{path}: recorded {recorded}, now {again}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Answer, Board, BoardColumn};
    use serde_json::json;

    fn again(recorded: &Value) -> Value {
        let answer: Answer = serde_json::from_value(recorded.clone()).unwrap();
        serde_json::to_value(answer).unwrap()
    }

    #[test]
    fn a_renamed_field_is_caught_though_it_still_reads() {
        // As if `Board.columns` had been renamed: the old recording still
        // reads, as an empty board.
        let recorded = json!({"answer": "board", "project": "web", "lanes": [{"id": "review"}]});
        assert_eq!(lost(&recorded, &again(&recorded)).unwrap(), r#"$.lanes: recorded [{"id":"review"}], now missing"#);
    }

    #[test]
    fn an_added_field_passes_and_a_changed_value_doesnt() {
        let board = Answer::Board(Board {
            project: "web".into(),
            columns: vec![BoardColumn { id: "review".into(), ..BoardColumn::default() }],
            banner: None,
        });
        let mut recorded = serde_json::to_value(&board).unwrap();
        recorded["columns"][0].as_object_mut().unwrap().remove("issues");
        assert_eq!(lost(&recorded, &again(&recorded)), None, "a field added since reads at its default");
        // A kind this build reads as `Other` comes back changed.
        let recorded = json!({"answer": "zen", "zen": "sleepy"});
        assert_eq!(lost(&recorded, &again(&recorded)).unwrap(), r#"$.zen: recorded "sleepy", now "other""#);
    }
}
