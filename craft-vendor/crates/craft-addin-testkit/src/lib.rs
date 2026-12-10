//! A fake host and the conformance run every add-in must pass before a host starts it.
//!
//! The sample add-ins in `src/bin` (`craft-echo-addin`, `craft-broken-addin`) are what the
//! tests here and the SolidCraft spike start.

use std::time::Duration;

use craft_addin_host::craft_channel::commands::{self, CommandSpec};
use craft_addin_host::craft_channel::frame::Limits;
use craft_addin_host::craft_channel::message::core::{self, Product};
use craft_addin_host::craft_channel::message::{Class, Failure};
use craft_addin_host::craft_channel::ui::{self, Snapshot};
use craft_addin_host::{AddinProcess, HostInfo, LaunchSpec};
use serde_json::{Value, json};

/// The host facts a fake host announces: every capability the SDK speaks.
pub fn fake_host() -> HostInfo {
    HostInfo {
        product: Product { id: "fake-host".into(), name: "Fake host".into(), version: env!("CARGO_PKG_VERSION").into() },
        platform: HostInfo::platform_here(),
        offers: craft_addin::sdk_capabilities(),
        limits: Limits::default(),
        watchdog: Default::default(),
        data_dir: None,
        trust: craft_addin_host::TrustPolicy::off(),
        observe_endpoint: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub result: Result<(), String>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.result.is_ok())
    }

    pub fn failure(&self, name: &str) -> Option<&str> {
        self.checks.iter().find(|c| c.name == name).and_then(|c| c.result.as_ref().err()).map(String::as_str)
    }

    fn record(&mut self, name: &str, result: Result<(), String>) {
        self.checks.push(Check { name: name.into(), result });
    }
}

const TIMEOUT: Duration = Duration::from_secs(10);

fn describe_failure(f: &Failure) -> String {
    let detail = match f {
        Failure::Refusal { detail: Some(d), .. } | Failure::Defect { detail: Some(d), .. } => format!(" ({d})"),
        _ => String::new(),
    };
    format!("{:?} {}: {}{detail}", f.class(), f.code().as_str(), f.message())
}

fn is(f: &Failure, code: core::Code) -> bool {
    f.code().as_str() == code.as_str()
}

/// Hostile parameter sets every declared command must survive without a Defect.
pub fn hostile_params() -> Vec<Value> {
    let mut deep = json!(0);
    for _ in 0..100 {
        deep = json!([deep]);
    }
    vec![
        json!(null),
        json!([]),
        json!("x"),
        json!(1e308),
        json!(-1),
        json!({"": {}}),
        json!({"text": {"nested": [1, 2]}}),
        deep,
        json!("\u{0}\u{ffff}"),
    ]
}

/// Runs the conformance checks against the add-in `spec` starts.
pub fn run(spec: &LaunchSpec) -> Report {
    let host = fake_host();
    let mut report = Report::default();
    let mut p = match AddinProcess::launch(spec, &host, TIMEOUT) {
        Ok(p) => p,
        Err(f) => {
            report.record("handshake", Err(describe_failure(&f)));
            return report;
        }
    };
    report.record("handshake", Ok(()));
    report.record("ping", p.call(core::PING, &json!({}), TIMEOUT).map(drop).map_err(|f| describe_failure(&f)));
    if p.negotiated.minor(ui::NAME, ui::MAJOR).is_some() {
        report.record("ui", check_ui(&p));
    }
    if p.negotiated.minor(commands::NAME, commands::MAJOR).is_some() {
        report.record("hostile params", check_commands(&mut p));
    }
    let unknown = match p.call("conformance.no_such_method", &json!({}), TIMEOUT) {
        Err(f) if is(&f, core::Code::UnknownMethod) => alive(&mut p),
        other => Err(format!("expected core.unknown_method, got {other:?}")),
    };
    report.record("unknown method", unknown);
    report.record("kill and restart", kill_and_restart(p, spec, &host));
    report
}

fn alive(p: &mut AddinProcess) -> Result<(), String> {
    if p.is_running() && p.call(core::PING, &json!({}), TIMEOUT).is_ok() {
        Ok(())
    } else {
        Err(format!("the add-in stopped; stderr: {}", p.stderr_tail(5).join(" | ")))
    }
}

fn check_ui(p: &AddinProcess) -> Result<(), String> {
    let reply = p.call(ui::MODULES, &json!({}), TIMEOUT).map_err(|f| describe_failure(&f))?;
    let modules: ui::Modules = serde_json::from_value(reply).map_err(|e| format!("ui.modules: {e}"))?;
    for m in &modules.modules {
        let reply = p.call(ui::DESCRIBE, &ui::Describe { module: m.id.clone() }, TIMEOUT).map_err(|f| describe_failure(&f))?;
        let s: Snapshot = serde_json::from_value(reply).map_err(|e| format!("ui.describe {}: {e}", m.id))?;
        ui::check_tree(&m.id, &s.root).map_err(|e| format!("module {}: {e}", m.id))?;
    }
    Ok(())
}

fn check_commands(p: &mut AddinProcess) -> Result<(), String> {
    let reply = p.call(commands::LIST, &json!({}), TIMEOUT).map_err(|f| describe_failure(&f))?;
    let list: commands::List = serde_json::from_value(reply).map_err(|e| format!("addin-commands.list: {e}"))?;
    for CommandSpec { name, .. } in &list.commands {
        for params in hostile_params() {
            match p.call(commands::RUN, &json!({ "name": name, "params": params }), TIMEOUT) {
                Err(f) if f.class() == Class::Defect || is(&f, core::Code::AddinExited) || is(&f, core::Code::Timeout) => {
                    return Err(format!("command {name} with {params}: {}", describe_failure(&f)));
                }
                _ => {}
            }
        }
    }
    alive(p)
}

fn kill_and_restart(mut p: AddinProcess, spec: &LaunchSpec, host: &HostInfo) -> Result<(), String> {
    let pending = p.request(core::PING, &json!({}));
    p.kill();
    // The ping may have been answered before the kill landed; only an unanswered one must fail.
    match pending.wait(TIMEOUT) {
        Ok(_) => {}
        Err(f) if is(&f, core::Code::AddinExited) => {}
        Err(f) => return Err(format!("a request open at the kill ended with {}", describe_failure(&f))),
    }
    match p.call(core::PING, &json!({}), TIMEOUT) {
        Err(f) if is(&f, core::Code::AddinExited) && f.class() == Class::Refusal => {}
        other => return Err(format!("a request after the kill gave {other:?}, not core.addin_exited")),
    }
    let mut again = AddinProcess::launch(spec, host, TIMEOUT).map_err(|f| format!("restart: {}", describe_failure(&f)))?;
    alive(&mut again)?;
    again.shutdown(Duration::from_secs(2));
    Ok(())
}
