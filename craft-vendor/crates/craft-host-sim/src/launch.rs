//! Starting an add-in folder the way SolidCraft does: read `addin.json`, check the platform and
//! the capabilities, check trust, start the program over `local-1` (falling back to `stdio-1`
//! when the manifest lists both), authenticate, negotiate, and watch it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use craft_addin_host::craft_channel::Remedy;
use craft_addin_host::craft_channel::message::core::{CapabilityVersion, Product};
use craft_addin_host::craft_channel::message::{Class, Envelope, Failure};
use craft_addin_host::{AddinProcess, HostInfo, LaunchSpec, PinStore, Status, Transport, TrustPolicy, Watchdog, discovery, trust};
use serde_json::{Value, json};

/// How the simulated host behaves.
#[derive(Clone)]
pub struct HostOptions {
    /// The "Developer add-ins" preference: lets an unpacked, unsigned folder run and pins it on first use.
    pub dev: bool,
    /// Skips every trust check. Not what SolidCraft does: for trying a folder that has no files list yet.
    pub skip_trust: bool,
    /// Use only this transport instead of the manifest's list.
    pub transport: Option<Transport>,
    /// The deadline of one launch.
    pub timeout: Duration,
    pub watchdog: Watchdog,
    /// The data folder handed to the add-in (`CRAFT_DATA_DIR`); a fresh temporary one when `None`.
    pub data_dir: Option<PathBuf>,
    /// Extra command-line arguments for the add-in's program (SolidCraft passes none; for trying a debug switch).
    pub args: Vec<String>,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            dev: false,
            skip_trust: false,
            transport: None,
            timeout: Duration::from_secs(10),
            watchdog: Watchdog::default(),
            data_dir: None,
            args: Vec::new(),
        }
    }
}

/// Every capability this toolkit ships a schema for, at the version of that schema.
pub fn offers() -> Vec<CapabilityVersion> {
    craft_schema::SCHEMAS
        .iter()
        .filter_map(|(_, _, text)| {
            let root: Value = serde_json::from_str(text).ok()?;
            let h = craft_schema::dialect::header(&root).ok()?;
            Some(CapabilityVersion { name: h.capability, major: u32::try_from(h.major).ok()?, minor: u32::try_from(h.minor).ok()? })
        })
        .collect()
}

/// A simulated SolidCraft: its facts, the trust policy and the pin store.
pub struct SimHost {
    pub info: HostInfo,
    pub pins: Arc<Mutex<PinStore>>,
    pub timeout: Duration,
    pub transport: Option<Transport>,
    pub args: Vec<String>,
    owns_data_dir: bool,
}

impl Drop for SimHost {
    fn drop(&mut self) {
        if let (true, Some(d)) = (self.owns_data_dir, &self.info.data_dir) {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

impl SimHost {
    pub fn new(root: Option<PathBuf>, opts: &HostOptions) -> Self {
        let pins = Arc::new(Mutex::new(PinStore::default()));
        let mut policy = if opts.skip_trust { TrustPolicy::off() } else { TrustPolicy::enforcing(pins.clone(), root) };
        policy.developer_addins = opts.dev;
        // A data folder nobody named is ours alone (unique per host) and removed when the host is dropped.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let (data_dir, owns_data_dir) = match &opts.data_dir {
            Some(d) => (d.clone(), false),
            None => {
                let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                (std::env::temp_dir().join(format!("craft-host-sim-{}-{n}", std::process::id())), true)
            }
        };
        let mut info = HostInfo::new(
            Product { id: "craft-host-sim".into(), name: "Craft host simulator".into(), version: env!("CARGO_PKG_VERSION").into() },
            offers(),
            policy,
        );
        info.watchdog = opts.watchdog;
        info.data_dir = Some(data_dir);
        Self { info, pins, timeout: opts.timeout, transport: opts.transport, args: opts.args.clone(), owns_data_dir }
    }

    /// Reads the folder's manifest and says whether it can start here.
    pub fn inspect(&self, dir: &Path) -> discovery::Discovered {
        discovery::inspect(dir, &self.info.platform, &self.info.offers)
    }

    /// Starts the folder. Returns the process and the transport that worked, or the failure and
    /// the transports tried. A `local-1` start that fails for a reason other than trust, auth or a
    /// block is retried over `stdio-1` when the manifest lists it (only the simulator does this: SolidCraft
    /// launches the first transport the manifest lists and does not retry); the caller must say so loudly, because the add-in's `local-1` path is broken.
    pub fn launch(&self, found: &discovery::Discovered) -> Result<(AddinProcess, Transport, Vec<String>), Box<(Failure, Vec<String>)>> {
        let mut spec = match &found.status {
            Status::Available(spec) => spec.clone(),
            Status::Blocked(f) => return Err(Box::new((f.clone(), vec![]))),
        };
        spec.args.clone_from(&self.args);
        let mut order = spec.transports.clone();
        if let Some(t) = self.transport {
            order = vec![t];
        }
        let mut notes = Vec::new();
        let mut last = None;
        for (i, t) in order.iter().enumerate() {
            spec.transports = vec![*t];
            match AddinProcess::launch(&spec, &self.info, self.timeout) {
                Ok(p) => {
                    if let (Some(v), Some(id)) = (&p.verified, found.manifest.as_ref().map(|m| m.id.clone()))
                        && v.first_use
                        && let Ok(mut pins) = self.pins.lock()
                    {
                        pins.set(&id, v.pin.clone());
                    }
                    return Ok((p, *t, notes));
                }
                Err(f) => {
                    let again = i + 1 < order.len() && !matches!(f.class(), Class::Block) && f.code().as_str() != "core.auth_failed";
                    notes.push(format!("{}: {}", t.name(), describe(&f)));
                    last = Some(f);
                    if !again {
                        break;
                    }
                }
            }
        }
        Err(Box::new((last.unwrap_or_else(|| craft_addin_host::craft_channel::message::core::Code::Internal.failure("No transport to try.")), notes)))
    }

    /// "Trust this build": allows the folder as it is now (developer add-ins only) and stores the pin.
    pub fn trust_build(&self, found: &discovery::Discovered) -> Result<(), Failure> {
        let Status::Available(spec) = &found.status else {
            return Err(craft_addin_host::craft_channel::message::core::Code::Internal.failure("The add-in is blocked; there is nothing to trust."));
        };
        let ts = spec.trust.as_ref().ok_or_else(|| craft_addin_host::craft_channel::message::core::Code::Internal.failure("No trust record."))?;
        let v = trust::trust_build(&self.info.trust, ts, &spec.executable)?;
        if let (Some(m), Ok(mut pins)) = (&found.manifest, self.pins.lock()) {
            pins.set(&m.id, v.pin);
        }
        Ok(())
    }
}

/// One sentence for a failure: class, code, message, detail and the remedy.
pub fn describe(f: &Failure) -> String {
    let v = failure_json(f);
    let mut out = format!("{} {}: {}", class_name(f.class()), f.code().as_str(), f.message());
    if let Some(d) = v.get("detail").and_then(Value::as_str) {
        out.push_str(&format!(" ({d})"));
    }
    if let Some(action) = v.get("remedy").and_then(|r| r.get("action")).and_then(Value::as_str) {
        out.push_str(&format!(" [remedy: {action}]"));
    }
    out
}

pub fn class_name(c: Class) -> &'static str {
    match c {
        Class::Block => "block",
        Class::Refusal => "refusal",
        Class::Stopped => "stopped",
        Class::Defect => "defect",
    }
}

/// The `error` object of a response carrying `f`, as it goes on the wire.
pub fn failure_json(f: &Failure) -> Value {
    let (bytes, _) = match Envelope::err(0, f.clone()).encode() {
        Ok(b) => b,
        Err(_) => return json!({}),
    };
    serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v.get("error").cloned()).unwrap_or_else(|| json!({}))
}

/// What to tell the author when a launch failed with this failure.
pub fn hint(f: &Failure) -> Option<&'static str> {
    if f.code().as_str() == "core.addin_untrusted" && (f.message().contains("may write here") || f.message().contains("writable")) {
        return Some(
            "the folder (or a parent) can be written by other users, so SolidCraft refuses it: put it under your own profile, remove write access for Everyone / Authenticated Users (Windows) or run chmod -R go-w (Unix)",
        );
    }
    match f.code().as_str() {
        "core.addin_untrusted" => Some(
            "run with --dev (the Developer add-ins switch), run `craft-host-sim package <folder>` to write the files list, or `trust` in the REPL after a change (\"Trust this build\")",
        ),
        "core.auth_failed" => Some(
            "the add-in did not prove it holds the launch token: call craft_addin::serve (or implement the hmac-sha256-1 handshake) and do not connect on your own",
        ),
        "core.missing_capability" => {
            Some("the manifest `requires` a capability or version this host does not offer; `craft-host-sim caps` lists what it does")
        }
        "core.platform_unsupported" => Some("addin.json has no `platforms` entry for this os/arch, or the transports it lists are unknown"),
        "core.addin_exited" => Some("the program exited while starting: see its stderr above"),
        "core.timeout" => Some("it never completed the handshake: does `main` call serve() first, before any slow start-up?"),
        _ => None,
    }
}

/// True when `f` asks for "Trust this build".
pub fn wants_trust_build(f: &Failure) -> bool {
    matches!(f, Failure::Block { remedy: Some(Remedy::TrustBuild), .. } | Failure::Refusal { remedy: Remedy::TrustBuild, .. })
}

/// The folder a spec starts in, for messages.
pub fn spec_executable(spec: &LaunchSpec) -> String {
    spec.executable.display().to_string()
}

#[cfg(test)]
mod version_tests {
    use super::offers;
    use craft_channel::{commands, design, goals, message::core, overlay, ui, workspace};

    /// The versions the channel crate's constants (which SolidCraft offers and add-ins require) say
    /// are the ones the schema files declare (which the simulator offers and the reference lists).
    #[test]
    fn schema_versions_equal_the_channel_constants() {
        let expected = [
            (core::NAME, core::MAJOR, core::MINOR),
            (ui::NAME, ui::MAJOR, ui::MINOR),
            (commands::NAME, commands::MAJOR, commands::MINOR),
            (workspace::NAME, workspace::MAJOR, workspace::MINOR),
            (design::DESIGN, design::MAJOR, design::MINOR),
            (design::VALUES, design::MAJOR, design::VALUES_MINOR),
            (overlay::OVERLAY, overlay::MAJOR, overlay::MINOR),
            (goals::GOALS, goals::MAJOR, goals::MINOR),
        ];
        let got: Vec<(String, u32, u32)> = offers().into_iter().map(|c| (c.name, c.major, c.minor)).collect();
        for (name, major, minor) in expected {
            assert!(got.contains(&(name.to_owned(), major, minor)), "{name}@{major}.{minor} is not what the schema says: {got:?}");
        }
        assert_eq!(got.len(), expected.len());
    }
}
