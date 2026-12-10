//! SDK for Craft add-ins. **DRAFT: the Craft add-in protocol is at major 0 and may change in any
//! way until a design is agreed.** Nothing here is a stable interface yet.
//!
//! An add-in is a separate program the host (SolidCraft) starts and talks to over a private
//! channel. The SDK speaks that channel for you: it answers `core.*` itself (hello, ready, ping,
//! shutdown, cancel), turns bad parameters into Refusals and a panic in your code into a Defect,
//! and never writes anything but frames to stdout (a stray `println!` becomes a log line).
//!
//! # A whole add-in
//!
//! ```no_run
//! use craft_addin::{App, Command, Failure, refuse};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Deserialize)]
//! struct Greet { name: String }
//! #[derive(Serialize)]
//! struct Greeting { text: String }
//!
//! fn main() -> std::io::Result<()> {
//!     App::new("hello", "Hello", "0.1.0", || 0u32)
//!         .command(Command::new("greet", "Greet", "Says hello."), |count: &mut u32, cx, p: Greet| -> Result<Greeting, Failure> {
//!             if p.name.trim().is_empty() {
//!                 return Err(refuse("hello.no_name", "Say who to greet.", "name")); // a Refusal: the user can fix it
//!             }
//!             *count += 1;
//!             cx.log(craft_addin::craft_channel::message::core::Level::Info, "greeted someone");
//!             Ok(Greeting { text: format!("Hello, {}! ({} so far)", p.name, count) })
//!         })
//!         .serve() // local-1 when the host started us that way, stdio-1 otherwise
//! }
//! ```
//!
//! # The pieces
//!
//! - [`App`] builds an add-in from closures: [`App::command`] (typed `addin-commands`),
//!   [`App::request`] (typed requests of your own capability), [`App::panel`] and
//!   [`App::on_intent`] (`ui`), [`App::workspace`], [`App::on_notify`] (`design.bodies`...).
//! - Implement [`Addin`] yourself when you want full control; [`App`] is only a convenience on it.
//! - [`Context`] is handed to every handler: [`Context::progress`], [`Context::cancelled`],
//!   [`Context::log`], [`Context::snapshot`], [`Context::notify`] (`values.show`),
//!   [`Context::show_overlay`].
//! - Errors are [`Failure`]s with a class: [`refuse`] (a Refusal asking for different input),
//!   [`stopped`] (the user cancelled), and [`craft_channel::message::core::Code`] for the
//!   protocol's own codes. A panic is a Defect, the only class shown as an error. See
//!   `toolkit/PROTOCOL.md`.
//! - [`serve`] is the entry point (`App::serve` calls it): call it first thing in `main`. [`App::new`] takes a
//!   closure that builds your state *after* the handshake, so start-up work has a place that is not before `serve()`.
//!
//! Test with `craft-host-sim` (starts your add-in like SolidCraft does) and `craft-conform`.

pub mod app;
pub mod node;

use std::collections::HashSet;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

pub use app::{App, Command};
pub use craft_channel;
use craft_channel::commands::{self, CommandSpec};
use craft_channel::frame::{Event, Limits};
pub use craft_channel::message::Failure;
use craft_channel::message::core::{self, AddinHello, CapabilityVersion, HostHello, Level, Product, Ready, Requirement};
use craft_channel::message::{Code, Envelope, Remedy};
use craft_channel::outbox::Outbox;
use craft_channel::stream::{FrameReader, ReadError, write_next};
use craft_channel::ui::{self, Applied, ModuleDecl, Snapshot};
use craft_channel::workspace::{self, Workspace};
use serde::Serialize;
pub use serde_json::{Value, json};

pub trait Addin: Send {
    fn product(&self) -> Product;

    /// Capabilities the add-in cannot work without. `core@1` is always added.
    fn requires(&self) -> Vec<Requirement> {
        let mut r = Vec::new();
        if !self.modules().is_empty() {
            r.push(requirement(ui::NAME, ui::MAJOR, ui::MINOR));
        }
        if !self.commands().is_empty() {
            r.push(requirement(commands::NAME, commands::MAJOR, commands::MINOR));
        }
        if !self.workspaces().is_empty() {
            r.push(requirement(workspace::NAME, workspace::MAJOR, workspace::MINOR));
        }
        r
    }

    /// Full workspaces (ribbon + docked modules) the host lists beside its own.
    fn workspaces(&self) -> Vec<Workspace> {
        Vec::new()
    }

    fn optional(&self) -> Vec<Requirement> {
        Vec::new()
    }

    /// Called once the host has sent the negotiated set.
    fn ready(&mut self, _ready: &Ready) {}

    fn commands(&self) -> Vec<CommandSpec> {
        Vec::new()
    }

    fn run_command(&mut self, _cx: &Context, name: &str, _params: Value) -> Result<Value, Failure> {
        Err(core::Code::UnknownMethod.failure("The add-in has no such command.").with_detail(name.to_owned()))
    }

    fn modules(&self) -> Vec<ModuleDecl> {
        Vec::new()
    }

    /// The module's current tree (built with [`node`]); `None` for an unknown module.
    fn describe(&self, _module: &str) -> Option<Value> {
        None
    }

    /// One user input on a module. The SDK answers with the module's tree afterwards.
    fn intent(&mut self, _cx: &Context, _module: &str, _node: &str, _act: &Value, _phase: &str) -> Result<(), Failure> {
        Ok(())
    }

    /// A request whose method is the add-in's own capability (`goals.plan`, `goals.evaluate`, ...):
    /// `None` when the add-in does not serve it (the SDK then answers `core.unknown_method`).
    /// A long one polls [`Context::cancelled`]; `core.cancel` of its id trips it.
    fn request(&mut self, _cx: &Context, _method: &str, _params: Value) -> Option<Result<Value, Failure>> {
        None
    }

    /// A notification from the host other than `core.*` (`design.bodies`, ...). Served in
    /// order with requests, after `core.ready`.
    fn notify(&mut self, _cx: &Context, _method: &str, _params: Value) {}
}

pub fn requirement(name: &str, major: u32, minor: u32) -> Requirement {
    Requirement { name: name.to_owned(), major, minor, min_minor: 0 }
}

/// A Refusal asking for different input. An invalid `code` becomes `addin.refused`.
pub fn refuse(code: &str, message: &str, what: &str) -> Failure {
    Failure::Refusal {
        code: Code::new(code).unwrap_or_else(Code::refused),
        message: message.to_owned(),
        remedy: Remedy::ChangeInput { what: (!what.is_empty()).then(|| what.to_owned()) },
        detail: None,
    }
}

/// The Stopped failure a cancelled request ends with.
pub fn stopped() -> Failure {
    core::Code::Cancelled.failure("Stopped; nothing was kept.")
}

/// The capability versions this SDK serves, for fake hosts and tests.
pub fn sdk_capabilities() -> Vec<CapabilityVersion> {
    vec![
        CapabilityVersion { name: core::NAME.into(), major: core::MAJOR, minor: core::MINOR },
        CapabilityVersion { name: ui::NAME.into(), major: ui::MAJOR, minor: ui::MINOR },
        CapabilityVersion { name: commands::NAME.into(), major: commands::MAJOR, minor: commands::MINOR },
        CapabilityVersion { name: workspace::NAME.into(), major: workspace::MAJOR, minor: workspace::MINOR },
    ]
}

fn to_json(v: &impl Serialize) -> Value {
    serde_json::to_value(v).unwrap_or_default()
}

struct Writer {
    outbox: Outbox,
    out: Box<dyn Write + Send>,
}

/// Request ids the host cancelled, written by the reader thread. A cancel may arrive before
/// the serving thread has picked its request up, so ids are kept until that request ends.
#[derive(Clone, Default)]
struct Cancels {
    ids: Arc<Mutex<HashSet<u64>>>,
    /// The channel ended: every running request counts as cancelled.
    closed: Arc<AtomicBool>,
}

impl Cancels {
    fn cancel_all(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
    fn add(&self, id: u64) {
        if let Ok(mut set) = self.ids.lock() {
            if set.len() >= 4096 {
                set.clear();
            }
            set.insert(id);
        }
    }
    fn contains(&self, id: u64) -> bool {
        self.closed.load(Ordering::SeqCst) || self.ids.lock().is_ok_and(|set| set.contains(&id))
    }
    fn remove(&self, id: u64) {
        if let Ok(mut set) = self.ids.lock() {
            set.remove(&id);
        }
    }
}

#[derive(Clone)]
struct Shared {
    writer: Arc<Mutex<Writer>>,
    cancels: Cancels,
    seq: Arc<AtomicU64>,
}

fn send_via(writer: &Mutex<Writer>, env: &Envelope) {
    let Ok((json, priority)) = env.encode() else { return };
    let Ok(mut w) = writer.lock() else { return };
    let w = &mut *w;
    if let Err(e) = w.outbox.send_message(&json, priority) {
        eprintln!("craft-addin: not sent: {e}");
        return;
    }
    loop {
        match write_next(&mut w.outbox, &mut w.out) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                eprintln!("craft-addin: write failed: {e}");
                break;
            }
        }
    }
}

impl Shared {
    fn send(&self, env: &Envelope) {
        send_via(&self.writer, env);
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// Handed to add-in code while it serves a request.
pub struct Context {
    shared: Shared,
    request: u64,
}

impl Context {
    /// True once the host cancelled the request being served. Long work polls it and returns
    /// [`stopped`].
    pub fn cancelled(&self) -> bool {
        self.shared.cancels.contains(self.request)
    }

    pub fn progress(&self, fraction: Option<f64>, message: &str) {
        let message = (!message.is_empty()).then(|| message.to_owned());
        let p = core::Progress { request: self.request, fraction: fraction.map(|f| f.clamp(0.0, 1.0)), message };
        self.shared.send(&Envelope::notify(core::PROGRESS, &p));
    }

    pub fn log(&self, level: Level, message: &str) {
        self.shared.send(&Envelope::notify(core::LOG, &core::Log { level, message: message.to_owned() }));
    }

    /// Sends a notification to the host (`values.show`, ...).
    pub fn notify(&self, method: &str, params: &impl Serialize) {
        self.shared.send(&Envelope::notify(method, params));
    }

    /// Shows result geometry over a body (`overlay.show`). Refuses a set that breaks the bounds
    /// of `overlay@0` instead of sending it; the host would refuse it too.
    pub fn show_overlay(&self, set: &craft_channel::overlay::Set) -> Result<(), String> {
        set.check()?;
        self.notify(craft_channel::overlay::SHOW, set);
        Ok(())
    }

    /// Removes one overlay set, or every set of this add-in when `id` is `None`.
    pub fn clear_overlay(&self, id: Option<&str>) {
        self.notify(craft_channel::overlay::CLEAR, &craft_channel::overlay::Clear { id: id.map(str::to_owned) });
    }

    /// Pushes a module's new tree without waiting for the host to ask (progress, a result).
    pub fn snapshot(&self, module: &str, root: Value) {
        let s = Snapshot { module: module.to_owned(), instance: 1, seq: self.shared.next_seq(), root };
        self.shared.send(&Envelope::notify(ui::SNAPSHOT, &s));
    }
}

/// Serves the add-in over this process's stdin and stdout until shutdown or end of input.
///
/// The real stdout is taken for the channel and descriptor 1 is pointed at stderr, so a stray
/// `println!` or library output becomes a log line. If that fails, the plain stdout is used.
pub fn run_stdio(addin: impl Addin + 'static) -> std::io::Result<()> {
    die_with_host(None)?;
    match craft_stdout::take() {
        Ok(channel) => run_with_auth(addin, std::io::stdin(), channel, None, true),
        Err(e) => {
            eprintln!("craft-addin: could not protect stdout ({e}); stray output will corrupt the channel");
            run_with_auth(addin, std::io::stdin(), std::io::stdout(), None, true)
        }
    }
}

enum Input {
    Message(Envelope),
    Closed(Option<String>),
}

/// Serves the add-in over any byte stream pair (tests use pipes).
pub fn run(addin: impl Addin + 'static, input: impl Read + Send + 'static, output: impl Write + Send + 'static) -> std::io::Result<()> {
    run_with_auth(addin, input, output, None, false)
}

/// What an add-in started over `local-1` holds: the launch token and the nonces of this
/// handshake. With it, the add-in answers the host's challenge and serves nothing until the
/// host has proved it holds the token as well.
struct Auth {
    token: craft_channel::auth::Secret,
    host_nonce: Vec<u8>,
    addin_nonce: Vec<u8>,
}

/// [`run`] with the token: the add-in demands a valid host proof in `core.ready`.
fn run_with_auth(
    mut addin: impl Addin + 'static,
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
    token: Option<craft_channel::auth::Secret>,
    exit_on_eof: bool,
) -> std::io::Result<()> {
    let shared = Shared {
        writer: Arc::new(Mutex::new(Writer { outbox: Outbox::new(Limits::default()), out: Box::new(output) })),
        cancels: Cancels::default(),
        seq: Arc::new(AtomicU64::new(0)),
    };
    let (tx, rx) = mpsc::channel();
    // The reader gets only the cancel set: holding the writer would keep stdout open after serve ends.
    let cancels = shared.cancels.clone();
    // Weak, for the same reason: the reader answers pings itself, so a long solve on the serving
    // thread never makes the add-in look hung, without keeping the output open.
    let pinger = Arc::downgrade(&shared.writer);
    std::thread::Builder::new().name("craft-addin-reader".into()).spawn(move || read_loop(input, &cancels, &pinger, &tx, exit_on_eof))?;
    serve_loop(&mut addin, &shared, &rx, token);
    Ok(())
}

fn read_loop(input: impl Read, cancels: &Cancels, pinger: &std::sync::Weak<Mutex<Writer>>, tx: &Sender<Input>, exit_on_eof: bool) {
    let mut reader = FrameReader::new(input, Limits::default());
    let reason = loop {
        match reader.next_event() {
            Ok(Some(Event::Message(bytes))) => {
                let env = match Envelope::decode(&bytes) {
                    Ok(env) => env,
                    Err(f) => {
                        eprintln!("craft-addin: {}: {}", f.message(), detail(&f));
                        continue;
                    }
                };
                // Cancel is handled here, not queued: the serving thread is busy with the request.
                if env.method() == Some(core::CANCEL) {
                    if let Ok(c) = env.params::<core::Cancel>() {
                        cancels.add(c.request);
                    }
                    continue;
                }
                if let Envelope::Request { id, method, .. } = &env
                    && method == core::PING
                {
                    if let Some(w) = pinger.upgrade() {
                        send_via(&w, &Envelope::ok(*id, &json!({})));
                    }
                    continue;
                }
                if tx.send(Input::Message(env)).is_err() {
                    return;
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => break None,
            Err(ReadError::Io(e)) => break Some(e.to_string()),
            Err(ReadError::Frame(e)) => break Some(e.to_string()),
        }
    };
    if exit_on_eof {
        // The host is gone or the channel broke. Running work is told to stop, and if the main
        // thread is stuck in a solve that ignores it, the process leaves anyway.
        cancels.cancel_all();
        let _ = std::thread::Builder::new().name("craft-addin-exit".into()).spawn(|| {
            std::thread::sleep(EXIT_GRACE);
            eprintln!("craft-addin: the channel closed and the work did not stop; exiting");
            std::process::exit(0);
        });
    }
    let _ = tx.send(Input::Closed(reason));
}

/// How long running work gets to stop after the channel ends before the process exits.
const EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(not(target_arch = "wasm32"))]
fn random_nonce() -> Result<Vec<u8>, String> {
    let mut n = vec![0u8; craft_channel::auth::SECRET_LEN];
    getrandom::fill(&mut n).map_err(|e| e.to_string())?;
    Ok(n)
}

#[cfg(target_arch = "wasm32")]
fn random_nonce() -> Result<Vec<u8>, String> {
    Err("no random source on this target".into())
}

/// Serves the add-in the way the host started it: over `local-1` when the host set
/// `CRAFT_CHANNEL`, reading the bootstrap line from stdin, connecting to the endpoint it names and
/// requiring the host to prove it holds the token; over stdin and stdout ([`run_stdio`]) when it
/// did not. A `local-1` start that cannot complete (bad bootstrap, no endpoint) is an error, never
/// a silent fall back to stdio.
///
/// Call it first thing in `main`, before the add-in starts any thread: it removes `CRAFT_CHANNEL`
/// from the environment, which is not safe while another thread reads the environment.
///
/// An add-in never writes to its own folder: the host checks the folder against the installed
/// files before every launch and refuses to start one that has an extra file. Keep logs, caches and
/// state in the directory named by `CRAFT_DATA_DIR`.
#[cfg(not(target_arch = "wasm32"))]
pub fn serve(addin: impl Addin + 'static) -> std::io::Result<()> {
    if std::env::var_os("CRAFT_CHANNEL").is_none_or(|v| v != "1") {
        return run_stdio(addin);
    }
    die_with_host(None)?;
    let bad = |m: String| std::io::Error::new(std::io::ErrorKind::InvalidData, m);
    // Straight from fd 0 with no buffer left behind: std's `Stdin` would keep the line, and the
    // token in it, in its 8 KiB buffer for the life of the process.
    let line = craft_channel::auth::Zeroizing::new(craft_stdout::read_stdin_line(craft_channel::auth::MAX_BOOTSTRAP_LINE)?);
    let text = std::str::from_utf8(&line).map_err(|_| bad("the bootstrap line is not text".into()))?;
    // Not for the add-in's own children: an SDK-based helper would take its stdin for a bootstrap.
    craft_stdout::remove_env_var("CRAFT_CHANNEL");
    let boot = craft_channel::auth::Bootstrap::parse(text).map_err(bad)?;
    let token = boot.token_bytes().ok_or_else(|| bad("bad token".into()))?;
    // Checked after the bootstrap is read and before any work: if the host died since it spawned
    // us, the death signal would never come, so this says so and the caller exits.
    die_with_host(Some(boot.host_pid))?;
    serve_local_with_token(addin, &boot.endpoint, token)
}

/// Connects to `endpoint` and serves with `token`, whatever the host's bootstrap said. For tests
/// that play an add-in holding the wrong token.
#[doc(hidden)]
#[cfg(not(target_arch = "wasm32"))]
pub fn serve_local_with_token(addin: impl Addin + 'static, endpoint: &str, token: craft_channel::auth::Secret) -> std::io::Result<()> {
    let (reader, writer) = craft_transport::connect(endpoint)?;
    run_with_auth(addin, reader, writer, Some(token), true)
}

/// Linux: die with the host (`PR_SET_PDEATHSIG`); elsewhere the host's job object or the end of
/// the channel does it. An error means the host is already gone.
#[cfg(not(target_arch = "wasm32"))]
fn die_with_host(expected_parent: Option<u32>) -> std::io::Result<()> {
    craft_transport::die_with_parent(expected_parent)
}

#[cfg(target_arch = "wasm32")]
fn die_with_host(_: Option<u32>) -> std::io::Result<()> {
    Ok(())
}

fn detail(f: &Failure) -> &str {
    match f {
        Failure::Refusal { detail: Some(d), .. } | Failure::Defect { detail: Some(d), .. } => d,
        _ => "",
    }
}

fn serve_loop(addin: &mut dyn Addin, shared: &Shared, rx: &Receiver<Input>, token: Option<craft_channel::auth::Secret>) {
    let mut auth = token.map(|token| Auth { token, host_nonce: Vec::new(), addin_nonce: Vec::new() });
    let mut started = false;
    let mut ready = false;
    while let Ok(input) = rx.recv() {
        let env = match input {
            Input::Message(env) => env,
            Input::Closed(reason) => {
                if let Some(reason) = reason {
                    eprintln!("craft-addin: input closed: {reason}");
                }
                return;
            }
        };
        if let Envelope::Notify { method, params } = &env {
            if ready && !method.starts_with("core.") {
                let cx = Context { shared: shared.clone(), request: 0 };
                let served = catch_unwind(AssertUnwindSafe(|| addin.notify(&cx, method, params.clone())));
                if served.is_err() {
                    eprintln!("craft-addin: the add-in panicked serving {method}");
                }
            }
            continue;
        }
        let Envelope::Request { id, method, .. } = &env else { continue };
        let (id, method) = (*id, method.clone());
        let cx = Context { shared: shared.clone(), request: id };
        let result = match method.as_str() {
            core::HELLO => {
                let r = hello(addin, &env, shared, auth.as_mut());
                started = r.is_ok();
                if auth.is_some() && !started {
                    // A host that cannot do the handshake is not the host: answer and leave.
                    eprintln!("craft-addin: the host did not offer the token handshake; exiting");
                    shared.send(&Envelope::err(id, r.err().unwrap_or_else(|| core::Code::AuthFailed.failure("No handshake."))));
                    return;
                }
                r
            }
            _ if !started => Err(core::Code::Protocol.failure("The first request must be core.hello.").with_detail(method.clone())),
            core::READY => match env.params::<Ready>() {
                Ok(r) => {
                    if let Some(a) = &auth {
                        let proved = r.auth.as_ref().is_some_and(|p| {
                            craft_channel::auth::verify(a.token.expose(), craft_channel::auth::Role::Host, &a.addin_nonce, &a.host_nonce, &p.proof)
                        });
                        if !proved {
                            eprintln!("craft-addin: the host's proof is wrong; exiting without serving");
                            shared.send(&Envelope::err(id, core::Code::AuthFailed.failure("The host did not prove it holds the launch token.")));
                            return;
                        }
                    }
                    ready = true;
                    addin.ready(&r);
                    Ok(json!({}))
                }
                Err(f) => Err(f),
            },
            core::PING => Ok(json!({})),
            core::SHUTDOWN => {
                shared.send(&Envelope::ok(id, &json!({})));
                return;
            }
            _ if !ready => Err(core::Code::Protocol.failure("A request came before core.ready.").with_detail(method.clone())),
            _ => catch_unwind(AssertUnwindSafe(|| dispatch(addin, &cx, &env, &method))).unwrap_or_else(|panic| {
                let text =
                    panic.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| panic.downcast_ref::<String>().cloned()).unwrap_or_default();
                Err(core::Code::Internal.failure("Internal error in the add-in.").with_detail(text))
            }),
        };
        let reply = match result {
            Ok(v) => Envelope::ok(id, &v),
            Err(f) => Envelope::err(id, f),
        };
        shared.send(&reply);
        shared.cancels.remove(id);
    }
}

fn hello(addin: &dyn Addin, env: &Envelope, shared: &Shared, auth: Option<&mut Auth>) -> Result<Value, Failure> {
    let host: HostHello = env.params()?;
    let reply_auth = match auth {
        None => None,
        Some(a) => {
            let ch = host.auth.as_ref().filter(|c| c.scheme == craft_channel::auth::SCHEME);
            let nonce = ch.and_then(|c| craft_channel::auth::from_hex(&c.nonce)).filter(|n| n.len() == craft_channel::auth::SECRET_LEN);
            let nonce = nonce.ok_or_else(|| core::Code::AuthFailed.failure("The host's hello carries no valid auth challenge."))?;
            let mine = random_nonce().map_err(|e| core::Code::Internal.failure("No random bytes for the handshake.").with_detail(e))?;
            let proof = craft_channel::auth::proof(a.token.expose(), craft_channel::auth::Role::Addin, &nonce, &mine)
                .ok_or_else(|| core::Code::Internal.failure("Could not compute the proof."))?;
            let reply = core::AddinAuth { scheme: craft_channel::auth::SCHEME.into(), nonce: craft_channel::auth::to_hex(&mine), proof };
            a.host_nonce = nonce;
            a.addin_nonce = mine;
            Some(reply)
        }
    };
    if let Ok(mut w) = shared.writer.lock() {
        w.outbox.set_peer_limits(host.limits);
    }
    let mut requires = vec![requirement(core::NAME, core::MAJOR, core::MINOR)];
    requires.extend(addin.requires().into_iter().filter(|r| r.name != core::NAME));
    Ok(to_json(&AddinHello {
        framing: craft_channel::frame::FRAMING_VERSION,
        addin: addin.product(),
        requires,
        optional: addin.optional(),
        limits: Limits::default(),
        auth: reply_auth,
    }))
}

fn dispatch(addin: &mut dyn Addin, cx: &Context, env: &Envelope, method: &str) -> Result<Value, Failure> {
    match method {
        commands::LIST => Ok(to_json(&commands::List { commands: addin.commands() })),
        commands::RUN => {
            let run: commands::Run = env.params()?;
            if !addin.commands().iter().any(|c| c.name == run.name) {
                return Err(core::Code::BadParams.failure("The add-in has no such command.").with_detail(run.name));
            }
            let r = addin.run_command(cx, &run.name, run.params);
            // A command usually changes the study, so every docked panel is redrawn.
            push_modules(addin, cx, None);
            if cx.cancelled() && r.is_ok() { Err(stopped()) } else { r }
        }
        ui::MODULES => Ok(to_json(&ui::Modules { modules: addin.modules() })),
        ui::DESCRIBE => {
            let d: ui::Describe = env.params()?;
            let root = addin.describe(&d.module).ok_or_else(|| unknown_module(&d.module))?;
            Ok(to_json(&Snapshot { module: d.module, instance: 1, seq: cx.shared.next_seq(), root }))
        }
        ui::INTENT => {
            let i: ui::Intent = env.params()?;
            if !addin.modules().iter().any(|m| m.id == i.module) {
                return Err(unknown_module(&i.module));
            }
            addin.intent(cx, &i.module, &i.node, &i.act, &i.phase)?;
            push_modules(addin, cx, Some(&i.module));
            let root = addin.describe(&i.module).ok_or_else(|| unknown_module(&i.module))?;
            let snapshot = Snapshot { module: i.module, instance: 1, seq: cx.shared.next_seq(), root };
            Ok(to_json(&Applied { through_seq: i.seq, snapshot: Some(snapshot) }))
        }
        workspace::LIST => {
            let workspaces = addin.workspaces();
            let modules: Vec<String> = addin.modules().into_iter().map(|m| m.id).collect();
            for w in &workspaces {
                w.check(&modules).map_err(|e| core::Code::Internal.failure("The add-in declares a broken workspace.").with_detail(e))?;
            }
            Ok(to_json(&workspace::Workspaces { workspaces }))
        }
        other => {
            let params: Value = env.params()?;
            match addin.request(cx, other, params) {
                Some(r) => {
                    if cx.cancelled() && r.is_ok() {
                        Err(stopped())
                    } else {
                        r
                    }
                }
                None => Err(core::Code::UnknownMethod.failure("The add-in does not know this request.").with_detail(other.to_owned())),
            }
        }
    }
}

fn push_modules(addin: &dyn Addin, cx: &Context, except: Option<&str>) {
    for m in addin.modules() {
        if Some(m.id.as_str()) != except
            && let Some(root) = addin.describe(&m.id)
        {
            cx.snapshot(&m.id, root);
        }
    }
}

fn unknown_module(module: &str) -> Failure {
    core::Code::BadParams.failure("The add-in has no such panel.").with_detail(module.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_channel::message::{Class, Outcome};
    use std::io::{PipeReader, PipeWriter};

    struct Greeter {
        greeted: u32,
    }

    impl Addin for Greeter {
        fn product(&self) -> Product {
            Product { id: "greeter".into(), name: "Greeter".into(), version: "1.0.0".into() }
        }
        fn commands(&self) -> Vec<CommandSpec> {
            let spec =
                |name: &str| CommandSpec { name: name.into(), title: name.into(), description: String::new(), params: json!({}), cancellable: true };
            vec![spec("greet"), spec("panic"), spec("wait")]
        }
        fn run_command(&mut self, cx: &Context, name: &str, params: Value) -> Result<Value, Failure> {
            match name {
                "greet" => {
                    let who = params.get("name").and_then(Value::as_str).ok_or_else(|| refuse("greeter.no_name", "Say who to greet.", "name"))?;
                    self.greeted += 1;
                    cx.progress(Some(1.0), "done");
                    Ok(json!({ "text": format!("Hello, {who}!"), "count": self.greeted }))
                }
                "wait" => {
                    while !cx.cancelled() {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(stopped())
                }
                _ => panic!("boom"),
            }
        }
        fn request(&mut self, cx: &Context, method: &str, params: Value) -> Option<Result<Value, Failure>> {
            match method {
                "greeter.echo" => Some(Ok(params)),
                "greeter.wait" => {
                    while !cx.cancelled() {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Some(Err(stopped()))
                }
                _ => None,
            }
        }
        fn modules(&self) -> Vec<ModuleDecl> {
            vec![ModuleDecl { id: "greeter.panel".into(), title: "Greeter".into(), role: "tool_panel".into() }]
        }
        fn describe(&self, module: &str) -> Option<Value> {
            (module == "greeter.panel")
                .then(|| node::section(module, None, vec![node::readout("greeter.panel/n", "Greeted", &self.greeted.to_string())]))
        }
        fn intent(&mut self, _: &Context, _: &str, node: &str, act: &Value, _: &str) -> Result<(), Failure> {
            if node == "greeter.panel/n" && node::is_activate(act) {
                self.greeted += 10;
            }
            Ok(())
        }
        fn notify(&mut self, cx: &Context, method: &str, params: Value) {
            if method == "design.selection" {
                self.greeted += params["faces"].as_array().map_or(0, |f| f.len() as u32);
                cx.notify("values.clear", &json!({}));
                if params["points"].is_array() {
                    use craft_channel::overlay::{FieldInfo, Legend, Set};
                    let mut set = Set {
                        id: "s".into(),
                        body: "B".into(),
                        revision: 1,
                        title: "S".into(),
                        fields: vec![FieldInfo { name: "v".into(), title: "V".into(), unit: "".into(), low: 0.0, high: 1.0 }],
                        color_by: "w".into(),
                        legend: Legend::Own,
                        lines: vec![],
                        glyphs: vec![],
                    };
                    assert!(cx.show_overlay(&set).is_err(), "color_by names no field");
                    set.color_by = "v".into();
                    cx.show_overlay(&set).unwrap();
                    cx.clear_overlay(Some("s"));
                }
            }
        }
    }

    struct Client {
        out: Outbox,
        to: PipeWriter,
        from: FrameReader<PipeReader>,
        next: u64,
    }

    impl Client {
        fn start() -> Self {
            let (addin_in, to) = std::io::pipe().unwrap();
            let (from, addin_out) = std::io::pipe().unwrap();
            std::thread::spawn(move || run(Greeter { greeted: 0 }, addin_in, addin_out).unwrap());
            Self { out: Outbox::new(Limits::default()), to, from: FrameReader::new(from, Limits::default()), next: 0 }
        }
        fn send(&mut self, env: &Envelope) {
            let (json, p) = env.encode().unwrap();
            self.out.send_message(&json, p).unwrap();
            while write_next(&mut self.out, &mut self.to).unwrap() {}
        }
        fn recv(&mut self) -> Envelope {
            match self.from.next_event().unwrap() {
                Some(Event::Message(b)) => Envelope::decode(&b).unwrap(),
                other => panic!("{other:?}"),
            }
        }
        /// Sends a request, skips notifications, returns the outcome.
        fn call(&mut self, method: &str, params: Value) -> Outcome {
            self.next += 1;
            let id = self.next;
            self.send(&Envelope::request(id, method, &params));
            loop {
                if let Envelope::Response { id: got, outcome } = self.recv() {
                    assert_eq!(got, id);
                    return outcome;
                }
            }
        }
        fn ok(&mut self, method: &str, params: Value) -> Value {
            match self.call(method, params) {
                Outcome::Result(v) => v,
                Outcome::Error(f) => panic!("{method}: {f:?}"),
            }
        }
        fn err(&mut self, method: &str, params: Value) -> Failure {
            match self.call(method, params) {
                Outcome::Error(f) => f,
                Outcome::Result(v) => panic!("{method}: {v}"),
            }
        }
        fn handshake(&mut self) -> AddinHello {
            let hello = HostHello {
                framing: 1,
                host: Product { id: "test-host".into(), name: "Test".into(), version: "0".into() },
                platform: core::Platform { os: "windows".into(), arch: "x86_64".into() },
                offers: sdk_capabilities(),
                limits: Limits::default(),
                auth: None,
            };
            let reply: AddinHello = serde_json::from_value(self.ok(core::HELLO, to_json(&hello))).unwrap();
            let negotiated = craft_channel::negotiate::negotiate_hello(&hello, &reply).unwrap();
            self.ok(core::READY, to_json(&negotiated.ready()));
            reply
        }
    }

    #[test]
    fn hello_command_and_panel() {
        let mut c = Client::start();
        let hello = c.handshake();
        let names: Vec<_> = hello.requires.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["core", "ui", "addin-commands"]);
        assert_eq!(c.ok(core::PING, json!({})), json!({}));

        let list: commands::List = serde_json::from_value(c.ok(commands::LIST, json!({}))).unwrap();
        assert_eq!(list.commands.len(), 3);
        let r = c.ok(commands::RUN, json!({"name": "greet", "params": {"name": "Gabe"}}));
        assert_eq!(r, json!({"text": "Hello, Gabe!", "count": 1}));

        let s: Snapshot = serde_json::from_value(c.ok(ui::DESCRIBE, json!({"module": "greeter.panel"}))).unwrap();
        assert_eq!(craft_channel::ui::check_tree("greeter.panel", &s.root), Ok(()));
        let intent = json!({"module": "greeter.panel", "instance": 1, "seq": 7, "node": "greeter.panel/n", "act": "activate", "phase": "commit"});
        let applied: Applied = serde_json::from_value(c.ok(ui::INTENT, intent)).unwrap();
        assert_eq!(applied.through_seq, 7);
        let after = applied.snapshot.unwrap();
        assert!(after.seq > s.seq);
        assert_eq!(after.root.pointer("/kind/group/children/0/kind/readout/value/user"), Some(&json!("11")));

        assert_eq!(c.ok(core::SHUTDOWN, json!({})), json!({}));
        assert_eq!(c.from.next_event().unwrap(), None);
    }

    #[test]
    fn bad_input_is_refused_and_panics_are_defects() {
        let mut c = Client::start();
        assert_eq!(c.err(commands::LIST, json!({})).class(), Class::Defect);
        c.handshake();
        let cases = [
            (commands::RUN, json!({"name": "greet", "params": {"name": 5}}), Class::Refusal, "greeter.no_name"),
            (commands::RUN, json!({"name": 7}), Class::Refusal, "core.bad_params"),
            (commands::RUN, json!([1, 2]), Class::Refusal, "core.bad_params"),
            (commands::RUN, json!({"name": "nope"}), Class::Refusal, "core.bad_params"),
            (ui::DESCRIBE, json!({"module": "other.panel"}), Class::Refusal, "core.bad_params"),
            (ui::INTENT, json!({"module": "greeter.panel"}), Class::Refusal, "core.bad_params"),
            ("mesh.get", json!({}), Class::Defect, "core.unknown_method"),
            (commands::RUN, json!({"name": "panic"}), Class::Defect, "core.internal"),
        ];
        for (method, params, class, code) in cases {
            let f = c.err(method, params.clone());
            assert_eq!((f.class(), f.code().as_str()), (class, code), "{method} {params}");
        }
        assert_eq!(c.ok(core::PING, json!({})), json!({}));
    }

    #[test]
    fn notifications_reach_the_addin_after_ready_only() {
        let mut c = Client::start();
        c.send(&Envelope::notify("design.selection", &json!({"faces": [{"body": "B", "face": 1}]})));
        c.handshake();
        c.send(&Envelope::notify("design.selection", &json!({"faces": [{"body": "B", "face": 1}, {"body": "B", "face": 2}]})));
        assert_eq!(c.recv().method(), Some("values.clear"));
        let r = c.ok(commands::RUN, json!({"name": "greet", "params": {"name": "x"}}));
        assert_eq!(r["count"], 3);
    }

    #[test]
    fn overlays_go_out_checked() {
        let mut c = Client::start();
        c.handshake();
        c.send(&Envelope::notify("design.selection", &json!({"faces": [], "points": []})));
        assert_eq!(c.recv().method(), Some("values.clear"));
        assert_eq!(c.recv().method(), Some("overlay.show"));
        assert_eq!(c.recv().method(), Some("overlay.clear"));
    }

    #[test]
    fn the_addins_own_requests_are_served_and_cancellable() {
        let mut c = Client::start();
        c.handshake();
        assert_eq!(c.ok("greeter.echo", json!({"a": 1})), json!({"a": 1}));
        assert_eq!(c.err("greeter.nothing", json!({})).code().as_str(), "core.unknown_method");
        c.send(&Envelope::request(60, "greeter.wait", &json!({})));
        c.send(&Envelope::notify(core::CANCEL, &core::Cancel { request: 60 }));
        let Envelope::Response { id: 60, outcome: Outcome::Error(f) } = c.recv() else { panic!("not the stopped response") };
        assert_eq!(f.class(), Class::Stopped);
    }

    #[test]
    fn cancel_stops_the_running_command() {
        let mut c = Client::start();
        c.handshake();
        c.send(&Envelope::request(50, commands::RUN, &json!({"name": "wait"})));
        c.send(&Envelope::notify(core::CANCEL, &core::Cancel { request: 50 }));
        let f = loop {
            match c.recv() {
                Envelope::Response { id: 50, outcome: Outcome::Error(f) } => break f,
                Envelope::Notify { method, .. } => assert_eq!(method, ui::SNAPSHOT),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(f.class(), Class::Stopped);
        assert_eq!(c.ok(core::PING, json!({})), json!({}));
    }
}
