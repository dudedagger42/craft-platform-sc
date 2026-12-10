//! The conformance suite behind `craft-conform <addin folder>`. DRAFT: protocol major 0.
//!
//! It starts the add-in the way a host does and checks what the protocol asks of it: the
//! manifest and trust checks, the handshake on every declared transport, authentication (a wrong
//! token is refused), framing (oversize, malformed and partial frames), every negotiated
//! capability's requests and notifications against the JSON Schemas, error classes, cancel, the
//! watchdog's pings, shutdown, and that closing the channel ends the add-in. It is built on the
//! same `craft-addin-host` code SolidCraft uses.
//!
//! A check that cannot apply (no cancellable command, no `local-1`) is *skipped* with the reason.
//! A *warning* is something a packaged add-in should fix but that does not break the protocol.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use craft_addin_host::craft_channel::auth::{self, Bootstrap, Role};
use craft_addin_host::craft_channel::commands::{self, CommandSpec};
use craft_addin_host::craft_channel::design::{Bodies, Body, Face};
use craft_addin_host::craft_channel::frame::Limits;
use craft_addin_host::craft_channel::message::Class;
use craft_addin_host::craft_channel::message::core::{self, AddinHello, HostAuth, HostHello, Ready, ReadyAuth};
use craft_addin_host::craft_channel::{ui, workspace};
use craft_addin_host::{Connection, Health, LaunchSpec, Status, Transport, Watchdog};
use serde_json::{Value, json};

use crate::launch::{HostOptions, describe, failure_json};
use crate::session::{Emit, Session};
use crate::{DRAFT, script};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    Skip,
    Warn,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::Skip => "skip",
            Outcome::Warn => "warn",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Check {
    pub group: String,
    pub name: String,
    pub outcome: Outcome,
    pub detail: String,
    pub ms: u128,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub folder: String,
    pub addin: Option<String>,
    pub checks: Vec<Check>,
}

impl Report {
    /// No check failed, and at least one passed.
    pub fn passed(&self) -> bool {
        self.count(Outcome::Fail) == 0 && self.count(Outcome::Pass) > 0
    }

    pub fn count(&self, o: Outcome) -> usize {
        self.checks.iter().filter(|c| c.outcome == o).count()
    }

    pub fn find(&self, name: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.name == name)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "tool": "craft-conform",
            "draft": DRAFT,
            "folder": self.folder,
            "addin": self.addin,
            "passed": self.passed(),
            "counts": {"pass": self.count(Outcome::Pass), "fail": self.count(Outcome::Fail), "skip": self.count(Outcome::Skip), "warn": self.count(Outcome::Warn)},
            "checks": self.checks.iter().map(|c| json!({"group": c.group, "name": c.name, "outcome": c.outcome.word(), "detail": c.detail, "ms": c.ms})).collect::<Vec<_>>(),
        })
    }

    pub fn to_text(&self) -> String {
        let mut out = format!("craft-conform: {}\n{DRAFT}\nfolder: {}\n", self.addin.as_deref().unwrap_or("(add-in not read)"), self.folder);
        let mut group = "";
        for c in &self.checks {
            if c.group != group {
                out.push_str(&format!("\n{}\n", c.group));
                group = &c.group;
            }
            let tag = match c.outcome {
                Outcome::Pass => "PASS",
                Outcome::Fail => "FAIL",
                Outcome::Skip => "skip",
                Outcome::Warn => "warn",
            };
            let detail = if c.detail.is_empty() { String::new() } else { format!("  {}", c.detail) };
            out.push_str(&format!("  [{tag}] {}{detail}\n", c.name));
        }
        out.push_str(&format!(
            "\nResult: {} ({} passed, {} failed, {} skipped, {} warnings)\n",
            if self.passed() { "PASS" } else { "FAIL" },
            self.count(Outcome::Pass),
            self.count(Outcome::Fail),
            self.count(Outcome::Skip),
            self.count(Outcome::Warn)
        ));
        out
    }
}

#[derive(Clone)]
pub struct Options {
    pub host: HostOptions,
    /// A scenario script (see [`crate::script`]) run after the built-in checks; its optional
    /// `cancel_commands` map gives the cancel check parameters for each cancellable command.
    pub script: Option<PathBuf>,
    /// Print every message of every launch to stderr as JSON lines.
    pub trace: bool,
}

impl Default for Options {
    fn default() -> Self {
        // The folder under test is an unpacked, unsigned build: the Developer add-ins switch is on.
        Self { host: HostOptions { dev: true, ..HostOptions::default() }, script: None, trace: false }
    }
}

enum R {
    Pass(String),
    Fail(String),
    Skip(String),
    Warn(String),
}

use R::{Fail, Pass, Skip, Warn};

struct Run {
    report: Report,
    group: String,
}

impl Run {
    fn group(&mut self, g: &str) {
        self.group = g.to_owned();
    }

    fn record(&mut self, name: &str, f: impl FnOnce() -> R) {
        let t = Instant::now();
        let (outcome, detail) = match f() {
            Pass(d) => (Outcome::Pass, d),
            Fail(d) => (Outcome::Fail, d),
            Skip(d) => (Outcome::Skip, d),
            Warn(d) => (Outcome::Warn, d),
        };
        self.report.checks.push(Check { group: self.group.clone(), name: name.to_owned(), outcome, detail, ms: t.elapsed().as_millis() });
    }
}

const T: Duration = Duration::from_secs(10);

fn for_transport(opts: &HostOptions, t: Transport) -> HostOptions {
    let mut o = opts.clone();
    o.transport = Some(t);
    o
}

/// Runs the whole suite against the add-in folder `dir`.
pub fn run(dir: &Path, opts: &Options) -> Report {
    let mut run = Run { report: Report { folder: dir.display().to_string(), ..Report::default() }, group: "manifest".into() };
    let emit: Emit = if opts.trace { Arc::new(|v: Value| eprintln!("{v}")) } else { Arc::new(|_| {}) };
    let probe = Session::new(dir.to_path_buf(), &opts.host, emit.clone());
    let found = probe.found.clone();
    run.report.addin = found.manifest.as_ref().map(|m| format!("{} {} ({})", m.name, m.version, m.id));

    // 1. Manifest.
    let mut spec: Option<LaunchSpec> = None;
    run.record("addin.json is read and this platform can run it", || match &found.status {
        Status::Available(s) => {
            spec = Some(s.clone());
            Pass(String::new())
        }
        Status::Blocked(f) => Fail(describe(f)),
    });
    if let Some(m) = &found.manifest {
        run.record("files list present", || {
            if m.files.is_empty() {
                Warn("addin.json has no `files` list: SolidCraft only runs it with the Developer add-ins switch on. `craft-host-sim package` writes it.".into())
            } else {
                Pass(format!("{} files", m.files.len()))
            }
        });
        run.record("transports", || {
            if m.transports.iter().any(|t| t == "local-1") {
                Pass(m.transports.join(", "))
            } else {
                Warn("only stdio-1 is declared; local-1 (a private pipe or socket with authentication) is the recommended transport. Add \"transports\": [\"local-1\", \"stdio-1\"].".into())
            }
        });
    }
    let Some(mut spec) = spec else {
        return run.report;
    };
    spec.args.clone_from(&opts.host.args);
    let transports: Vec<Transport> = spec.transports.clone();

    // 2. Handshake per transport; the first that works is the one the rest runs on.
    run.group("handshake");
    let mut main: Option<(Transport, Session)> = None;
    for t in &transports {
        let mut s = Session::new(dir.to_path_buf(), &for_transport(&opts.host, *t), emit.clone());
        let name = format!("handshake over {}", t.name());
        run.record(&name, || match s.start() {
            Ok(()) => {
                let caps: Vec<String> = s.negotiated().iter().map(|c| format!("{}@{}.{}", c.name, c.major, c.minor)).collect();
                Pass(format!("negotiated {}", caps.join(", ")))
            }
            Err(f) => Fail(describe(&f)),
        });
        if main.is_none() && s.running() {
            main = Some((*t, s));
        }
    }
    let Some((transport, mut s)) = main else {
        return run.report;
    };
    run.record("hello matches the core schema", || {
        let Some(p) = &s.process else { return Skip("not running".into()) };
        let v = serde_json::to_value(&p.hello).unwrap_or_default();
        let errs = craft_schema::validate_def("core", 1, "AddinHello", &v);
        if errs.is_empty() { Pass(String::new()) } else { Fail(errs.join("; ")) }
    });
    run.record("core.ping", || match s.call(core::PING, json!({}), T) {
        Ok(_) => Pass(String::new()),
        Err(f) => Fail(describe(&f)),
    });

    // 3. Capabilities.
    let negotiated = s.negotiated();
    let hints = opts.script.as_deref().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| script::parse(&t).ok());
    let mut cancellable: Vec<CommandSpec> = Vec::new();
    for cap in &negotiated {
        run.group(&format!("capability {}@{}.{}", cap.name, cap.major, cap.minor));
        match cap.name.as_str() {
            "core" => run.record("core@1 messages", || Pass("checked by the handshake, ping and error checks".into())),
            "ui" => run.record("ui.modules and ui.describe", || check_ui(&mut s)),
            "addin-commands" => {
                let list = list_commands(&mut s);
                run.record("addin-commands.list", || match &list {
                    Ok(l) => Pass(format!("{} commands", l.len())),
                    Err(e) => Fail(e.clone()),
                });
                if let Ok(l) = &list {
                    run.record("command names and parameter schemas", || check_command_specs(l));
                    run.record("hostile parameters do not crash a command", || check_hostile(&mut s, l));
                    cancellable = l.iter().filter(|c| c.cancellable).cloned().collect();
                }
            }
            "workspace" => run.record("workspace.list", || check_workspace(&mut s)),
            "design" => run.record("design.bodies and design.selection are accepted", || check_design(&mut s)),
            _ => {}
        }
    }

    // 4. Errors.
    run.group("errors");
    run.record("unknown method is core.unknown_method", || match s.call("conformance.no_such_method", json!({}), T) {
        Err(f) if f.code().as_str() == core::Code::UnknownMethod.as_str() => {
            let errs = craft_schema::validate_def("core", 1, "Failure", &failure_json(&f));
            if !errs.is_empty() {
                return Fail(format!("the error does not match the core Failure schema: {}", errs.join("; ")));
            }
            alive(&mut s)
        }
        other => Fail(format!("expected core.unknown_method, got {}", brief(&other))),
    });
    run.record("an unknown notification is ignored", || match s.notify("conformance.no_such_notification", json!({})) {
        Ok(()) => alive(&mut s),
        Err(e) => Fail(e),
    });
    if negotiated.iter().any(|c| c.name == commands::NAME) {
        run.record("an unknown command is a Refusal", || match s.call(commands::RUN, json!({"name": "conformance-no-such-command"}), T) {
            Err(f) if f.class() == Class::Refusal => alive(&mut s),
            other => Fail(format!("expected a refusal, got {}", brief(&other))),
        });
    }

    // 5. Cancel.
    run.group("cancel");
    run.record("core.cancel of an unknown request changes nothing", || {
        let _ = s.cancel(987_654_321);
        alive(&mut s)
    });
    if cancellable.is_empty() {
        run.record("a cancellable command stops", || Skip("no command is declared `cancellable`".into()));
    }
    for c in &cancellable {
        let params = hints.as_ref().and_then(|h| h.get("cancel_commands")).and_then(|m| m.get(&c.name)).cloned().unwrap_or_else(|| json!({}));
        run.record(&format!("command {} stops when cancelled", c.name), || check_cancel(&mut s, &c.name, params));
    }

    // 6. Everything the add-in sent so far matched its schema.
    run.group("schemas");
    run.record("every notification and result the add-in sent matches its schema", || {
        s.poll();
        if s.problems.is_empty() { Pass(format!("{} notifications seen", s.seen.len())) } else { Fail(s.problems.join(" | ")) }
    });

    // 7. Script.
    let mut validated = s.validated.clone();
    if let Some(path) = &opts.script {
        run.group("script");
        match std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|t| script::parse(&t)) {
            Err(e) => run.record("script is readable", || Fail(e)),
            Ok(sc) => {
                // A fresh start: the checks above have already sent the add-in a body and commands.
                let mut fresh = Session::new(dir.to_path_buf(), &for_transport(&opts.host, transport), emit.clone());
                if let Err(f) = fresh.start() {
                    run.record("script: the add-in starts", || Fail(describe(&f)));
                }
                for r in script::run(&mut fresh, &sc) {
                    run.record(&r.name, || if r.passed { Pass(r.detail.clone()) } else { Fail(r.detail.clone()) });
                }
                for (k, v) in &fresh.validated {
                    *validated.entry(k.clone()).or_default() += v;
                }
            }
        }
    }

    // 7b. Which capabilities' output was actually seen and checked. A pass says nothing about a
    // capability whose messages never arrived.
    run.group("output coverage");
    for cap in &negotiated {
        if matches!(cap.name.as_str(), "core") {
            continue;
        }
        let name = format!("{}@{}.{}: messages the add-in sent were checked", cap.name, cap.major, cap.minor);
        let known = craft_schema::schema(&cap.name, u64::from(cap.major)).is_some();
        let n = validated.get(&cap.name).copied().unwrap_or(0);
        run.record(&name, || match (known, n) {
            // The host sends design messages; the add-in sends none, so there is no output to check.
            _ if cap.name == "design" => Skip("the host sends this capability's messages; the add-in sends none".into()),
            (false, _) => Warn("this toolkit ships no schema for it: nothing was checked".into()),
            (true, 0) => Warn("the add-in sent no message of this capability, so its output was NOT checked; drive it with --script".into()),
            (true, n) => Pass(format!("{n} messages and results checked against the schema")),
        });
    }

    // 8. Watchdog, with its own launch and a stricter rule than the host's.
    run.group("watchdog");
    let busy: Option<(String, Value)> = cancellable
        .iter()
        .find_map(|c| hints.as_ref().and_then(|h| h.get("cancel_commands")).and_then(|m| m.get(&c.name)).map(|p| (c.name.clone(), p.clone())));
    let busy = busy.as_ref().map(|(n, p)| (n.as_str(), p.clone()));
    run.record("an idle add-in answers watchdog pings", || check_watchdog(dir, opts, transport, &emit, busy));

    // 9. Restart and shutdown.
    run.group("lifecycle");
    run.record("a killed add-in is core.addin_exited and starts again", || check_restart(&mut s));
    let mut s2 = Session::new(dir.to_path_buf(), &for_transport(&opts.host, transport), emit.clone());
    run.record("core.shutdown ends the process", || match s2.start() {
        Err(f) => Fail(describe(&f)),
        Ok(()) => check_shutdown(&mut s2),
    });
    drop(s);
    drop(s2);

    // 10. Raw peer checks: auth, framing, closed channel.
    static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let data = std::env::temp_dir().join(format!("craft-conform-{}-{}", std::process::id(), RUNS.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = std::fs::create_dir_all(&data);
    if transports.contains(&Transport::Local1) {
        run.group("authentication (local-1)");
        run.record("a host with the wrong token is refused", || check_auth(&spec, &data, AuthCase::WrongToken));
        run.record("a hello with no challenge is refused", || check_auth(&spec, &data, AuthCase::NoChallenge));
        run.record("core.ready with no proof is refused", || check_auth(&spec, &data, AuthCase::NoProof));
        run.record("a request before core.ready is not served", || check_auth(&spec, &data, AuthCase::RequestBeforeReady));
        run.record("a bad bootstrap line makes it exit without connecting", || check_bad_bootstrap(&spec, &data));
    } else {
        run.group("authentication");
        run.record("token handshake", || Skip("local-1 is not declared".into()));
    }
    for t in &transports {
        run.group(&format!("framing ({})", t.name()));
        for case in FRAMING {
            run.record(case.name, || check_framing(&spec, *t, &data, case));
        }
        run.record("closing the channel ends the add-in", || check_channel_closed(&spec, *t, &data));
    }
    let _ = std::fs::remove_dir_all(&data);
    run.report
}

fn brief<T: std::fmt::Debug>(r: &Result<Value, T>) -> String {
    let t = format!("{r:?}");
    if t.chars().count() > 200 { format!("{}...", t.chars().take(200).collect::<String>()) } else { t }
}

fn alive(s: &mut Session) -> R {
    if s.running() && s.call(core::PING, json!({}), T).is_ok() {
        Pass(String::new())
    } else {
        let tail = s.process.as_ref().map(|p| p.stderr_tail(5).join(" | ")).unwrap_or_default();
        Fail(format!("the add-in stopped answering; stderr: {tail}"))
    }
}

fn check_ui(s: &mut Session) -> R {
    let modules = match s.call(ui::MODULES, json!({}), T) {
        Ok(v) => v,
        Err(f) => return Fail(describe(&f)),
    };
    let list: ui::Modules = match serde_json::from_value(modules) {
        Ok(l) => l,
        Err(e) => return Fail(format!("ui.modules: {e}")),
    };
    for m in &list.modules {
        match s.call(ui::DESCRIBE, json!({"module": m.id}), T) {
            Err(f) => return Fail(format!("ui.describe {}: {}", m.id, describe(&f))),
            Ok(v) => match serde_json::from_value::<ui::Snapshot>(v) {
                Err(e) => return Fail(format!("ui.describe {}: {e}", m.id)),
                Ok(snap) => {
                    if let Err(e) = ui::check_tree(&m.id, &snap.root) {
                        return Fail(format!("module {}: {e}", m.id));
                    }
                }
            },
        }
    }
    Pass(format!("{} modules", list.modules.len()))
}

fn list_commands(s: &mut Session) -> Result<Vec<CommandSpec>, String> {
    let v = s.call(commands::LIST, json!({}), T).map_err(|f| describe(&f))?;
    serde_json::from_value::<commands::List>(v).map(|l| l.commands).map_err(|e| format!("addin-commands.list: {e}"))
}

fn check_command_specs(list: &[CommandSpec]) -> R {
    for (i, c) in list.iter().enumerate() {
        if !craft_schema::dialect::is_name(&c.name.replace('_', "-")) {
            return Fail(format!("command name {:?} is not lowercase letters, digits, hyphens or underscores", c.name));
        }
        if c.title.trim().is_empty() {
            return Fail(format!("command {} has no title", c.name));
        }
        if list.iter().take(i).any(|o| o.name == c.name) {
            return Fail(format!("command {} is listed twice", c.name));
        }
        if !(c.params.is_null() || c.params.is_object()) {
            return Fail(format!("command {}: params must be a JSON Schema object", c.name));
        }
    }
    Pass(String::new())
}

/// Parameter sets every declared command must survive without a Defect, an exit or a hang.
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

/// Waits up to `within` for request `id` to finish.
fn wait_for(s: &mut Session, id: u64, within: Duration) -> Option<Result<Value, craft_addin_host::craft_channel::Failure>> {
    let end = Instant::now() + within;
    loop {
        for c in s.poll() {
            if c.id == id {
                return Some(c.result);
            }
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn check_hostile(s: &mut Session, list: &[CommandSpec]) -> R {
    let mut slow: Vec<String> = Vec::new();
    for c in list {
        for params in hostile_params() {
            let id = match s.send(commands::RUN, json!({"name": c.name, "params": params})) {
                Ok(id) => id,
                Err(e) => return Fail(e),
            };
            let mut r = wait_for(s, id, Duration::from_secs(2));
            if r.is_none() {
                // Long work started by odd input is not a crash: stop it the way a user would.
                let _ = s.cancel(id);
                r = wait_for(s, id, Duration::from_secs(3));
            }
            match r {
                None => {
                    slow.push(format!("{} with {params}", c.name));
                    break;
                }
                Some(Err(f))
                    if f.class() == Class::Defect
                        || f.code().as_str() == core::Code::AddinExited.as_str()
                        || f.code().as_str() == core::Code::Timeout.as_str() =>
                {
                    return Fail(format!("command {} with {params}: {}", c.name, describe(&f)));
                }
                Some(_) => {}
            }
        }
    }
    match alive(s) {
        Pass(_) if slow.is_empty() => Pass(format!("{} commands x {} inputs", list.len(), hostile_params().len())),
        Pass(_) => Warn(format!(
            "did not end within 5 s, even after core.cancel (not counted as a crash): {}. Check input before starting long work, and mark long commands `cancellable`.",
            slow.join("; ")
        )),
        other => other,
    }
}

fn check_workspace(s: &mut Session) -> R {
    let v = match s.call(workspace::LIST, json!({}), T) {
        Ok(v) => v,
        Err(f) => return Fail(describe(&f)),
    };
    let list: workspace::Workspaces = match serde_json::from_value(v) {
        Ok(l) => l,
        Err(e) => return Fail(format!("workspace.list: {e}")),
    };
    let modules: Vec<String> = match s.call(ui::MODULES, json!({}), T).ok().and_then(|v| serde_json::from_value::<ui::Modules>(v).ok()) {
        Some(m) => m.modules.into_iter().map(|m| m.id).collect(),
        None => vec![],
    };
    for w in &list.workspaces {
        if let Err(e) = w.check(&modules) {
            return Fail(e);
        }
    }
    Pass(format!("{} workspaces", list.workspaces.len()))
}

/// A closed 10 mm cube as the host would send it.
pub fn cube() -> Body {
    let positions =
        vec![0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 10.0, 10.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0, 10.0, 10.0, 0.0, 10.0, 10.0, 10.0, 10.0, 0.0, 10.0, 10.0];
    let triangles: Vec<u32> = vec![0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 2, 3, 7, 2, 7, 6, 1, 2, 6, 1, 6, 5, 3, 0, 4, 3, 4, 7];
    let face_names = ["bottom", "top", "front", "back", "right", "left"];
    Body {
        name: "Box".into(),
        revision: 1,
        positions,
        normals: (0..24).map(|i| if i % 3 == 2 { 1.0 } else { 0.0 }).collect(),
        triangles,
        tri_face: (0..12).map(|t| t / 2).collect(),
        faces: face_names.iter().map(|n| Face { name: (*n).into(), plane_normal: None }).collect(),
    }
}

fn check_design(s: &mut Session) -> R {
    let body = cube();
    if let Err(e) = body.check() {
        return Fail(format!("the toolkit's own test body is broken: {e}"));
    }
    let bodies = Bodies { path: None, bodies: vec![body] };
    if let Err(e) = s.notify("design.bodies", serde_json::to_value(&bodies).unwrap_or_default()) {
        return Fail(e);
    }
    if let Err(e) = s.notify("design.selection", json!({"faces": [{"body": "Box", "face": 1}], "points": []})) {
        return Fail(e);
    }
    std::thread::sleep(Duration::from_millis(200));
    alive(s)
}

fn check_cancel(s: &mut Session, name: &str, params: Value) -> R {
    let id = match s.send(commands::RUN, json!({"name": name, "params": params})) {
        Ok(id) => id,
        Err(e) => return Fail(e),
    };
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(300) {
        for c in s.poll() {
            if c.id == id {
                return match c.result {
                    Ok(_) => Skip(
                        "finished within 300 ms, before it could be cancelled; give it longer params under `cancel_commands` in a --script".into(),
                    ),
                    Err(f) if f.class() == Class::Refusal => Skip(format!(
                        "refused the empty params ({}); give valid, long-running params under `cancel_commands` in a --script",
                        f.code().as_str()
                    )),
                    Err(f) => Fail(describe(&f)),
                };
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = s.cancel(id);
    let started = Instant::now();
    loop {
        for c in s.poll() {
            if c.id == id {
                let took = started.elapsed();
                return match c.result {
                    Err(f) if f.class() == Class::Stopped && f.code().as_str() == core::Code::Cancelled.as_str() => {
                        if took > Duration::from_secs(2) {
                            Fail(format!("stopped, but {} ms after the cancel (limit 2000 ms)", took.as_millis()))
                        } else {
                            match alive(s) {
                                Pass(_) => Pass(format!("stopped in {} ms", took.as_millis())),
                                other => other,
                            }
                        }
                    }
                    Err(f) => Fail(format!("expected stopped core.cancelled, got {}", describe(&f))),
                    Ok(_) => Fail(
                        "it returned a result after core.cancel; a cancelled request ends core.cancelled (poll Context::cancelled and return stopped())".into(),
                    ),
                };
            }
        }
        if started.elapsed() > Duration::from_secs(5) {
            return Fail("still running 5 s after core.cancel".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn check_watchdog(dir: &Path, opts: &Options, transport: Transport, emit: &Emit, busy: Option<(&str, Value)>) -> R {
    let mut o = for_transport(&opts.host, transport);
    // A ping a second, 3 missed: about 5x stricter than the host's 5 s x 3, so a pass here is safe there.
    o.watchdog = Watchdog { ping_every: Duration::from_secs(1), missed_limit: 3, write_stall: Duration::from_secs(5) };
    let mut s = Session::new(dir.to_path_buf(), &o, emit.clone());
    if let Err(f) = s.start() {
        return Fail(describe(&f));
    }
    if let Some(p) = &s.process {
        p.set_workspace_shown(true);
    }
    let watch = |s: &mut Session, ms: u64| -> Option<String> {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            s.poll();
            if let Some(Health::NotResponding(r)) = s.health() {
                return Some(format!("{r:?}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    };
    if let Some(r) = watch(&mut s, 3500) {
        return Fail(format!("idle: the watchdog (a ping a second, 3 missed) found it not responding: {r}"));
    }
    let Some((name, params)) = busy else {
        return Pass("idle: pings answered (not tested while a command runs: give `cancel_commands` in a --script)".into());
    };
    let id = match s.send(commands::RUN, json!({"name": name, "params": params})) {
        Ok(id) => id,
        Err(e) => return Fail(e),
    };
    let verdict = watch(&mut s, 3500);
    let _ = s.cancel(id);
    match verdict {
        Some(r) => Fail(format!(
            "while command {name} ran: the watchdog found it not responding: {r} (answer core.ping on a thread that does not do the work)"
        )),
        None => Pass(format!("idle and while {name} ran: pings answered")),
    }
}

fn check_restart(s: &mut Session) -> R {
    if let Some(p) = s.process.as_mut() {
        p.kill();
    }
    match s.process.as_ref().map(|p| p.call(core::PING, &json!({}), T)) {
        Some(Err(f)) if f.code().as_str() == core::Code::AddinExited.as_str() && f.class() == Class::Refusal => {}
        other => return Fail(format!("a request after the kill gave {other:?}, not a core.addin_exited refusal")),
    }
    match s.start() {
        Ok(()) => alive(s),
        Err(f) => Fail(format!("restart: {}", describe(&f))),
    }
}

fn check_shutdown(s: &mut Session) -> R {
    let Some(p) = s.process.as_mut() else { return Fail("not running".into()) };
    let _ = p.conn.call(core::SHUTDOWN, &core::Shutdown { reason: None }, T);
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if !p.is_running() {
            return Pass(String::new());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Fail("the process was still running 3 s after core.shutdown was answered".into())
}

// ---- raw peers: authentication, framing, closed channel -------------------------------------

struct Raw {
    child: Child,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn command_for(spec: &LaunchSpec, data: &Path) -> Command {
    let mut c = Command::new(&spec.executable);
    c.args(&spec.args).env("CRAFT_DATA_DIR", data).stderr(Stdio::null());
    if let Some(cwd) = &spec.cwd {
        c.current_dir(cwd);
    }
    c
}

/// Starts the program as the host does over `transport` and connects to it. `local-1` takes the
/// bootstrap `line` (a valid one for `token` when `None`).
fn spawn_raw(spec: &LaunchSpec, transport: Transport, data: &Path, token: &[u8], line: Option<&[u8]>) -> Result<Raw, String> {
    match transport {
        Transport::Stdio1 => {
            let mut child =
                command_for(spec, data).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| format!("could not start it: {e}"))?;
            let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
                let _ = child.kill();
                return Err("no pipes".into());
            };
            Ok(Raw { child, reader: Box::new(stdout), writer: Box::new(stdin) })
        }
        Transport::Local1 => {
            let (listener, endpoint) = craft_transport::Listener::create().map_err(|e| format!("could not make an endpoint: {e}"))?;
            let mut child = command_for(spec, data)
                .env("CRAFT_CHANNEL", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .map_err(|e| format!("could not start it: {e}"))?;
            let boot = Bootstrap::local_1(&endpoint, token, std::process::id()).to_line();
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(line.unwrap_or(&boot[..]));
            }
            match listener.accept(Instant::now() + Duration::from_secs(5)) {
                Ok((r, w, _)) => Ok(Raw { child, reader: Box::new(r), writer: Box::new(w) }),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    Err(format!("it did not connect: {e}"))
                }
            }
        }
    }
}

fn exits_within(child: &mut Child, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if !matches!(child.try_wait(), Ok(None)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn token() -> Vec<u8> {
    let mut t = vec![0u8; auth::SECRET_LEN];
    let _ = getrandom::fill(&mut t);
    t
}

fn hello_with(nonce: Option<&[u8]>) -> HostHello {
    HostHello {
        framing: craft_addin_host::craft_channel::frame::FRAMING_VERSION,
        host: core::Product { id: "craft-conform".into(), name: "craft-conform".into(), version: env!("CARGO_PKG_VERSION").into() },
        platform: craft_addin_host::HostInfo::platform_here(),
        offers: crate::launch::offers(),
        limits: Limits::default(),
        auth: nonce.map(|n| HostAuth { scheme: auth::SCHEME.into(), nonce: auth::to_hex(n) }),
    }
}

#[derive(Clone, Copy)]
enum AuthCase {
    WrongToken,
    NoChallenge,
    NoProof,
    RequestBeforeReady,
}

fn check_auth(spec: &LaunchSpec, data: &Path, case: AuthCase) -> R {
    let real = token();
    let mut raw = match spawn_raw(spec, Transport::Local1, data, &real, None) {
        Ok(r) => r,
        Err(e) => return Fail(e),
    };
    let reader = std::mem::replace(&mut raw.reader, Box::new(std::io::empty()));
    let writer = std::mem::replace(&mut raw.writer, Box::new(std::io::sink()));
    let (conn, _incoming) = Connection::start(reader, writer, Limits::default());
    let nh = token();
    let outcome = match case {
        AuthCase::NoChallenge => conn.call(core::HELLO, &hello_with(None), T).err(),
        AuthCase::RequestBeforeReady => {
            // A peer that answers the challenge correctly but never sends core.ready gets nothing served.
            let hello = conn.call(core::HELLO, &hello_with(Some(&nh)), T);
            if hello.is_err() {
                return Fail("core.hello with a challenge failed".into());
            }
            return match conn.call(commands::LIST, &json!({}), Duration::from_secs(3)) {
                Ok(_) => Fail("it served addin-commands.list before core.ready".into()),
                Err(_) => Pass("no result before core.ready".into()),
            };
        }
        AuthCase::WrongToken | AuthCase::NoProof => {
            let hello = conn
                .call(core::HELLO, &hello_with(Some(&nh)), T)
                .map_err(|f| describe(&f))
                .and_then(|v| serde_json::from_value::<AddinHello>(v).map_err(|e| e.to_string()));
            let hello = match hello {
                Ok(h) => h,
                Err(e) => return Fail(format!("core.hello with a challenge: {e}")),
            };
            let Some(na) = hello.auth.as_ref().and_then(|a| auth::from_hex(&a.nonce)) else {
                return Fail("the add-in answered a challenge without a nonce of its own: it did not authenticate".into());
            };
            let proof = match case {
                AuthCase::WrongToken => auth::proof(&token(), Role::Host, &na, &nh).map(|p| ReadyAuth { proof: p }),
                _ => None,
            };
            let ready = Ready { capabilities: vec![], absent: vec![], auth: proof };
            conn.call(core::READY, &ready, T).err()
        }
    };
    match outcome {
        Some(f) if f.code().as_str() == core::Code::AuthFailed.as_str() => {
            if exits_within(&mut raw.child, Duration::from_secs(3)) {
                Pass("core.auth_failed, and it exited".into())
            } else {
                Fail("core.auth_failed, but the process kept running".into())
            }
        }
        Some(f) => Fail(format!("expected core.auth_failed, got {}", describe(&f))),
        None => Fail("the add-in accepted a peer that does not hold the token".into()),
    }
}

/// Starts the program over `local-1` with `line` as the bootstrap and requires it to exit without connecting.
pub fn bad_bootstrap_case(spec: &LaunchSpec, data: &Path, line: &[u8]) -> Result<(), String> {
    let (listener, endpoint) = craft_transport::Listener::create().map_err(|e| format!("could not make an endpoint: {e}"))?;
    let _ = endpoint;
    let mut child = command_for(spec, data)
        .env("CRAFT_CHANNEL", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("could not start it: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(line);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(listener.accept(Instant::now() + Duration::from_secs(4)).is_ok());
    });
    let end = Instant::now() + Duration::from_secs(3);
    let outcome = loop {
        if rx.try_recv() == Ok(true) {
            break Err("it connected".to_owned());
        }
        if !matches!(child.try_wait(), Ok(None)) {
            // Gone: a connection could only have come before; give it a moment to show.
            break if rx.recv_timeout(Duration::from_millis(200)) == Ok(true) { Err("it connected".to_owned()) } else { Ok(()) };
        }
        if Instant::now() >= end {
            break Err("it is still running 3 s after the bad line: it must exit (and not connect)".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

fn check_bad_bootstrap(spec: &LaunchSpec, data: &Path) -> R {
    for line in ["Loading mesh...\n".to_owned(), "{}\n".to_owned(), String::new(), format!("{}\n", "x".repeat(10_000))] {
        if let Err(e) = bad_bootstrap_case(spec, data, line.as_bytes()) {
            return Fail(format!("bootstrap line {:.20}: {e}", line.escape_debug().to_string()));
        }
    }
    Pass("4 bad lines: it exited each time and never connected".into())
}

struct Framing {
    name: &'static str,
    bytes: fn() -> Vec<u8>,
    close_after: bool,
}

const FRAMING: &[Framing] = &[
    Framing { name: "a message header over the size limit drops the peer", bytes: || vec![1, 0xff, 0xff, 0xff, 0x7f], close_after: false },
    Framing { name: "an unknown frame kind drops the peer", bytes: || vec![9, 4, 0, 0, 0, 1, 2, 3, 4], close_after: false },
    Framing { name: "text where frames belong drops the peer", bytes: || b"Loading mesh...\r\n".to_vec(), close_after: false },
    Framing {
        name: "a partial frame then the end of the stream ends the add-in",
        bytes: || vec![1, 100, 0, 0, 0, b'{', b'"', b'k'],
        close_after: true,
    },
];

fn check_framing(spec: &LaunchSpec, transport: Transport, data: &Path, case: &Framing) -> R {
    let mut raw = match spawn_raw(spec, transport, data, &token(), None) {
        Ok(r) => r,
        Err(e) => return Fail(e),
    };
    // A write error means the add-in already closed its end: that is the drop.
    let _ = raw.writer.write_all(&(case.bytes)());
    let _ = raw.writer.flush();
    if case.close_after {
        raw.writer = Box::new(std::io::sink());
    }
    // The SDK gives running work 2 s after the channel ends before it leaves; allow slack.
    if exits_within(&mut raw.child, Duration::from_secs(5)) {
        let mut got = Vec::new();
        let _ = raw.reader.read_to_end(&mut got);
        if got.is_empty() { Pass("closed the channel and exited".into()) } else { Fail(format!("it sent {} bytes in reply to garbage", got.len())) }
    } else {
        Fail("still running 5 s after a framing error: it must drop the peer and leave".into())
    }
}

fn check_channel_closed(spec: &LaunchSpec, transport: Transport, data: &Path) -> R {
    let mut raw = match spawn_raw(spec, transport, data, &token(), None) {
        Ok(r) => r,
        Err(e) => return Fail(e),
    };
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    raw.writer = Box::new(std::io::sink());
    raw.reader = Box::new(std::io::empty());
    if exits_within(&mut raw.child, Duration::from_secs(5)) {
        Pass(format!("exited {} ms after the channel closed", started.elapsed().as_millis()))
    } else {
        Fail("still running 5 s after the host closed the channel (an orphaned add-in keeps its memory and GPU)".into())
    }
}
