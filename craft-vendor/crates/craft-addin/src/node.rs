//! Builders for the ui@0 wire profile: ui-intent `Node` JSON (SolidCraft v0.58.0) for the kinds
//! add-in panels use. Ids are `<module>/<path>`; the root's id is the module id.

use serde_json::{Value, json};

fn user(s: &str) -> Value {
    json!({ "user": s })
}

fn node(id: &str, kind: Value) -> Value {
    json!({ "id": id, "kind": kind })
}

pub fn section(id: &str, label: Option<&str>, children: Vec<Value>) -> Value {
    node(id, json!({ "group": { "purpose": "section", "label": label.map(user), "children": children } }))
}

pub fn heading(id: &str, text: &str) -> Value {
    node(id, json!({ "text": { "role": "heading", "text": user(text) } }))
}

pub fn body(id: &str, text: &str) -> Value {
    node(id, json!({ "text": { "role": "body", "text": user(text) } }))
}

pub fn readout(id: &str, label: &str, value: &str) -> Value {
    node(id, json!({ "readout": { "label": user(label), "value": user(value) } }))
}

pub fn separator(id: &str) -> Value {
    node(id, json!("separator"))
}

/// A button. `disabled` is the reason it cannot be used now, shown to the user.
pub fn action(id: &str, label: &str, command: &str, disabled: Option<&str>) -> Value {
    let availability = match disabled {
        Some(reason) => json!({ "disabled": user(reason) }),
        None => json!("enabled"),
    };
    node(
        id,
        json!({ "action": {
            "label": user(label), "icon": null, "action": { "command": { "id": command, "params": null } },
            "availability": availability, "checked": null, "pressed": false, "busy": false, "help": null, "shortcut": null
        } }),
    )
}

fn value(id: &str, label: &str, ty: Value, data: Value, revision: u64) -> Value {
    node(
        id,
        json!({ "value": {
            "label": user(label), "ty": ty, "value": data, "revision": revision,
            "availability": "enabled", "commit": "on_submit", "help": null
        } }),
    )
}

/// Value fields carry a `revision`: raise it only when the add-in changes the value itself.
/// The host keeps the user's edit buffer while the revision is the one it last saw, so raising
/// it for the user's own `Set` would throw their typing away.
pub fn text_field(id: &str, label: &str, text: &str, revision: u64) -> Value {
    value(id, label, json!("text"), json!({ "text": text }), revision)
}

pub fn number_field(id: &str, label: &str, number: f64, unit: Option<&str>, min: Option<f64>, max: Option<f64>, revision: u64) -> Value {
    value(id, label, json!({ "number": { "unit": unit, "min": min, "max": max, "step": null } }), json!({ "number": number }), revision)
}

/// One-of choice; `options` are `(id, label)`.
pub fn choice(id: &str, label: &str, options: &[(&str, &str)], selected: &str, revision: u64) -> Value {
    let options: Vec<Value> = options.iter().map(|(o, l)| json!({ "id": o, "label": user(l), "icon": null, "availability": "enabled" })).collect();
    value(id, label, json!({ "choice": { "options": options, "cardinality": "one" } }), json!({ "choice": [selected] }), revision)
}

/// `severity`: `info`, `warning` or `error`.
pub fn notice(id: &str, severity: &str, text: &str) -> Value {
    node(id, json!({ "notice": { "severity": severity, "text": user(text), "actions": [], "lifetime": "persistent" } }))
}

pub fn progress(id: &str, label: &str, fraction: Option<f64>) -> Value {
    node(id, json!({ "progress": { "label": user(label), "fraction": fraction } }))
}

/// The value an intent sets, for the common kinds: `{"set": {"text": "x"}}` -> `"x"`.
pub fn set_value(act: &Value) -> Option<&Value> {
    act.get("set")?.as_object()?.values().next()
}

pub fn is_activate(act: &Value) -> bool {
    act.as_str() == Some("activate")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builders_stay_inside_the_wire_profile() {
        let tree = section(
            "m",
            Some("Panel"),
            vec![
                heading("m/h", "Title"),
                body("m/b", "Text"),
                readout("m/r", "Peak", "213 MPa"),
                separator("m/s"),
                action("m/a", "Run", "demo.run", None),
                action("m/d", "Stop", "demo.stop", Some("Nothing is running.")),
                text_field("m/t", "Name", "x", 1),
                number_field("m/n", "Force", 10.0, Some("N"), Some(0.0), None, 1),
                choice("m/c", "Material", &[("steel", "Steel"), ("al", "Aluminium")], "steel", 1),
                notice("m/w", "warning", "Coarse mesh"),
                progress("m/p", "Solving", Some(0.5)),
            ],
        );
        assert_eq!(craft_channel::ui::check_tree("m", &tree), Ok(()));
    }

    #[test]
    fn reads_intents() {
        assert_eq!(set_value(&json!({"set": {"text": "hi"}})), Some(&json!("hi")));
        assert_eq!(set_value(&json!("activate")), None);
        assert!(is_activate(&json!("activate")));
        assert!(!is_activate(&json!({"set": {"bool": true}})));
    }
}
