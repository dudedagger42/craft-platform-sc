//! The Craft capability schemas and a validator for them. DRAFT: the Craft add-in protocol is
//! at major 0 and may change in any way until a design is agreed.
//!
//! [`dialect`] is the small JSON Schema subset the schema files are written in, with a
//! validator (`cargo xtask check-schemas` and `craft-conform` both use it). [`SCHEMAS`] holds
//! the shipped schema files (`schemas/<name>-<major>.json` in this crate, copies of
//! `capabilities/<name>/<major>.json` that `cargo xtask toolkit --check` keeps in step; `toolkit/schemas/` holds
//! the same files for readers), so a tool
//! can check a message without finding the files on disk.

pub mod dialect;

use serde_json::Value;

/// One shipped schema: capability name, major, and the file's text.
pub const SCHEMAS: &[(&str, u64, &str)] = &[
    ("core", 1, include_str!("../schemas/core-1.json")),
    ("ui", 0, include_str!("../schemas/ui-0.json")),
    ("addin-commands", 0, include_str!("../schemas/addin-commands-0.json")),
    ("workspace", 0, include_str!("../schemas/workspace-0.json")),
    ("design", 0, include_str!("../schemas/design-0.json")),
    ("values", 0, include_str!("../schemas/values-0.json")),
    ("overlay", 0, include_str!("../schemas/overlay-0.json")),
    ("goals", 0, include_str!("../schemas/goals-0.json")),
];

/// The schema of `name@major`, parsed; `None` for a capability this toolkit does not ship.
pub fn schema(name: &str, major: u64) -> Option<Value> {
    let (_, _, text) = SCHEMAS.iter().find(|(n, m, _)| *n == name && *m == major)?;
    serde_json::from_str(text).ok()
}

/// Checks one whole message (`{"kind": ..., "method": ...}`) against the schema of the
/// capability its method belongs to. Empty means valid.
pub fn validate_message(name: &str, major: u64, message: &Value) -> Vec<String> {
    match schema(name, major) {
        Some(root) => dialect::validate(&root, message),
        None => vec![format!("no schema for {name}@{major}")],
    }
}

/// Checks a value against one `$defs` entry of `name@major` (a method's result, say).
pub fn validate_def(name: &str, major: u64, def: &str, value: &Value) -> Vec<String> {
    match schema(name, major) {
        Some(root) => dialect::validate_def(&root, def, value),
        None => vec![format!("no schema for {name}@{major}")],
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_schema_parses_and_is_in_the_dialect() {
        for (name, major, _) in SCHEMAS {
            let root = schema(name, *major).unwrap_or_else(|| panic!("{name}@{major} does not parse"));
            assert!(dialect::check(&root).is_empty(), "{name}@{major}");
            let h = dialect::header(&root).unwrap();
            assert_eq!((h.capability.as_str(), h.major), (*name, *major));
        }
    }

    #[test]
    fn schemas_lists_every_shipped_file_and_no_other() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|n| n.ends_with(".json"))
            .collect();
        on_disk.sort();
        let mut listed: Vec<String> = SCHEMAS.iter().map(|(n, m, _)| format!("{n}-{m}.json")).collect();
        listed.sort();
        assert_eq!(on_disk, listed, "a schema file in schemas/ must be in SCHEMAS (and the other way round)");
    }

    #[test]
    fn a_ping_validates() {
        let ping = serde_json::json!({"kind": "request", "id": 1, "method": "core.ping", "params": {}});
        assert!(validate_message("core", 1, &ping).is_empty(), "{:?}", validate_message("core", 1, &ping));
        let bad = serde_json::json!({"kind": "request", "id": -1, "method": "core.ping"});
        assert!(!validate_message("core", 1, &bad).is_empty());
    }
}
