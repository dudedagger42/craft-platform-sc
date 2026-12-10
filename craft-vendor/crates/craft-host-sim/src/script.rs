//! Scripted scenarios: a JSON file of steps (requests, notifications, waits) with the shape each
//! answer must have. YAML is not supported; the format is plain JSON.
//!
//! ```json
//! { "name": "echo",
//!   "steps": [
//!     { "call": "ui.modules", "expect": { "ok": { "modules": { "$each": { "id": "$string" }, "$min": 1 } } } },
//!     { "call": "addin-commands.run", "params": { "name": "say", "params": { "text": "" } },
//!       "expect": { "error": { "class": "refusal", "code": "echo.empty" } } },
//!     { "call": "addin-commands.run", "params": { "name": "slow" }, "cancel_after_ms": 300,
//!       "expect": { "error": { "class": "stopped", "code": "core.cancelled" } } },
//!     { "notify": "design.selection", "params": { "faces": [] } },
//!     { "expect_notify": { "method": "ui.snapshot", "within_ms": 2000 } },
//!     { "health": "responsive" }, { "sleep_ms": 100 }, { "restart": true }, { "kill": true }
//!   ] }
//! ```
//!
//! A step does one of `call`, `notify`, `sleep_ms`, `health`, `restart`, `kill`, or only
//! `expect_notify`. `name` labels it. `expect` is `{"ok": <shape>}` or `{"error": <shape>}`; a
//! `call` without `expect` must succeed. Anything the add-in sends that breaks its capability's
//! schema fails the step. `expect_notify` (an object or a list of them) waits for a notification
//! of that method (`within_ms`, default 2000) whose params match the optional `shape`.
//!
//! A shape is JSON that the answer must contain: objects match key by key (extra keys are fine),
//! arrays match position by position, `{"$each": shape, "$min": n}` makes every element of an array
//! match, other values must be equal. Strings `"$any"`, `"$string"`, `"$number"`, `"$integer"`,
//! `"$bool"`, `"$array"`, `"$object"`, `"$null"` and `"$nonempty"` match by type.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::launch::{describe, failure_json};
use crate::session::Session;

#[derive(Debug, Clone)]
pub struct StepResult {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

/// Parses a script file; the error names what is wrong.
pub fn parse(text: &str) -> Result<Value, String> {
    let script: Value = serde_json::from_str(text).map_err(|e| format!("the script is not JSON: {e}"))?;
    let steps = script.get("steps").and_then(Value::as_array).ok_or("the script needs a `steps` array")?;
    for (i, s) in steps.iter().enumerate() {
        let known = ["call", "notify", "sleep_ms", "health", "restart", "kill", "expect_notify"];
        if !known.iter().any(|k| s.get(*k).is_some()) {
            return Err(format!("step {}: needs one of {}", i + 1, known.join(", ")));
        }
    }
    Ok(script)
}

/// Runs the steps against a started session.
pub fn run(session: &mut Session, script: &Value) -> Vec<StepResult> {
    let mut results = Vec::new();
    let steps = script.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
    for (i, step) in steps.iter().enumerate() {
        let name = step.get("name").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| default_name(i, step));
        let started = Instant::now();
        let problems_before = session.problems.len();
        let seen_before = session.seen_mark();
        let mut errs = Vec::new();
        run_step(session, step, seen_before, &mut errs);
        if let Some(p) = session.problems.get(problems_before..) {
            errs.extend(p.iter().map(|p| format!("schema: {p}")));
        }
        let passed = errs.is_empty();
        let detail = if passed { format!("{} ms", started.elapsed().as_millis()) } else { errs.join("; ") };
        session.emit(json!({"event": "step", "n": i + 1, "name": name, "passed": passed, "detail": detail}));
        results.push(StepResult { name, passed, detail });
    }
    let failed = results.iter().filter(|r| !r.passed).count();
    session.emit(json!({"event": "script", "passed": results.len() - failed, "failed": failed}));
    results
}

fn default_name(i: usize, step: &Value) -> String {
    for k in ["call", "notify", "sleep_ms", "health", "restart", "kill", "expect_notify"] {
        if let Some(v) = step.get(k) {
            return match v.as_str() {
                Some(s) => format!("{} {k} {s}", i + 1),
                None => format!("{} {k}", i + 1),
            };
        }
    }
    format!("step {}", i + 1)
}

fn run_step(session: &mut Session, step: &Value, seen_before: usize, errs: &mut Vec<String>) {
    let params = step.get("params").cloned().unwrap_or_else(|| json!({}));
    if let Some(method) = step.get("call").and_then(Value::as_str) {
        let timeout = Duration::from_millis(step.get("timeout_ms").and_then(Value::as_u64).unwrap_or(30_000));
        let outcome = match step.get("cancel_after_ms").and_then(Value::as_u64) {
            None => session.call(method, params, timeout),
            Some(ms) => cancel_after(session, method, params, Duration::from_millis(ms), timeout),
        };
        check_expect(step.get("expect"), &outcome, errs);
    } else if let Some(method) = step.get("notify").and_then(Value::as_str) {
        if let Err(e) = session.notify(method, params) {
            errs.push(e);
        }
    } else if let Some(ms) = step.get("sleep_ms").and_then(Value::as_u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            session.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
    } else if let Some(want) = step.get("health").and_then(Value::as_str) {
        session.poll();
        let got = match session.health() {
            Some(craft_addin_host::Health::Responsive) => "responsive",
            Some(craft_addin_host::Health::NotResponding(_)) => "not_responding",
            None => "not_running",
        };
        if got != want {
            errs.push(format!("health is {got}, expected {want}"));
        }
    } else if step.get("restart").is_some() {
        session.stop();
        if let Err(f) = session.start() {
            errs.push(describe(&f));
        }
    } else if step.get("kill").is_some() {
        session.kill();
    }
    match step.get("expect_notify") {
        Some(Value::Array(list)) => list.iter().for_each(|e| expect_notify(session, e, seen_before, errs)),
        Some(one) => expect_notify(session, one, seen_before, errs),
        None => {}
    }
}

fn cancel_after(
    session: &mut Session,
    method: &str,
    params: Value,
    after: Duration,
    timeout: Duration,
) -> Result<Value, craft_addin_host::craft_channel::Failure> {
    use craft_addin_host::craft_channel::message::core;
    let id = session.send(method, params).map_err(|e| core::Code::AddinExited.failure(e))?;
    let sent = Instant::now();
    let mut cancelled = false;
    loop {
        for c in session.poll() {
            if c.id == id {
                return c.result;
            }
        }
        if !cancelled && sent.elapsed() >= after {
            let _ = session.cancel(id);
            cancelled = true;
        }
        if sent.elapsed() >= timeout {
            return Err(core::Code::Timeout.failure(format!("No answer within {} s.", timeout.as_secs_f32())));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn check_expect(expect: Option<&Value>, outcome: &Result<Value, craft_addin_host::craft_channel::Failure>, errs: &mut Vec<String>) {
    match (expect, outcome) {
        (None, Ok(_)) => {}
        (None, Err(f)) => errs.push(format!("expected success, got {}", describe(f))),
        (Some(e), outcome) => match (e.get("ok"), e.get("error"), outcome) {
            (Some(shape), _, Ok(v)) => matches(shape, v, "result", errs),
            (Some(_), _, Err(f)) => errs.push(format!("expected success, got {}", describe(f))),
            (None, Some(shape), Err(f)) => matches(shape, &failure_json(f), "error", errs),
            (None, Some(_), Ok(_)) => errs.push("expected an error, got a result".into()),
            (None, None, _) => errs.push("`expect` needs `ok` or `error`".into()),
        },
    }
}

fn expect_notify(session: &mut Session, e: &Value, from: usize, errs: &mut Vec<String>) {
    let Some(method) = e.get("method").and_then(Value::as_str) else {
        errs.push("expect_notify needs a `method`".into());
        return;
    };
    let within = Duration::from_millis(e.get("within_ms").and_then(Value::as_u64).unwrap_or(2000));
    let end = Instant::now() + within;
    loop {
        session.poll();
        let hits: Vec<Value> = session.seen_since(from).filter(|s| s.method == method).map(|s| s.params.clone()).collect();
        let shape = e.get("shape");
        if hits.iter().any(|p| {
            shape.is_none_or(|s| {
                let mut local = Vec::new();
                matches(s, p, "params", &mut local);
                local.is_empty()
            })
        }) {
            return;
        }
        if Instant::now() >= end {
            errs.push(match hits.len() {
                0 => format!("no {method} notification within {} ms", within.as_millis()),
                n => format!("{n} {method} notification(s) arrived, none matching the shape"),
            });
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Collects into `errs` every place `actual` does not fit `shape`.
pub fn matches(shape: &Value, actual: &Value, path: &str, errs: &mut Vec<String>) {
    match shape {
        Value::String(s) if s.starts_with('$') => {
            let ok = match s.as_str() {
                "$any" => true,
                "$string" => actual.is_string(),
                "$number" => actual.is_number(),
                "$integer" => actual.is_i64() || actual.is_u64(),
                "$bool" => actual.is_boolean(),
                "$array" => actual.is_array(),
                "$object" => actual.is_object(),
                "$null" => actual.is_null(),
                "$nonempty" => match actual {
                    Value::String(t) => !t.is_empty(),
                    Value::Array(a) => !a.is_empty(),
                    Value::Object(o) => !o.is_empty(),
                    _ => !actual.is_null(),
                },
                _ => actual == shape,
            };
            if !ok {
                errs.push(format!("{path}: expected {s}, got {}", brief(actual)));
            }
        }
        Value::Object(want) if want.contains_key("$each") => {
            let Some(items) = actual.as_array() else {
                errs.push(format!("{path}: expected an array, got {}", brief(actual)));
                return;
            };
            if let Some(min) = want.get("$min").and_then(Value::as_u64)
                && (items.len() as u64) < min
            {
                errs.push(format!("{path}: {} items, expected at least {min}", items.len()));
            }
            if let Some(each) = want.get("$each") {
                for (i, item) in items.iter().enumerate() {
                    matches(each, item, &format!("{path}[{i}]"), errs);
                }
            }
        }
        Value::Object(want) => {
            let Some(have) = actual.as_object() else {
                errs.push(format!("{path}: expected an object, got {}", brief(actual)));
                return;
            };
            for (k, s) in want {
                match have.get(k) {
                    Some(v) => matches(s, v, &format!("{path}.{k}"), errs),
                    None => errs.push(format!("{path}: missing `{k}`")),
                }
            }
        }
        Value::Array(want) => {
            let Some(have) = actual.as_array() else {
                errs.push(format!("{path}: expected an array, got {}", brief(actual)));
                return;
            };
            if have.len() < want.len() {
                errs.push(format!("{path}: {} items, expected at least {}", have.len(), want.len()));
            }
            for (i, (s, v)) in want.iter().zip(have).enumerate() {
                matches(s, v, &format!("{path}[{i}]"), errs);
            }
        }
        other => {
            if other != actual {
                errs.push(format!("{path}: expected {other}, got {}", brief(actual)));
            }
        }
    }
}

fn brief(v: &Value) -> String {
    let t = v.to_string();
    if t.chars().count() > 80 { format!("{}...", t.chars().take(80).collect::<String>()) } else { t }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fits(shape: Value, actual: Value) -> bool {
        let mut e = Vec::new();
        matches(&shape, &actual, "x", &mut e);
        e.is_empty()
    }

    #[test]
    fn shapes() {
        assert!(fits(json!({"a": "$string"}), json!({"a": "t", "b": 1})));
        assert!(!fits(json!({"a": "$string"}), json!({"a": 1})));
        assert!(!fits(json!({"a": 1}), json!({})));
        assert!(fits(json!({"$each": {"id": "$string"}, "$min": 1}), json!([{"id": "a"}])));
        assert!(!fits(json!({"$each": "$integer", "$min": 2}), json!([1])));
        assert!(fits(json!([1, "$any"]), json!([1, null, 3])));
        assert!(fits(json!("$nonempty"), json!("x")) && !fits(json!("$nonempty"), json!([])));
    }

    #[test]
    fn a_script_needs_steps_with_an_action() {
        assert!(parse("{}").is_err());
        assert!(parse(r#"{"steps":[{"name":"x"}]}"#).is_err());
        assert!(parse(r#"{"steps":[{"call":"core.ping"}]}"#).is_ok());
    }
}
