//! The YAML shorthand for conditions (plan §1.2): read every form, write the
//! shortest one that reads back the same.
//!
//! Both directions go through [`yaml_serde::Value`], whose `Deserialize` and
//! `Serialize` are format-generic, so a condition also travels as JSON.

use serde::de::Error as _;
use serde::ser::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use yaml_serde::{Mapping, Value as Y};

use super::{Condition, CycleRef, Field, FieldCondition, Priority, Value};

impl Serialize for Condition {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        condition_to_yaml(self).map_err(S::Error::custom)?.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Condition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let y = Y::deserialize(deserializer)?;
        condition_from_yaml(&y).map_err(D::Error::custom)
    }
}

const GROUP_KEYS: [&str; 2] = ["all", "any"];

pub(super) fn condition_from_yaml(y: &Y) -> Result<Condition, String> {
    match y {
        Y::Null => Ok(Condition::default()),
        Y::Mapping(map) => {
            let is_group = map.keys().any(|k| k.as_str().is_some_and(|k| GROUP_KEYS.contains(&k)));
            if is_group {
                if map.len() != 1 {
                    return Err("an `all:` or `any:` group can't share its map with other keys; \
                                put the fields inside the group"
                        .into());
                }
                let (key, items) = map.iter().next().expect("one entry");
                let key = key.as_str().expect("group key is a string");
                let Y::Sequence(items) = items else {
                    return Err(format!("`{key}:` takes a list of conditions"));
                };
                let items = items.iter().map(condition_from_yaml).collect::<Result<Vec<_>, _>>()?;
                return Ok(if key == "all" { Condition::All(items) } else { Condition::Any(items) });
            }
            let mut fields = Vec::with_capacity(map.len());
            for (key, value) in map {
                let field = key.as_str().and_then(Field::from_key).ok_or_else(|| {
                    format!(
                        "unknown field `{}` in a rule's `match` (expected one of {}, or an \
                         `all:` / `any:` group)",
                        scalar_text(key).unwrap_or_else(|| "?".into()),
                        Field::ALL.iter().map(|f| f.key()).collect::<Vec<_>>().join(", ")
                    )
                })?;
                fields.push(field_from_yaml(field, value)?);
            }
            Ok(Condition::Fields(fields))
        }
        _ => Err("a rule's `match` is a map of fields, or an `all:` / `any:` group".into()),
    }
}

pub(super) fn condition_to_yaml(c: &Condition) -> Result<Y, String> {
    let mut map = Mapping::new();
    match c {
        Condition::Fields(fields) => {
            for fc in fields {
                map.insert(Y::String(fc.field.key().into()), field_to_yaml(fc)?);
            }
        }
        Condition::All(items) | Condition::Any(items) => {
            let key = if matches!(c, Condition::All(_)) { "all" } else { "any" };
            let items = items.iter().map(condition_to_yaml).collect::<Result<Vec<_>, _>>()?;
            map.insert(Y::String(key.into()), Y::Sequence(items));
        }
    }
    Ok(Y::Mapping(map))
}

fn field_from_yaml(field: Field, y: &Y) -> Result<FieldCondition, String> {
    let mut fc = FieldCondition::empty(field);
    match y {
        Y::Null => return Err(format!("`{field}` needs a value")),
        Y::Sequence(items) => {
            fc.any = Some(
                items
                    .iter()
                    .map(|item| parse_value(field, item, false))
                    .collect::<Result<_, _>>()?,
            );
        }
        Y::Mapping(map) => {
            for (key, value) in map {
                match key.as_str() {
                    Some(k @ ("any" | "all" | "none")) => {
                        let list = match value {
                            Y::Sequence(items) => items
                                .iter()
                                .map(|item| parse_value(field, item, true))
                                .collect::<Result<Vec<_>, _>>()?,
                            single => vec![parse_value(field, single, true)?],
                        };
                        match k {
                            "any" => fc.any = Some(list),
                            "all" => fc.all = Some(list),
                            _ => fc.none = Some(list),
                        }
                    }
                    Some(k @ ("at_least" | "at_most")) => {
                        if field != Field::Priority {
                            return Err(format!(
                                "`{k}` applies only to `priority`, not `{field}`"
                            ));
                        }
                        let p = match parse_value(field, value, true)? {
                            Value::Priority(p) => p,
                            _ => {
                                return Err(format!(
                                    "`priority: {{ {k}: .. }}` takes urgent, high, medium or low"
                                ))
                            }
                        };
                        if k == "at_least" {
                            fc.at_least = Some(p);
                        } else {
                            fc.at_most = Some(p);
                        }
                    }
                    _ => {
                        return Err(format!(
                            "unknown key `{}` under `{field}` (expected any, all, none{})",
                            scalar_text(key).unwrap_or_else(|| "?".into()),
                            if field == Field::Priority { ", at_least, at_most" } else { "" }
                        ))
                    }
                }
            }
        }
        scalar => fc.any = Some(vec![parse_value(field, scalar, false)?]),
    }
    Ok(fc)
}

fn field_to_yaml(fc: &FieldCondition) -> Result<Y, String> {
    let any_only = fc.all.is_none() && fc.none.is_none() && fc.at_least.is_none() && fc.at_most.is_none();
    if let (true, Some(values)) = (any_only, &fc.any) {
        let bare: Option<Vec<Y>> = values.iter().map(|v| write_value(fc.field, v, false)).collect();
        if let Some(mut bare) = bare {
            return Ok(if bare.len() == 1 { bare.remove(0) } else { Y::Sequence(bare) });
        }
    }
    let mut map = Mapping::new();
    for (key, list) in [("any", &fc.any), ("all", &fc.all), ("none", &fc.none)] {
        if let Some(values) = list {
            let items = values
                .iter()
                .map(|v| {
                    write_value(fc.field, v, true).ok_or_else(|| {
                        format!(
                            "`{}: {{ {key}: .. }}` can't hold `{}` (write it as a scalar or a \
                             bare list)",
                            fc.field,
                            v.label()
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            map.insert(Y::String(key.into()), Y::Sequence(items));
        }
    }
    for (key, p) in [("at_least", fc.at_least), ("at_most", fc.at_most)] {
        if let Some(p) = p {
            map.insert(Y::String(key.into()), Y::String(p.word().into()));
        }
    }
    Ok(Y::Mapping(map))
}

/// A YAML scalar's text (strings, numbers and booleans).
fn scalar_text(y: &Y) -> Option<String> {
    match y {
        Y::String(s) => Some(s.clone()),
        Y::Number(n) => Some(n.to_string()),
        Y::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Read one value for `field`. `explicit` is true inside an
/// `{ any | all | none: [..] }` list, where `unassigned`, `anyone`, `none` and
/// `any` are names rather than words (plan §1.2).
pub(super) fn parse_value(field: Field, y: &Y, explicit: bool) -> Result<Value, String> {
    let text = scalar_text(y)
        .ok_or_else(|| format!("`{field}` values are single words or names, not lists or maps"))?;
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("`{field}` has an empty value"));
    }
    let word = |w: &str| text.eq_ignore_ascii_case(w);
    let value = match field {
        Field::Priority => {
            if word("none") {
                Value::NoneSet
            } else {
                Value::Priority(Priority::from_word(text).ok_or_else(|| {
                    format!("`priority` is urgent, high, medium, low or none, not `{text}`")
                })?)
            }
        }
        Field::Cycle => {
            if word("current") {
                Value::Cycle(CycleRef::Current)
            } else if word("next") {
                Value::Cycle(CycleRef::Next)
            } else if word("previous") {
                Value::Cycle(CycleRef::Previous)
            } else if word("none") {
                Value::NoneSet
            } else if word("any") {
                Value::AnySet
            } else if let Ok(n) = text.parse::<u32>() {
                Value::Cycle(CycleRef::Number(n))
            } else {
                return Err(format!(
                    "`cycle` is current, next, previous, none, any or a cycle number, not `{text}`"
                ));
            }
        }
        _ if field.takes_me() && word("me") => Value::Me,
        Field::Assignee if !explicit && word("unassigned") => Value::Unassigned,
        Field::Assignee if !explicit && word("anyone") => Value::Anyone,
        Field::Project | Field::Milestone | Field::Type if !explicit && word("none") => Value::NoneSet,
        Field::Project | Field::Milestone | Field::Type if !explicit && word("any") => Value::AnySet,
        _ => Value::Name(text.to_string()),
    };
    Ok(value)
}

/// Write one value for `field`, or `None` when that position can't hold it
/// (it would read back as something else).
pub(super) fn write_value(field: Field, v: &Value, explicit: bool) -> Option<Y> {
    let y = match v {
        Value::Cycle(CycleRef::Number(n)) => Y::Number((*n).into()),
        other => Y::String(other.label()),
    };
    (parse_value(field, &y, explicit).ok().as_ref() == Some(v)).then_some(y)
}
