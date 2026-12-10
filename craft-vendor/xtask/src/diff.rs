//! Additive diff between two versions of one capability major.
//!
//! Inside a major a capability only grows: new properties, new enum values, new oneOf variants,
//! new definitions. Every other keyword is frozen, both ways: narrowing breaks senders, widening
//! breaks receivers. Any growth must raise `x-craft.minor`.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::dialect::{self, is_annotation};

/// The check as the draft rule has it: major 0 may change freely.
pub fn diff(old: &Value, new: &Value) -> Vec<String> {
    diff_with(old, new, false)
}

/// The check with major-0 drafts held to the additive rules as well. Nothing is frozen, but a
/// draft that only grows cannot break an add-in or a host built against an earlier minor.
pub fn diff_strict(old: &Value, new: &Value) -> Vec<String> {
    diff_with(old, new, true)
}

fn diff_with(old: &Value, new: &Value, strict: bool) -> Vec<String> {
    let mut errs = Vec::new();
    let (oh, nh) = match (dialect::header(old), dialect::header(new)) {
        (Ok(o), Ok(n)) => (o, n),
        (Err(e), _) | (_, Err(e)) => return vec![format!("/: {e}")],
    };
    // Major 0 is a draft: it may change freely, and nothing released may require it. Strict
    // mode (CI) applies the rules to drafts too.
    if oh.major == 0 && nh.major == 0 && !strict {
        return errs;
    }
    if oh.capability != nh.capability || oh.major != nh.major {
        errs.push(format!("/: x-craft changed from {}@{} to {}@{}", oh.capability, oh.major, nh.capability, nh.major));
    }
    node(old, new, "", &mut errs);
    let empty = Map::new();
    let defs = |v: &Value| v.get("$defs").and_then(Value::as_object).cloned().unwrap_or_else(|| empty.clone());
    let (od, nd) = (defs(old), defs(new));
    for (name, o) in &od {
        match nd.get(name) {
            Some(n) => node(o, n, &format!("/$defs/{name}"), &mut errs),
            None => errs.push(format!("/$defs/{name}: definition removed")),
        }
    }
    if nh.minor < oh.minor {
        errs.push(format!("/: minor went down from {} to {}", oh.minor, nh.minor));
    } else if errs.is_empty() && nh.minor == oh.minor && strip(old) != strip(new) {
        errs.push(format!("/: the schema grew but x-craft.minor is still {}", nh.minor));
    }
    errs
}

fn node(old: &Value, new: &Value, path: &str, errs: &mut Vec<String>) {
    let (Some(o), Some(n)) = (old.as_object(), new.as_object()) else {
        if old != new {
            errs.push(format!("{path}/: changed"));
        }
        return;
    };
    let keys: BTreeSet<&String> =
        o.keys().chain(n.keys()).filter(|k| !is_annotation(k) && !matches!(k.as_str(), "$defs" | "x-craft" | "$schema" | "$id")).collect();
    for key in keys {
        let (ov, nv) = (o.get(key), n.get(key));
        match key.as_str() {
            "properties" => {
                let empty = Map::new();
                let op = ov.and_then(Value::as_object).unwrap_or(&empty);
                let np = nv.and_then(Value::as_object).unwrap_or(&empty);
                for (name, sub) in op {
                    match np.get(name) {
                        Some(nsub) => node(sub, nsub, &format!("{path}/properties/{name}"), errs),
                        None => errs.push(format!("{path}/: removed field `{name}`")),
                    }
                }
            }
            "required" => {
                let set = |v: Option<&Value>| -> BTreeSet<String> {
                    v.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
                };
                let (or, nr) = (set(ov), set(nv));
                for f in nr.difference(&or) {
                    errs.push(format!("{path}/: new required field `{f}`"));
                }
                for f in or.difference(&nr) {
                    errs.push(format!("{path}/: field `{f}` is no longer required"));
                }
            }
            "enum" | "oneOf" => match (ov.and_then(Value::as_array), nv.and_then(Value::as_array)) {
                (Some(oa), Some(na)) => {
                    for v in oa.iter().filter(|v| !na.contains(v)) {
                        let what = if key == "enum" { "enum value" } else { "oneOf variant" };
                        errs.push(format!("{path}/: removed {what} {v}"));
                    }
                }
                _ => errs.push(format!("{path}/: {key} {}", if ov.is_none() { "added" } else { "removed" })),
            },
            "items" => match (ov, nv) {
                (Some(oi), Some(ni)) => node(oi, ni, &format!("{path}/items"), errs),
                _ => errs.push(format!("{path}/: items {}", if ov.is_none() { "added" } else { "removed" })),
            },
            "type" => {
                if type_set(ov) != type_set(nv) {
                    errs.push(format!("{path}/: type changed from {} to {}", show(ov), show(nv)));
                }
            }
            _ => {
                if ov != nv {
                    errs.push(format!("{path}/: {key} changed from {} to {}", show(ov), show(nv)));
                }
            }
        }
    }
}

fn type_set(v: Option<&Value>) -> BTreeSet<String> {
    match v {
        Some(Value::String(s)) => [s.clone()].into(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => BTreeSet::new(),
    }
}

fn show(v: Option<&Value>) -> String {
    v.map_or_else(|| "nothing".to_owned(), Value::to_string)
}

/// The schema without annotations and without its version, to tell growth from rewording.
fn strip(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !is_annotation(k))
                .map(|(k, v)| {
                    if k == "x-craft" {
                        let mut h = v.clone();
                        if let Some(o) = h.as_object_mut() {
                            o.remove("minor");
                        }
                        (k.clone(), h)
                    } else if k == "properties" || k == "$defs" {
                        // Names here are data, not keywords: keep a property called `title`.
                        let inner = v.as_object().map(|o| o.iter().map(|(n, s)| (n.clone(), strip(s))).collect()).unwrap_or_default();
                        (k.clone(), Value::Object(inner))
                    } else {
                        (k.clone(), strip(v))
                    }
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(strip).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Value {
        json!({
            "x-craft": {"capability": "demo", "major": 1, "minor": 0},
            "oneOf": [{"$ref": "#/$defs/Msg"}],
            "$defs": {
                "Msg": {
                    "description": "A message.",
                    "type": "object",
                    "required": ["kind", "n"],
                    "properties": {
                        "kind": {"const": "msg"},
                        "n": {"type": "integer", "maximum": 10},
                        "level": {"enum": ["low", "high"]},
                        "title": {"type": "string"},
                        "list": {"type": "array", "items": {"type": "string"}}
                    }
                },
                "Other": {"type": "string"}
            }
        })
    }

    fn edit(f: impl FnOnce(&mut Value)) -> Value {
        let mut v = base();
        f(&mut v);
        v
    }

    fn msg(v: &mut Value) -> &mut Map<String, Value> {
        v.pointer_mut("/$defs/Msg").and_then(Value::as_object_mut).unwrap()
    }

    fn props(v: &mut Value) -> &mut Map<String, Value> {
        v.pointer_mut("/$defs/Msg/properties").and_then(Value::as_object_mut).unwrap()
    }

    fn bump(v: &mut Value) {
        v["x-craft"]["minor"] = json!(1);
    }

    #[test]
    fn breaking_changes_fail() {
        let cases: Vec<(&str, Value, &str)> = vec![
            ("removed field", edit(|v| drop(props(v).remove("level"))), "removed field `level`"),
            ("changed type", edit(|v| props(v)["n"]["type"] = json!("number")), "type changed"),
            ("nullable is a type change", edit(|v| props(v)["n"]["type"] = json!(["integer", "null"])), "type changed"),
            (
                "new required field",
                edit(|v| {
                    props(v).insert("x".into(), json!({"type": "string"}));
                    msg(v)["required"] = json!(["kind", "n", "x"]);
                }),
                "new required field `x`",
            ),
            ("no longer required", edit(|v| msg(v)["required"] = json!(["kind"])), "no longer required"),
            ("removed enum value", edit(|v| props(v)["level"]["enum"] = json!(["low"])), "removed enum value \"high\""),
            ("tighter bound", edit(|v| props(v)["n"]["maximum"] = json!(9)), "maximum changed"),
            ("looser bound", edit(|v| props(v)["n"]["maximum"] = json!(11)), "maximum changed"),
            ("new constraint", edit(|v| props(v)["title"]["maxLength"] = json!(5)), "maxLength changed"),
            ("const changed", edit(|v| props(v)["kind"]["const"] = json!("m")), "const changed"),
            ("items changed", edit(|v| props(v)["list"]["items"]["type"] = json!("integer")), "/properties/list/items/: type changed"),
            ("removed variant", edit(|v| v["oneOf"] = json!([{"$ref": "#/$defs/Other"}])), "removed oneOf variant"),
            ("removed definition", edit(|v| drop(v["$defs"].as_object_mut().unwrap().remove("Other"))), "definition removed"),
            ("enum added to open field", edit(|v| props(v)["title"]["enum"] = json!(["a"])), "enum added"),
            ("other capability", edit(|v| v["x-craft"]["capability"] = json!("demo2")), "x-craft changed"),
            ("other major", edit(|v| v["x-craft"]["major"] = json!(2)), "x-craft changed"),
            ("minor down", edit(|v| v["x-craft"]["minor"] = json!(0)), ""),
        ];
        for (name, new, want) in cases {
            let mut new = new;
            if name != "minor down" {
                bump(&mut new);
            }
            let errs = if name == "minor down" { diff(&edit(bump), &new) } else { diff(&base(), &new) };
            assert!(!errs.is_empty() && errs.iter().any(|e| e.contains(want)), "{name}: {errs:?}");
        }
    }

    #[test]
    fn additions_pass_with_a_minor_bump() {
        let cases: Vec<(&str, Value)> = vec![
            ("new optional field", edit(|v| drop(props(v).insert("extra".into(), json!({"type": "boolean"}))))),
            ("new enum value", edit(|v| props(v)["level"]["enum"] = json!(["low", "high", "max"]))),
            ("new variant", edit(|v| v["oneOf"] = json!([{"$ref": "#/$defs/Msg"}, {"$ref": "#/$defs/Other"}]))),
            ("new definition", edit(|v| drop(v["$defs"].as_object_mut().unwrap().insert("New".into(), json!({"type": "null"}))))),
        ];
        for (name, new) in cases {
            let mut bumped = new.clone();
            bump(&mut bumped);
            assert_eq!(diff(&base(), &bumped), Vec::<String>::new(), "{name}");
            if strip(&new) != strip(&base()) {
                assert!(diff(&base(), &new).iter().any(|e| e.contains("minor is still 0")), "{name} without a bump");
            }
        }
    }

    #[test]
    fn major_zero_is_a_draft() {
        let draft = |v: &mut Value| v["x-craft"]["major"] = json!(0);
        let new = edit(|v| {
            draft(v);
            drop(props(v).remove("level"));
        });
        assert_eq!(diff(&edit(draft), &new), Vec::<String>::new());
    }

    #[test]
    fn strict_mode_holds_a_draft_to_the_additive_rules() {
        let draft = |v: &mut Value| v["x-craft"]["major"] = json!(0);
        let broken = edit(|v| {
            draft(v);
            drop(props(v).remove("level"));
            bump(v);
        });
        assert_eq!(diff(&edit(draft), &broken), Vec::<String>::new());
        assert!(diff_strict(&edit(draft), &broken).iter().any(|e| e.contains("removed field `level`")));
        let tighter = edit(|v| {
            draft(v);
            props(v)["n"]["maximum"] = json!(9);
            bump(v);
        });
        assert!(diff_strict(&edit(draft), &tighter).iter().any(|e| e.contains("maximum changed")));
        let grown_unbumped = edit(|v| {
            draft(v);
            drop(props(v).insert("extra".into(), json!({"type": "boolean"})));
        });
        assert!(diff_strict(&edit(draft), &grown_unbumped).iter().any(|e| e.contains("minor is still 0")));
        let grown = edit(|v| {
            draft(v);
            drop(props(v).insert("extra".into(), json!({"type": "boolean"})));
            bump(v);
        });
        assert_eq!(diff_strict(&edit(draft), &grown), Vec::<String>::new());
    }

    #[test]
    fn rewording_needs_no_bump() {
        let reworded = edit(|v| {
            msg(v)["description"] = json!("A message, reworded.");
            props(v)["n"]["title"] = json!("Count");
        });
        assert_eq!(diff(&base(), &reworded), Vec::<String>::new());
        assert_eq!(diff(&base(), &base()), Vec::<String>::new());
    }

    #[test]
    fn a_field_named_like_an_annotation_is_still_a_field() {
        let new = edit(|v| drop(props(v).remove("title")));
        assert!(diff(&base(), &new).iter().any(|e| e.contains("removed field `title`")));
    }
}
