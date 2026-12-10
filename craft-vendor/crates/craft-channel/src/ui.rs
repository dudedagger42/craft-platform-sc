//! `ui@0` (draft): add-in panels drawn by the host.
//!
//! A module's tree is a `solidcraft-ui-intent` `Node` in its JSON form, limited to the kinds in
//! [`WIRE_KINDS`]; the host validates it before drawing. Every node id starts with the module id,
//! and the root's id is the module id, so the host can route intents by their first segment.
//!
//! | method | kind | direction |
//! |---|---|---|
//! | `ui.modules` | request | host -> add-in: the modules it shows |
//! | `ui.describe` | request | host -> add-in: a module's current snapshot |
//! | `ui.intent` | request | host -> add-in: one user input, answered with `Applied` |
//! | `ui.snapshot` | notify | add-in -> host: a module changed on its own (progress, a result) |
//!
//! Intents carry a per-module sequence number; `Applied.through_seq` acknowledges it. The host
//! drops a snapshot whose `seq` is older than the one it holds, and an intent whose `instance`
//! is not the module's current one.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "ui";
pub const MAJOR: u32 = 0;
pub const MINOR: u32 = 1;

pub const MODULES: &str = "ui.modules";
pub const DESCRIBE: &str = "ui.describe";
pub const INTENT: &str = "ui.intent";
pub const SNAPSHOT: &str = "ui.snapshot";

/// The node kinds of the pinned wire profile (ui-intent at SolidCraft v0.58.0).
pub const WIRE_KINDS: &[&str] = &["group", "text", "readout", "action", "action_set", "separator", "value", "notice", "progress"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDecl {
    pub id: String,
    pub title: String,
    /// A ui-intent role in snake case; add-in panels use `tool_panel`.
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modules {
    pub modules: Vec<ModuleDecl>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Describe {
    pub module: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub module: String,
    pub instance: u64,
    pub seq: u64,
    pub root: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Intent {
    pub module: String,
    pub instance: u64,
    pub seq: u64,
    pub node: String,
    /// ui-intent `Act` JSON: `"activate"`, `{"set": {"text": "x"}}`, ...
    pub act: Value,
    /// `live`, `commit` or `cancel`.
    pub phase: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Applied {
    pub through_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Snapshot>,
}

/// The node kinds a tree uses that are outside the wire profile, or a reason it is malformed.
pub fn check_tree(module: &str, root: &Value) -> Result<(), String> {
    if root.get("id").and_then(Value::as_str) != Some(module) {
        return Err(format!("the root's id is not `{module}`"));
    }
    let mut stack = vec![(root, 0usize)];
    let mut count = 0usize;
    while let Some((node, depth)) = stack.pop() {
        count += 1;
        if count > 10_000 || depth > 64 {
            return Err("the tree is larger than 10,000 nodes or deeper than 64".into());
        }
        let id = node.get("id").and_then(Value::as_str).ok_or("a node has no id")?;
        if id != module && !id.strip_prefix(module).is_some_and(|rest| rest.starts_with('/')) {
            return Err(format!("node `{id}` is outside module `{module}`"));
        }
        let kind = node.get("kind").ok_or_else(|| format!("node `{id}` has no kind"))?;
        let name = match kind {
            Value::String(s) => s.as_str(),
            Value::Object(o) if o.len() == 1 => o.keys().next().map(String::as_str).unwrap_or_default(),
            _ => return Err(format!("node `{id}` has a malformed kind")),
        };
        if !WIRE_KINDS.contains(&name) {
            return Err(format!("node `{id}` uses kind `{name}`, outside the ui@0 wire profile"));
        }
        let children = kind.get(name).and_then(|k| k.get("children")).and_then(Value::as_array);
        stack.extend(children.into_iter().flatten().map(|c| (c, depth + 1)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(id: &str) -> Value {
        json!({"id": id, "kind": {"text": {"role": "body", "text": {"user": "hi"}}}})
    }

    #[test]
    fn trees_are_checked() {
        let ok = json!({"id": "echo.panel", "kind": {"group": {"purpose": "section", "label": null, "children": [text("echo.panel/a"), {"id": "echo.panel/s", "kind": "separator"}]}}});
        assert_eq!(check_tree("echo.panel", &ok), Ok(()));
        let cases = [
            (text("other"), "root's id"),
            (json!({"id": "echo.panel", "kind": {"group": {"children": [text("other.panel/a")]}}}), "outside module"),
            (json!({"id": "echo.panel", "kind": {"canvas": {}}}), "kind `canvas`"),
            (json!({"id": "echo.panel"}), "no kind"),
            (json!({"id": "echo.panel", "kind": {"group": {"children": [{"kind": "separator"}]}}}), "no id"),
            (json!({"id": "echo.panel", "kind": {"a": 1, "b": 2}}), "malformed"),
        ];
        for (tree, want) in cases {
            let err = check_tree("echo.panel", &tree).unwrap_err();
            assert!(err.contains(want), "{err}");
        }
        let mut deep = text("echo.panel/x");
        for _ in 0..70 {
            deep = json!({"id": "echo.panel", "kind": {"group": {"children": [deep]}}});
        }
        assert!(check_tree("echo.panel", &deep).unwrap_err().contains("deeper"));
    }
}
