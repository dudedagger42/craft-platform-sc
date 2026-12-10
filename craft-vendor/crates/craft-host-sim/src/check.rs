//! Checking messages against the shipped capability schemas.

use craft_addin_host::craft_channel::message::core::CapabilityVersion;
use serde_json::{Value, json};

/// The capability a method belongs to: `ui.describe` -> `ui`, `addin-commands.run` -> `addin-commands`.
pub fn capability_of(method: &str) -> Option<&str> {
    method.split_once('.').map(|(cap, _)| cap)
}

/// The `$defs` entry that describes a method's result, where the schemas define one.
pub fn result_def(method: &str) -> Option<(&'static str, &'static str)> {
    Some(match method {
        "core.hello" => ("core", "AddinHello"),
        "ui.modules" => ("ui", "Modules"),
        "ui.describe" => ("ui", "Snapshot"),
        "ui.intent" => ("ui", "Applied"),
        "addin-commands.list" => ("addin-commands", "List"),
        "workspace.list" => ("workspace", "ListResponse"),
        "goals.plan" => ("goals", "Plan"),
        "goals.evaluate" => ("goals", "EvaluateResult"),
        _ => return None,
    })
}

fn major_of(negotiated: &[CapabilityVersion], cap: &str) -> Option<u64> {
    if cap == "core" {
        return Some(1);
    }
    negotiated.iter().find(|c| c.name == cap).map(|c| u64::from(c.major))
}

/// Errors of a whole message (`kind`, `method`, `params`...) against its capability's schema.
/// Empty when valid or when no shipped schema covers the method (an add-in's own capability).
pub fn message(negotiated: &[CapabilityVersion], method: &str, envelope: &Value) -> Vec<String> {
    let Some(cap) = capability_of(method) else { return vec![] };
    let Some(major) = major_of(negotiated, cap) else { return vec![] };
    if craft_schema::schema(cap, major).is_none() {
        return vec![];
    }
    craft_schema::validate_message(cap, major, envelope)
}

/// A request envelope as it goes on the wire.
pub fn request_envelope(id: u64, method: &str, params: &Value) -> Value {
    json!({"kind": "request", "id": id, "method": method, "params": params})
}

/// A notification envelope as it goes on the wire.
pub fn notify_envelope(method: &str, params: &Value) -> Value {
    json!({"kind": "notify", "method": method, "params": params})
}

/// Errors of a result against the definition the schemas give it; empty when none is defined.
pub fn result(negotiated: &[CapabilityVersion], method: &str, result: &Value) -> Vec<String> {
    let Some((cap, def)) = result_def(method) else { return vec![] };
    let Some(major) = major_of(negotiated, cap) else { return vec![] };
    // `workspace@0` describes the whole response message, not just its result.
    if def == "ListResponse" {
        return craft_schema::validate_def(cap, major, def, &json!({"kind": "response", "id": 0, "result": result}));
    }
    craft_schema::validate_def(cap, major, def, result)
}

/// The capability whose shipped schema covers `method`, when there is one.
pub fn covered(negotiated: &[CapabilityVersion], method: &str) -> Option<String> {
    let cap = capability_of(method)?;
    let major = major_of(negotiated, cap)?;
    craft_schema::schema(cap, major).map(|_| cap.to_owned())
}

/// The capability whose schema checks `method`'s result, when a definition exists.
pub fn result_covered(negotiated: &[CapabilityVersion], method: &str) -> Option<String> {
    let (cap, _) = result_def(method)?;
    major_of(negotiated, cap).map(|_| cap.to_owned())
}
