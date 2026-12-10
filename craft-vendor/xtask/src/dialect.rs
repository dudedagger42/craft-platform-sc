//! The JSON Schema dialect capability files are written in, and a validator for it.
//!
//! A deliberately small subset of JSON Schema 2020-12, so that the additive diff can reason
//! about every keyword and so that a capability can be implemented in any language from the
//! file alone. Anything outside the subset is a schema error.

use serde_json::{Map, Value};

const ANNOTATIONS: &[&str] = &["title", "description", "$comment"];
const ROOT_ONLY: &[&str] = &["$schema", "$id", "x-craft", "$defs"];
const NODE: &[&str] = &[
    "$ref",
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "const",
    "oneOf",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "format",
];
const TYPES: &[&str] = &["object", "array", "string", "integer", "number", "boolean", "null"];
pub const FORMATS: &[&str] = &["craft-id", "craft-name"];
const MAX_DEPTH: usize = 256;

pub fn is_annotation(key: &str) -> bool {
    ANNOTATIONS.contains(&key)
}

/// The `x-craft` header: which capability and version a file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub capability: String,
    pub major: u64,
    pub minor: u64,
}

pub fn header(root: &Value) -> Result<Header, String> {
    let h = root.get("x-craft").ok_or("missing x-craft header")?;
    let capability = h.get("capability").and_then(Value::as_str).ok_or("x-craft.capability must be a string")?;
    let major = h.get("major").and_then(Value::as_u64).ok_or("x-craft.major must be a non-negative integer")?;
    let minor = h.get("minor").and_then(Value::as_u64).ok_or("x-craft.minor must be a non-negative integer")?;
    if !is_name(capability) {
        return Err(format!("x-craft.capability `{capability}` is not a capability name"));
    }
    Ok(Header { capability: capability.to_owned(), major, minor })
}

/// Checks that a schema stays inside the dialect. Errors carry a JSON-pointer-like path.
pub fn check(root: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    let Some(obj) = root.as_object() else { return vec!["/: a schema must be an object".into()] };
    if let Err(e) = header(root) {
        errs.push(format!("/: {e}"));
    }
    let defs = obj.get("$defs").map(|d| d.as_object().cloned().unwrap_or_default()).unwrap_or_default();
    if obj.get("$defs").is_some_and(|d| !d.is_object()) {
        errs.push("/$defs: must be an object".into());
    }
    for (name, def) in &defs {
        let path = format!("/$defs/{name}");
        if def.as_object().is_some_and(|d| d.contains_key("$ref")) {
            errs.push(format!("{path}: a definition cannot be a bare $ref"));
        }
        check_node(def, &defs, &path, false, &mut errs);
    }
    check_node(root, &defs, "", true, &mut errs);
    errs
}

fn check_node(node: &Value, defs: &Map<String, Value>, path: &str, root: bool, errs: &mut Vec<String>) {
    let Some(obj) = node.as_object() else {
        errs.push(format!("{path}/: a schema node must be an object"));
        return;
    };
    let mut err = |m: String| errs.push(format!("{path}/: {m}"));
    for key in obj.keys() {
        let known = NODE.contains(&key.as_str()) || is_annotation(key) || (root && ROOT_ONLY.contains(&key.as_str()));
        if !known {
            err(format!("keyword `{key}` is outside the dialect"));
        }
    }
    if let Some(r) = obj.get("$ref") {
        match r.as_str().and_then(|r| r.strip_prefix("#/$defs/")) {
            Some(name) if defs.contains_key(name) => {}
            _ => err(format!("$ref {r} does not name a definition")),
        }
        if obj.keys().any(|k| k != "$ref" && !is_annotation(k) && !(root && ROOT_ONLY.contains(&k.as_str()))) {
            err("$ref cannot be combined with other keywords".into());
        }
    }
    if let Some(t) = obj.get("type") {
        let ok = match t {
            Value::String(s) => TYPES.contains(&s.as_str()),
            Value::Array(a) => !a.is_empty() && a.iter().all(|s| s.as_str().is_some_and(|s| TYPES.contains(&s))),
            _ => false,
        };
        if !ok {
            err(format!("type {t} is not a type or list of types"));
        }
    }
    if let Some(p) = obj.get("properties") {
        match p.as_object() {
            Some(props) => {
                for (name, sub) in props {
                    check_node(sub, defs, &format!("{path}/properties/{name}"), false, errs);
                }
            }
            None => errs.push(format!("{path}/: properties must be an object")),
        }
    }
    let mut err = |m: String| errs.push(format!("{path}/: {m}"));
    if let Some(r) = obj.get("required") {
        let props = obj.get("properties").and_then(Value::as_object);
        match r.as_array() {
            Some(list) => {
                for name in list {
                    if !name.as_str().is_some_and(|n| props.is_some_and(|p| p.contains_key(n))) {
                        err(format!("required {name} is not a declared property"));
                    }
                }
            }
            None => err("required must be an array".into()),
        }
    }
    if obj.get("enum").is_some_and(|e| !e.as_array().is_some_and(|a| !a.is_empty())) {
        err("enum must be a non-empty array".into());
    }
    if let Some(one_of) = obj.get("oneOf") {
        let ok = one_of
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(|v| v.as_object().is_some_and(|o| o.len() == 1 && o.contains_key("$ref"))));
        if !ok {
            err("oneOf must be a non-empty list of {\"$ref\": ...} only".into());
        }
    }
    for k in ["minimum", "maximum"] {
        if obj.get(k).is_some_and(|v| !v.is_number()) {
            err(format!("{k} must be a number"));
        }
    }
    for k in ["minLength", "maxLength", "minItems", "maxItems"] {
        if obj.get(k).is_some_and(|v| !v.is_u64()) {
            err(format!("{k} must be a non-negative integer"));
        }
    }
    if let Some(f) = obj.get("format")
        && !f.as_str().is_some_and(|f| FORMATS.contains(&f))
    {
        err(format!("format {f} is not one of {FORMATS:?}"));
    }
    if let Some(one_of) = obj.get("oneOf").and_then(Value::as_array) {
        for (i, v) in one_of.iter().enumerate() {
            check_node(v, defs, &format!("{path}/oneOf/{i}"), false, errs);
        }
    }
    if let Some(items) = obj.get("items") {
        check_node(items, defs, &format!("{path}/items"), false, errs);
    }
}

/// Validates an instance against a schema that passed [`check`].
pub fn validate(root: &Value, instance: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    validate_node(root, root, instance, "", 0, &mut errs);
    errs
}

/// Validates an instance against one definition of the schema.
pub fn validate_def(root: &Value, def: &str, instance: &Value) -> Vec<String> {
    if root.get("$defs").and_then(|d| d.get(def)).is_none() {
        return vec![format!("/: no definition `{def}`")];
    }
    let mut errs = Vec::new();
    validate_node(root, &serde_json::json!({ "$ref": format!("#/$defs/{def}") }), instance, "", 0, &mut errs);
    errs
}

fn validate_node(root: &Value, node: &Value, v: &Value, path: &str, depth: usize, errs: &mut Vec<String>) {
    if depth > MAX_DEPTH {
        errs.push(format!("{path}/: nested deeper than {MAX_DEPTH}"));
        return;
    }
    let Some(obj) = node.as_object() else { return };
    if let Some(name) = obj.get("$ref").and_then(Value::as_str).and_then(|r| r.strip_prefix("#/$defs/")) {
        if let Some(def) = root.get("$defs").and_then(|d| d.get(name)) {
            validate_node(root, def, v, path, depth + 1, errs);
        }
        return;
    }
    let mut err = |m: String| errs.push(format!("{path}/: {m}"));
    if let Some(t) = obj.get("type") {
        let types: Vec<&str> = match t {
            Value::String(s) => vec![s.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        if !types.iter().any(|t| has_type(v, t)) {
            err(format!("expected {t}, found {}", type_name(v)));
            return;
        }
    }
    if let Some(c) = obj.get("const")
        && c != v
    {
        err(format!("expected {c}"));
    }
    if let Some(e) = obj.get("enum").and_then(Value::as_array)
        && !e.contains(v)
    {
        err(format!("{v} is not one of {}", Value::Array(e.clone())));
    }
    let bound = |k: &str| obj.get(k).and_then(Value::as_u64).map(|n| n as usize);
    match v {
        Value::Object(map) => {
            for name in obj.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                if !map.contains_key(name) {
                    err(format!("missing required `{name}`"));
                }
            }
            if let Some(props) = obj.get("properties").and_then(Value::as_object) {
                for (name, sub) in props {
                    if let Some(field) = map.get(name) {
                        validate_node(root, sub, field, &format!("{path}/{name}"), depth + 1, errs);
                    }
                }
            }
        }
        Value::Array(items) => {
            if bound("minItems").is_some_and(|m| items.len() < m) || bound("maxItems").is_some_and(|m| items.len() > m) {
                err(format!("{} items is outside the allowed count", items.len()));
            }
            if let Some(item) = obj.get("items") {
                for (i, x) in items.iter().enumerate() {
                    validate_node(root, item, x, &format!("{path}/{i}"), depth + 1, errs);
                }
            }
        }
        Value::String(s) => {
            let n = s.chars().count();
            if bound("minLength").is_some_and(|m| n < m) || bound("maxLength").is_some_and(|m| n > m) {
                err(format!("length {n} is outside the allowed length"));
            }
            match obj.get("format").and_then(Value::as_str) {
                Some("craft-id") if !is_id(s) => err(format!("`{s}` is not a craft-id (namespace.name, lowercase)")),
                Some("craft-name") if !is_name(s) => err(format!("`{s}` is not a craft-name")),
                _ => {}
            }
        }
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(f64::NAN);
            if obj.get("minimum").and_then(Value::as_f64).is_some_and(|m| !(x >= m))
                || obj.get("maximum").and_then(Value::as_f64).is_some_and(|m| !(x <= m))
            {
                err(format!("{n} is out of range"));
            }
        }
        _ => {}
    }
    if let Some(one_of) = obj.get("oneOf").and_then(Value::as_array) {
        let mut matched = 0;
        let mut closest: Option<Vec<String>> = None;
        for sub in one_of {
            let mut sub_errs = Vec::new();
            validate_node(root, sub, v, path, depth + 1, &mut sub_errs);
            if sub_errs.is_empty() {
                matched += 1;
            } else if closest.as_ref().is_none_or(|c| sub_errs.len() < c.len()) {
                closest = Some(sub_errs);
            }
        }
        match matched {
            1 => {}
            0 => errs.push(format!("{path}/: matches none of oneOf (closest: {})", closest.unwrap_or_default().join("; "))),
            n => errs.push(format!("{path}/: matches {n} of oneOf, needs exactly one")),
        }
    }
}

fn has_type(v: &Value, t: &str) -> bool {
    match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "number" => v.is_number(),
        "integer" => v.is_i64() || v.is_u64() || v.as_f64().is_some_and(|f| f.fract() == 0.0),
        _ => false,
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn is_segment(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|c| c.is_ascii_lowercase()) && c.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub fn is_id(s: &str) -> bool {
    s.len() <= 128 && s.split('.').count() >= 2 && s.split('.').all(is_segment)
}

pub fn is_name(s: &str) -> bool {
    s.len() <= 64 && s.starts_with(|c: char| c.is_ascii_lowercase()) && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "x-craft": {"capability": "demo", "major": 1, "minor": 0},
            "oneOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/B"}],
            "$defs": {
                "A": {"type": "object", "required": ["kind", "n"], "properties": {
                    "kind": {"const": "a"},
                    "n": {"type": "integer", "minimum": 0, "maximum": 10},
                    "tags": {"type": "array", "maxItems": 2, "items": {"type": "string", "format": "craft-name"}}
                }},
                "B": {"type": "object", "required": ["kind"], "properties": {
                    "kind": {"const": "b"},
                    "code": {"type": "string", "format": "craft-id", "maxLength": 20},
                    "level": {"enum": ["x", "y"]},
                    "opt": {"type": ["string", "null"]}
                }}
            }
        })
    }

    #[test]
    fn dialect_accepts_the_subset() {
        assert_eq!(check(&schema()), Vec::<String>::new());
    }

    #[test]
    fn dialect_rejects_everything_else() {
        let cases = [
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "pattern": "x"}), "outside the dialect"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "$ref": "#/$defs/Nope"}), "does not name"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "type": "float"}), "not a type"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "required": ["a"]}), "not a declared property"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "oneOf": [{"type": "string"}]}), "oneOf must be"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "enum": []}), "enum must be"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "format": "email"}), "format"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "maxLength": -1}), "non-negative"),
            (json!({"x-craft": {"capability": "D", "major": 1, "minor": 0}}), "capability name"),
            (json!({"type": "object"}), "x-craft"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "properties": {"a": {"$defs": {}}}}), "outside the dialect"),
            (json!({"x-craft": {"capability": "d", "major": 1, "minor": 0}, "$defs": {"A": {"$ref": "#/$defs/A"}}}), "bare $ref"),
            (json!([]), "must be an object"),
        ];
        for (s, want) in cases {
            let errs = check(&s);
            assert!(errs.iter().any(|e| e.contains(want)), "{s}: {errs:?}");
        }
    }

    #[test]
    fn validates_instances() {
        let s = schema();
        let good = [
            json!({"kind": "a", "n": 3}),
            json!({"kind": "a", "n": 10, "tags": ["mesh", "ui-2"], "unknown": true}),
            json!({"kind": "b", "code": "core.x", "level": "y", "opt": null}),
        ];
        for g in good {
            assert_eq!(validate(&s, &g), Vec::<String>::new(), "{g}");
        }
        let bad = [
            (json!({"kind": "a"}), "missing required `n`"),
            (json!({"kind": "a", "n": 1.5}), "expected \"integer\""),
            (json!({"kind": "a", "n": 11}), "out of range"),
            (json!({"kind": "a", "n": 1, "tags": ["a", "b", "c"]}), "allowed count"),
            (json!({"kind": "a", "n": 1, "tags": ["Bad"]}), "craft-name"),
            (json!({"kind": "b", "code": "nodot"}), "craft-id"),
            (json!({"kind": "b", "level": "z"}), "not one of"),
            (json!({"kind": "b", "opt": 1}), "expected"),
            (json!({"kind": "c"}), "none of oneOf"),
            (json!("text"), "none of oneOf"),
        ];
        for (b, want) in bad {
            let errs = validate(&s, &b);
            assert!(errs.iter().any(|e| e.contains(want)), "{b}: {errs:?}");
        }
    }

    #[test]
    fn ambiguous_one_of_is_an_error() {
        let s = json!({
            "x-craft": {"capability": "d", "major": 1, "minor": 0},
            "oneOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/B"}],
            "$defs": {"A": {"type": "object"}, "B": {"type": "object"}}
        });
        assert!(validate(&s, &json!({}))[0].contains("matches 2"));
    }

    #[test]
    fn self_reference_stops_at_the_depth_limit() {
        let s = json!({
            "x-craft": {"capability": "d", "major": 1, "minor": 0},
            "$ref": "#/$defs/A",
            "$defs": {"A": {"oneOf": [{"$ref": "#/$defs/A"}]}}
        });
        assert!(check(&s).is_empty());
        assert!(!validate(&s, &json!(1)).is_empty());
    }
}
