//! One simulated host talking to one add-in: starts it, sends requests, and prints everything
//! that happens as JSON lines (to stdout by default).

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use craft_addin_host::craft_channel::Failure;
use craft_addin_host::craft_channel::message::core::{self, CapabilityVersion};
use craft_addin_host::discovery::Discovered;
use craft_addin_host::{AddinProcess, Health, Incoming, Pending, Transport};
use serde_json::{Value, json};

use crate::check;
use crate::launch::{HostOptions, SimHost, describe, failure_json, hint, wants_trust_build};

/// Where events go: one JSON value per call.
pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

/// Prints each event as one line of JSON on stdout.
pub fn stdout_emit() -> Emit {
    Arc::new(|v: Value| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    })
}

/// Sets `key` on a JSON object value.
fn put(v: &mut Value, key: &str, val: Value) {
    if let Some(o) = v.as_object_mut() {
        o.insert(key.to_owned(), val);
    }
}

/// A message the add-in sent that is not a response.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub params: Value,
}

struct Open {
    id: u64,
    method: String,
    pending: Pending,
}

pub struct Session {
    pub host: SimHost,
    pub dir: PathBuf,
    pub found: Discovered,
    pub process: Option<AddinProcess>,
    pub transport: Option<Transport>,
    /// Every notification received since the add-in started, oldest first (the last 2000).
    pub seen: Vec<Seen>,
    /// How many of the oldest notifications fell off `seen` (it keeps the last 2000).
    seen_dropped: usize,
    /// Messages checked against a shipped schema, by capability (what the add-in sent, not what we sent).
    pub validated: std::collections::BTreeMap<String, usize>,
    /// Schema errors in anything the add-in sent (responses and notifications), as text.
    pub problems: Vec<String>,
    emit: Emit,
    open: Vec<Open>,
    exited_reported: bool,
}

/// A request that has finished.
pub struct Completed {
    pub id: u64,
    pub method: String,
    pub result: Result<Value, Failure>,
}

impl Session {
    pub fn new(dir: PathBuf, opts: &HostOptions, emit: Emit) -> Self {
        let host = SimHost::new(dir.parent().map(std::path::Path::to_path_buf), opts);
        let found = host.inspect(&dir);
        Self {
            host,
            dir,
            found,
            process: None,
            transport: None,
            seen: Vec::new(),
            seen_dropped: 0,
            validated: Default::default(),
            problems: Vec::new(),
            emit,
            open: Vec::new(),
            exited_reported: false,
        }
    }

    pub fn emit(&self, v: Value) {
        (self.emit)(v);
    }

    pub fn negotiated(&self) -> Vec<CapabilityVersion> {
        self.process.as_ref().map(|p| p.negotiated.capabilities.clone()).unwrap_or_default()
    }

    /// Reads the manifest again and starts the add-in. Prints `launched` or `launch_failed`.
    pub fn start(&mut self) -> Result<(), Failure> {
        self.stop();
        self.found = self.host.inspect(&self.dir);
        self.exited_reported = false;
        match self.host.launch(&self.found) {
            Ok((p, transport, notes)) => {
                for note in notes {
                    eprintln!(
                        "WARNING: fell back to stdio-1 because the preferred transport failed ({note}); fix it, SolidCraft's first choice is the same"
                    );
                    self.emit(json!({"event": "fallback", "warning": true, "note": note}));
                }
                let m = self.found.manifest.as_ref();
                self.emit(json!({
                    "event": "launched",
                    "id": m.map(|m| m.id.clone()),
                    "name": m.map(|m| m.name.clone()),
                    "version": m.map(|m| m.version.clone()),
                    "addin": serde_json::to_value(&p.hello.addin).unwrap_or_default(),
                    "transport": transport.name(),
                    "capabilities": serde_json::to_value(&p.negotiated.capabilities).unwrap_or_default(),
                    "absent": serde_json::to_value(&p.negotiated.absent).unwrap_or_default(),
                    "signer": p.verified.as_ref().and_then(|v| v.signer.clone()),
                    "first_use": p.verified.as_ref().map(|v| v.first_use),
                }));
                self.transport = Some(transport);
                self.process = Some(p);
                Ok(())
            }
            Err(failed) => {
                let (f, notes) = *failed;
                let mut v = json!({"event": "launch_failed", "error": failure_json(&f), "summary": describe(&f), "tried": notes});
                if let Some(h) = hint(&f) {
                    put(&mut v, "hint", json!(h));
                }
                if wants_trust_build(&f) {
                    put(&mut v, "trust_build", json!(true));
                }
                self.emit(v);
                Err(f)
            }
        }
    }

    pub fn trust_build(&mut self) -> Result<(), Failure> {
        self.found = self.host.inspect(&self.dir);
        let r = self.host.trust_build(&self.found);
        match &r {
            Ok(()) => self.emit(json!({"event": "trusted", "note": "the folder is allowed as it is now (developer add-ins only)"})),
            Err(f) => self.emit(json!({"event": "trust_failed", "error": failure_json(f), "summary": describe(f)})),
        }
        r
    }

    /// Asks the add-in to shut down, then kills it after `grace`.
    pub fn stop(&mut self) {
        self.open.clear();
        if let Some(p) = self.process.take() {
            p.shutdown(Duration::from_secs(2));
            self.emit(json!({"event": "stopped"}));
        }
    }

    pub fn kill(&mut self) {
        if let Some(mut p) = self.process.take() {
            p.kill();
            self.emit(json!({"event": "killed"}));
        }
        self.open.clear();
    }

    pub fn running(&mut self) -> bool {
        self.process.as_mut().is_some_and(AddinProcess::is_running)
    }

    /// Sends a request without waiting; the answer is printed by [`Session::poll`].
    pub fn send(&mut self, method: &str, params: Value) -> Result<u64, String> {
        let negotiated = self.negotiated();
        let Some(p) = &self.process else { return Err("the add-in is not running (use `start`)".into()) };
        let pending = p.request(method, &params);
        let id = pending.id;
        let mut v = json!({"event": "request", "id": id, "method": method, "params": params});
        let errs = check::message(&negotiated, method, &check::request_envelope(id, method, &params));
        if !errs.is_empty() {
            put(&mut v, "schema_errors", json!(errs));
        }
        self.emit(v);
        self.open.push(Open { id, method: method.to_owned(), pending });
        Ok(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let negotiated = self.negotiated();
        let Some(p) = &self.process else { return Err("the add-in is not running (use `start`)".into()) };
        p.conn.notify(method, &params).map_err(|f| describe(&f))?;
        let mut v = json!({"event": "send_notify", "method": method, "params": params});
        let errs = check::message(&negotiated, method, &check::notify_envelope(method, &params));
        if !errs.is_empty() {
            put(&mut v, "schema_errors", json!(errs));
        }
        self.emit(v);
        Ok(())
    }

    pub fn cancel(&mut self, id: u64) -> Result<(), String> {
        let Some(p) = &self.process else { return Err("the add-in is not running (use `start`)".into()) };
        p.conn.cancel(id);
        self.emit(json!({"event": "cancel", "id": id}));
        Ok(())
    }

    /// Prints what has arrived (notifications, health changes, finished requests) and returns the
    /// requests that finished.
    pub fn poll(&mut self) -> Vec<Completed> {
        let negotiated = self.negotiated();
        let mut events = Vec::new();
        if let Some(p) = &self.process {
            while let Ok(i) = p.incoming.try_recv() {
                events.push(i);
            }
        }
        for i in events {
            match i {
                Incoming::Notify { method, params } => {
                    let mut v = json!({"event": "notify", "method": method, "params": params});
                    let errs = check::message(&negotiated, &method, &check::notify_envelope(&method, &params));
                    if let Some(cap) = check::covered(&negotiated, &method) {
                        *self.validated.entry(cap).or_default() += 1;
                    }
                    if !errs.is_empty() {
                        self.problems.push(format!("{method}: {}", errs.join("; ")));
                        put(&mut v, "schema_errors", json!(errs));
                    }
                    self.emit(v);
                    self.seen.push(Seen { method, params });
                    if self.seen.len() > 2000 {
                        self.seen.remove(0);
                        self.seen_dropped += 1;
                    }
                }
                Incoming::Closed { reason } => {
                    let tail = self.process.as_ref().map(|p| p.stderr_tail(5)).unwrap_or_default();
                    self.emit(json!({"event": "closed", "reason": reason, "stderr_tail": tail}));
                }
                Incoming::Health(h) => {
                    let (state, why) = match h {
                        Health::Responsive => ("responsive", String::new()),
                        Health::NotResponding(r) => ("not_responding", format!("{r:?}")),
                    };
                    self.emit(json!({"event": "health", "state": state, "why": why}));
                }
                Incoming::Refused { method } => {
                    self.emit(
                        json!({"event": "refused", "method": method, "note": "the add-in sent a method of a capability it was not granted; dropped"}),
                    );
                }
            }
        }
        let mut done = Vec::new();
        let mut i = 0;
        while i < self.open.len() {
            let taken = self.open.get(i).and_then(|o| o.pending.try_take());
            match taken {
                Some(result) => {
                    let o = self.open.remove(i);
                    let mut v = match &result {
                        Ok(r) => json!({"event": "response", "id": o.id, "method": o.method, "ok": true, "result": r}),
                        Err(f) => json!({"event": "response", "id": o.id, "method": o.method, "ok": false, "error": failure_json(f)}),
                    };
                    if result.is_ok()
                        && let Some(cap) = check::result_covered(&negotiated, &o.method)
                    {
                        *self.validated.entry(cap).or_default() += 1;
                    }
                    let errs = match &result {
                        Ok(r) => check::result(&negotiated, &o.method, r),
                        Err(_) => vec![],
                    };
                    if !errs.is_empty() {
                        self.problems.push(format!("{} result: {}", o.method, errs.join("; ")));
                        put(&mut v, "schema_errors", json!(errs));
                    }
                    self.emit(v);
                    done.push(Completed { id: o.id, method: o.method, result });
                }
                None => i += 1,
            }
        }
        if !self.exited_reported && self.process.is_some() && !self.running() {
            self.exited_reported = true;
            let tail = self.process.as_ref().map(|p| p.stderr_tail(5)).unwrap_or_default();
            self.emit(json!({"event": "exited", "stderr_tail": tail}));
        }
        done
    }

    /// Sends a request and waits for its answer, printing everything on the way.
    pub fn call(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, Failure> {
        let id = self.send(method, params).map_err(|e| core::Code::AddinExited.failure(e))?;
        let end = Instant::now() + timeout;
        loop {
            for c in self.poll() {
                if c.id == id {
                    return c.result;
                }
            }
            if Instant::now() >= end {
                self.open.retain(|o| o.id != id);
                return Err(core::Code::Timeout.failure(format!("No answer within {} s.", timeout.as_secs_f32())));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A position in the stream of notifications, for [`Session::seen_since`].
    pub fn seen_mark(&self) -> usize {
        self.seen_dropped + self.seen.len()
    }

    /// The notifications that arrived after `mark` (those that fell off the buffer are gone).
    pub fn seen_since(&self, mark: usize) -> impl Iterator<Item = &Seen> {
        self.seen.iter().skip(mark.saturating_sub(self.seen_dropped))
    }

    /// Waits up to `within` for a notification of `method` that arrived after `mark`.
    pub fn wait_notify(&mut self, method: &str, mark: usize, within: Duration) -> Option<Value> {
        let end = Instant::now() + within;
        loop {
            self.poll();
            if let Some(s) = self.seen_since(mark).find(|s| s.method == method) {
                return Some(s.params.clone());
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn health(&self) -> Option<Health> {
        self.process.as_ref().map(|p| p.conn.health())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}
