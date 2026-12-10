//! Starting an add-in as a child process and keeping it running.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use craft_channel::auth;
use craft_channel::frame::{FRAMING_VERSION, Limits};
use craft_channel::message::Failure;
use craft_channel::message::core::{self, AddinHello, CapabilityVersion, HostHello, Platform, Product};
use craft_channel::negotiate::{Negotiated, negotiate_hello};
use serde::Serialize;
use serde_json::Value;

use crate::connection::{Connection, Incoming, Pending, Watchdog, exited};
use crate::trust::{self, TrustPolicy, TrustSpec, Verified};

/// What the host tells every add-in about itself.
#[derive(Clone)]
pub struct HostInfo {
    pub product: Product,
    pub platform: Platform,
    pub offers: Vec<CapabilityVersion>,
    pub limits: Limits,
    /// The liveness rule applied to every add-in this host starts.
    pub watchdog: Watchdog,
    /// Pins, the Developer add-ins switch and the rest of the launch check.
    pub trust: TrustPolicy,
    /// The host's folder for add-in data. Each add-in gets `<data_dir>/<id>` created and named in
    /// `CRAFT_DATA_DIR`: the one place it may write. An add-in never writes to its own folder (the
    /// launch check refuses a folder with files it was not installed with).
    pub data_dir: Option<PathBuf>,
    /// Test hook: told the endpoint of each `local-1` launch just before the host accepts on it,
    /// so a test can play the impostor that gets there first.
    #[doc(hidden)]
    #[cfg(any(test, feature = "testkit"))]
    pub observe_endpoint: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

impl HostInfo {
    /// A host that offers `offers`, on this platform, with default limits and watchdog and no data
    /// folder; set the public fields to change that. The trust policy is explicit: a host passes
    /// [`TrustPolicy::enforcing`]; only a tool that starts its own programs passes
    /// [`TrustPolicy::off`]. Tools that play a host (the simulator, the conformance suite) use this
    /// rather than a struct literal, which has test-only fields.
    pub fn new(product: Product, offers: Vec<CapabilityVersion>, trust: TrustPolicy) -> Self {
        Self {
            product,
            platform: Self::platform_here(),
            offers,
            limits: Limits::default(),
            watchdog: Watchdog::default(),
            trust,
            data_dir: None,
            #[cfg(any(test, feature = "testkit"))]
            observe_endpoint: None,
        }
    }

    pub fn platform_here() -> Platform {
        Platform { os: std::env::consts::OS.into(), arch: std::env::consts::ARCH.into() }
    }

    fn hello(&self) -> HostHello {
        HostHello {
            framing: FRAMING_VERSION,
            host: self.product.clone(),
            platform: self.platform.clone(),
            offers: self.offers.clone(),
            limits: self.limits,
            auth: None,
        }
    }
}

/// How host and add-in carry the channel. `Local1` is a named pipe pair or a Unix socket made
/// per launch, with the token handshake; `Stdio1` is the add-in's stdin and stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    Local1,
    Stdio1,
}

impl Transport {
    pub const fn name(self) -> &'static str {
        match self {
            Transport::Local1 => "local-1",
            Transport::Stdio1 => "stdio-1",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        [Transport::Local1, Transport::Stdio1].into_iter().find(|t| t.name() == name)
    }
}

/// How to start one add-in: argv only, never a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// The transports the add-in speaks, preferred first; never empty in practice (a host treats
    /// empty as `[Stdio1]`).
    pub transports: Vec<Transport>,
    /// What the manifest declares. When set, the add-in's hello may not ask for more.
    pub scope: Option<Scope>,
    /// What the launch check needs. A host that enforces trust refuses a spec without it.
    pub trust: Option<TrustSpec>,
}

/// The capabilities a manifest declares: the ceiling for the hello.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Scope {
    pub requires: Vec<core::Requirement>,
    pub optional: Vec<core::Requirement>,
}

impl Scope {
    /// The hello's requirements must be a subset of the manifest's: each capability and major
    /// listed there, at no higher a minor. `core` is implied. A hello that asks for more is
    /// refused as a protocol breach.
    pub fn check(&self, hello: &AddinHello) -> Result<(), Failure> {
        for r in hello.requires.iter().chain(&hello.optional) {
            if r.name == core::NAME {
                continue;
            }
            let declared = self.requires.iter().chain(&self.optional).any(|m| m.name == r.name && m.major == r.major && r.minor <= m.minor);
            if !declared {
                return Err(core::Code::Protocol
                    .failure("The add-in asked for a capability its manifest does not declare.")
                    .with_detail(format!("{}@{}.{}", r.name, r.major, r.minor)));
            }
        }
        Ok(())
    }
}

const STDERR_LINES: usize = 200;

struct Spawned {
    child: Child,
    /// Windows: the job that kills the add-in (and anything it started) when this is dropped or
    /// the host dies. One per add-in, so ending one never touches another.
    #[cfg(windows)]
    job: Option<craft_transport::KillOnClose>,
    stderr: Option<ChildStderr>,
    /// Set for `local-1`: where the host listens, kept until the connection is accepted.
    endpoint: Option<(craft_transport::Listener, String, auth::Secret)>,
}

fn random(n: usize) -> Result<Vec<u8>, Failure> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| core::Code::Internal.failure("No random bytes for the handshake.").with_detail(e.to_string()))?;
    Ok(b)
}

fn started_failure(spec: &LaunchSpec, e: impl std::fmt::Display) -> Failure {
    core::Code::AddinExited.failure(format!("The add-in could not be started: {e}.")).with_detail(spec.executable.display().to_string())
}

/// Step 3 to 6 of TRANSPORT.md 4.2 for `local-1` (endpoint and token first), then the spawn.
/// Linux: the held, checked file itself (`/proc/self/fd/N`), so what runs is what was hashed and
/// not whatever the path names by then. Native executables only: a `#!` script would hand its
/// interpreter a descriptor that is closed by then, and those keep the path. Elsewhere `None`.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn held_program(held: &[craft_verify::OpenedFile], exe: &Path) -> Option<(PathBuf, std::ffi::OsString)> {
    use std::os::unix::fs::FileExt;
    let opened = held.iter().find(|o| o.path() == exe)?;
    let mut magic = [0u8; 2];
    opened.file().read_exact_at(&mut magic, 0).ok()?;
    (&magic != b"#!").then(|| (opened.exec_path(), exe.as_os_str().to_owned()))
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn held_program(_held: &[craft_verify::OpenedFile], _exe: &Path) -> Option<(PathBuf, std::ffi::OsString)> {
    None
}

/// `<base>/<id>`, created for this user only (Unix mode 0700) and then checked: no link at it or
/// above it, and nobody else able to change it (Windows: the DACL it inherits from `base` is
/// checked, so a loose parent fails closed). Other users never read an add-in's logs or tokens.
fn private_data_dir(base: &Path, id: &str) -> std::io::Result<PathBuf> {
    let own = base.join(id);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&own)?;
    craft_verify::check_folder_private(&own, base).map_err(|v| std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{v:?}")))?;
    Ok(own)
}

fn spawn(spec: &LaunchSpec, transport: Transport, data_dir: Option<&Path>, held: &[craft_verify::OpenedFile]) -> Result<Spawned, Failure> {
    let endpoint = match transport {
        Transport::Stdio1 => None,
        Transport::Local1 => {
            let token = auth::Secret::new(random(auth::SECRET_LEN)?);
            let (listener, name) = craft_transport::Listener::create()
                .map_err(|e| core::Code::Internal.failure("The channel endpoint could not be created.").with_detail(e.to_string()))?;
            Some((listener, name, token))
        }
    };
    let mut cmd = match held_program(held, &spec.executable) {
        Some((path, arg0)) => {
            #[cfg(unix)]
            let c = {
                let mut c = Command::new(path);
                std::os::unix::process::CommandExt::arg0(&mut c, arg0);
                c
            };
            #[cfg(not(unix))]
            let c = {
                let _ = arg0;
                Command::new(path)
            };
            c
        }
        None => Command::new(&spec.executable),
    };
    cmd.args(&spec.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if endpoint.is_some() {
        cmd.env("CRAFT_CHANNEL", "1");
    } else {
        // A host that itself has it set must not turn a stdio add-in's first frame into a bootstrap.
        cmd.env_remove("CRAFT_CHANNEL");
    }
    if let Some(dir) = &spec.cwd {
        cmd.current_dir(dir);
    }
    // Python add-ins would write __pycache__ into their own folder, which the next launch check
    // reads as a changed folder.
    cmd.env("PYTHONDONTWRITEBYTECODE", "1");
    match (data_dir, spec.trust.as_ref()) {
        (Some(base), Some(t)) => {
            let own = private_data_dir(base, &t.id)
                .map_err(|e| core::Code::Internal.failure("The add-in's data folder could not be made private.").with_detail(e.to_string()))?;
            cmd.env("CRAFT_DATA_DIR", &own);
        }
        _ => {
            cmd.env_remove("CRAFT_DATA_DIR");
        }
    }
    #[cfg_attr(not(windows), allow(unused_variables))]
    let (mut child, job) = spawn_on_spawner_thread(cmd).map_err(|e| started_failure(spec, e))?;
    let stderr = child.stderr.take();
    if let Some((_, name, token)) = &endpoint {
        // The bootstrap line goes down stdin, which is then closed: only the process the host
        // started can read it, and it is not on any command line.
        let line = auth::Bootstrap::local_1(name, token.expose(), std::process::id()).to_line();
        let sent = child.stdin.take().map(|mut stdin| stdin.write_all(&line));
        if !matches!(sent, Some(Ok(()))) {
            // The child is gone or never read it; the accept below reports what it printed.
            return Ok(Spawned {
                child,
                #[cfg(windows)]
                job,
                stderr,
                endpoint,
            });
        }
    }
    Ok(Spawned {
        child,
        #[cfg(windows)]
        job,
        stderr,
        endpoint,
    })
}

/// What starting a child gives back: the child and, on Windows, the job it was started inside.
type Started = (Child, StartJob);
#[cfg(windows)]
type StartJob = Option<craft_transport::KillOnClose>;
#[cfg(not(windows))]
type StartJob = ();

type SpawnJob = (Command, std::sync::mpsc::Sender<std::io::Result<Started>>);

/// Windows: the child is created suspended, put in a fresh job and only then resumed, so nothing
/// it starts can be outside the job. Elsewhere a plain spawn.
fn start(mut cmd: Command) -> std::io::Result<Started> {
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: a GUI host must not flash a console per add-in.
        let job = craft_transport::KillOnClose::new()?;
        let child = craft_transport::spawn_in_job(&mut cmd, &job, 0x0800_0000)?;
        Ok((child, Some(job)))
    }
    #[cfg(not(windows))]
    {
        cmd.spawn().map(|c| (c, ()))
    }
}

/// Starts children from one thread that lives as long as the host. Linux ties an add-in's
/// `PR_SET_PDEATHSIG` to the thread that spawned it, not the process: a child spawned from a
/// background thread that then ends would be killed with it. Callers (a UI's launch worker) can
/// therefore be short-lived.
fn spawn_on_spawner_thread(cmd: Command) -> std::io::Result<Started> {
    static SPAWNER: std::sync::OnceLock<Mutex<std::sync::mpsc::Sender<SpawnJob>>> = std::sync::OnceLock::new();
    let tx = match SPAWNER.get() {
        Some(tx) => tx,
        None => {
            let (tx, rx) = std::sync::mpsc::channel::<SpawnJob>();
            std::thread::Builder::new().name("craft-host-spawner".into()).spawn(move || {
                for (cmd, reply) in rx {
                    let _ = reply.send(start(cmd));
                }
            })?;
            SPAWNER.get_or_init(|| Mutex::new(tx))
        }
    };
    let (reply, wait) = std::sync::mpsc::channel();
    tx.lock()
        .map_err(|_| std::io::Error::other("the spawner is gone"))?
        .send((cmd, reply))
        .map_err(|_| std::io::Error::other("the spawner is gone"))?;
    wait.recv().map_err(|_| std::io::Error::other("the spawner is gone"))?
}

fn drain(stream: Option<impl Read + Send + 'static>, sink: &Arc<Mutex<VecDeque<String>>>) {
    let (Some(stream), sink) = (stream, sink.clone()) else { return };
    let _ = std::thread::Builder::new().name("craft-host-drain".into()).spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if let Ok(mut l) = sink.lock() {
                if l.len() == STDERR_LINES {
                    l.pop_front();
                }
                l.push_back(line);
            }
        }
    });
}

/// Whether the peer the transport identified is the process the host started. No answer is not a yes.
fn peer_is_child(peer_pid: Option<u32>, child_pid: u32) -> bool {
    peer_pid == Some(child_pid)
}

/// Steps 7 of 4.2: accept with the launch deadline while watching the child, check who
/// connected, and start the connection in handshake mode.
fn connect_local(
    child: &mut Child,
    endpoint: Option<(craft_transport::Listener, String, auth::Secret)>,
    host: &HostInfo,
    deadline: Instant,
    lines: &Arc<Mutex<VecDeque<String>>>,
) -> Result<(Connection, Receiver<Incoming>, Option<auth::Secret>), Failure> {
    let _ = host; // only the test hook reads it
    let Some((listener, name, token)) = endpoint else { return Err(core::Code::Internal.failure("No endpoint.")) };
    #[cfg(any(test, feature = "testkit"))]
    if let Some(observe) = &host.observe_endpoint {
        observe(&name);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("craft-host-accept".into()).spawn(move || {
        let _ = tx.send(listener.accept(deadline));
    });
    let accepted = loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(r) => break r,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if !matches!(child.try_wait(), Ok(None)) {
                    // The child ended before it connected. Connect to our own listener so the
                    // accept thread returns now and the endpoint is gone, then report.
                    let _ = craft_transport::connect(&name);
                    let _ = rx.recv_timeout(Duration::from_secs(1));
                    let tail: Vec<String> = lines.lock().map(|l| l.iter().rev().take(5).rev().cloned().collect()).unwrap_or_default();
                    let f = core::Code::AddinExited.failure("The add-in stopped before it connected.");
                    return Err(if tail.is_empty() { f } else { f.with_detail(tail.join("\n")) });
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(core::Code::Internal.failure("The accept thread ended.")),
        }
    };
    let (reader, writer, peer) = accepted.map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut => core::Code::Timeout.failure("The add-in did not connect in time."),
        std::io::ErrorKind::PermissionDenied => {
            // Windows: the two pipes were opened by different processes. Unix: another user's uid.
            core::Code::AuthFailed.failure("The add-in's channel was opened by a program that is not the add-in.").with_detail(e.to_string())
        }
        _ => core::Code::Internal.failure("Accepting the add-in's connection failed.").with_detail(e.to_string()),
    })?;
    // A missing pid is a failure too (another PID namespace, a platform that cannot tell): the token
    // would still have to be proved, but an unidentified peer does not get as far as the handshake.
    if !peer_is_child(peer.pid, child.id()) {
        return Err(core::Code::AuthFailed.failure("A program other than the add-in connected to its channel.").with_detail(format!(
            "pid {:?}, expected {}",
            peer.pid,
            child.id()
        )));
    }
    let (conn, incoming) = Connection::start_handshaking(reader, writer);
    Ok((conn, incoming, Some(token)))
}

pub struct AddinProcess {
    child: Child,
    #[cfg(windows)]
    _job: Option<craft_transport::KillOnClose>,
    pub conn: Connection,
    pub incoming: Receiver<Incoming>,
    pub hello: AddinHello,
    pub negotiated: Negotiated,
    /// What the launch check established; a first-use developer add-in's pin is in here for the
    /// host to store.
    pub verified: Option<Verified>,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

impl AddinProcess {
    /// Starts the child over the first transport its spec lists, exchanges hellos, negotiates and
    /// sends `core.ready`. A Block (missing capability, framing), a failed authentication or a
    /// failure to start comes back as the error; the child is killed.
    pub fn launch(spec: &LaunchSpec, host: &HostInfo, timeout: Duration) -> Result<Self, Failure> {
        // The checked files stay open (Windows: nobody can write to or delete them) until the add-in is ready.
        let (verified, held) = if host.trust.enforce {
            // Before anything starts: a folder that is not the installed one is a Block.
            let ts = spec.trust.as_ref().ok_or_else(|| {
                core::Code::AddinUntrusted
                    .failure("This add-in was started without its trust record.")
                    .with_remedy(craft_channel::Remedy::UpdateAddin)
            })?;
            let (v, held) = trust::check_launch_held(&host.trust, ts, &spec.executable)?;
            (Some(v), held)
        } else {
            (None, Vec::new())
        };
        let transport = spec.transports.first().copied().unwrap_or(Transport::Stdio1);
        let start = Instant::now();
        // `held` (bound above) lives to the end of this function, which is after the handshake: the program has
        // mapped its static imports by then, so those DLLs were not swappable until it was running.
        // (Delay-loaded DLLs come later and rest on the folder privacy check.)
        let mut spawned = spawn(spec, transport, host.data_dir.as_deref(), &held)?;
        let lines: Arc<Mutex<VecDeque<String>>> = Arc::default();
        drain(spawned.stderr.take(), &lines);
        let (conn, incoming, token) = match transport {
            Transport::Stdio1 => {
                let (Some(stdin), Some(stdout)) = (spawned.child.stdin.take(), spawned.child.stdout.take()) else {
                    let _ = spawned.child.kill();
                    return Err(core::Code::Internal.failure("The add-in's pipes were not created."));
                };
                let (conn, incoming) = Connection::start_handshaking(stdout, stdin);
                (conn, incoming, None)
            }
            Transport::Local1 => {
                // The channel is the endpoint; stdout is only a log, drained like stderr.
                drain(spawned.child.stdout.take(), &lines);
                match connect_local(&mut spawned.child, spawned.endpoint.take(), host, start + timeout, &lines) {
                    Ok(c) => c,
                    Err(f) => {
                        let _ = spawned.child.kill();
                        let _ = spawned.child.wait();
                        return Err(f);
                    }
                }
            }
        };
        let mut process = Self {
            child: spawned.child,
            #[cfg(windows)]
            _job: spawned.job,
            conn,
            incoming,
            hello: placeholder_hello(),
            negotiated: Negotiated { capabilities: vec![], absent: vec![] },
            stderr: lines,
            verified,
        };
        match process.handshake(spec, host, start + timeout, token.as_ref().map(auth::Secret::expose)) {
            Ok(()) => {
                process.conn.watch(host.watchdog);
                Ok(process)
            }
            Err(f) => {
                process.kill();
                Err(process.explain(f))
            }
        }
    }

    fn handshake(&mut self, spec: &LaunchSpec, host: &HostInfo, deadline: Instant, token: Option<&[u8]>) -> Result<(), Failure> {
        // Each call gets what is left of the launch deadline, not a fresh timeout.
        let left = || deadline.saturating_duration_since(Instant::now());
        let mut hello = host.hello();
        let host_nonce = match token {
            Some(_) => Some(random(auth::SECRET_LEN)?),
            None => None,
        };
        hello.auth = host_nonce.as_ref().map(|n| core::HostAuth { scheme: auth::SCHEME.into(), nonce: auth::to_hex(n) });
        let reply = self.conn.call(core::HELLO, &hello, left())?;
        let addin: AddinHello =
            serde_json::from_value(reply).map_err(|e| core::Code::Protocol.failure("The add-in's hello is malformed.").with_detail(e.to_string()))?;
        let mut ready_auth = None;
        if let (Some(token), Some(nh)) = (token, &host_nonce) {
            let proved = addin.auth.as_ref().filter(|a| a.scheme == auth::SCHEME).and_then(|a| {
                let na = auth::from_hex(&a.nonce).filter(|n| n.len() == auth::SECRET_LEN)?;
                auth::verify(token, auth::Role::Addin, nh, &na, &a.proof).then_some(na)
            });
            let Some(na) = proved else {
                return Err(core::Code::AuthFailed
                    .failure("The program that connected did not prove it was started by SolidCraft.")
                    .with_detail("the hello answer has no valid auth proof"));
            };
            let proof = auth::proof(token, auth::Role::Host, &na, nh).ok_or_else(|| core::Code::Internal.failure("Could not compute the proof."))?;
            ready_auth = Some(core::ReadyAuth { proof });
        }
        if let Some(scope) = &spec.scope {
            scope.check(&addin)?;
        }
        let negotiated = negotiate_hello(&hello, &addin)?;
        self.conn.grant(negotiated.capabilities.iter().map(|c| c.name.clone()));
        self.conn.set_peer_limits(addin.limits);
        self.conn.establish(craft_channel::grant::receive_limits(&negotiated.capabilities, host.limits));
        let mut ready = negotiated.ready();
        ready.auth = ready_auth;
        self.conn.call(core::READY, &ready, left())?;
        self.hello = addin;
        self.negotiated = negotiated;
        Ok(())
    }

    /// An exit while starting says more with the last stderr lines.
    fn explain(&self, f: Failure) -> Failure {
        if f.code().as_str() != core::Code::AddinExited.as_str() {
            return f;
        }
        let tail = self.stderr_tail(5).join("\n");
        if tail.is_empty() { f } else { f.with_detail(tail) }
    }

    /// Tells the watchdog a workspace of this add-in is on screen, so it is pinged while idle.
    pub fn set_workspace_shown(&self, shown: bool) {
        self.conn.set_watch_active(shown);
    }

    pub fn request(&self, method: &str, params: &impl Serialize) -> Pending {
        self.conn.request(method, params)
    }

    pub fn call(&self, method: &str, params: &impl Serialize, timeout: Duration) -> Result<Value, Failure> {
        self.conn.call(method, params, timeout)
    }

    pub fn is_running(&mut self) -> bool {
        !self.conn.is_closed() && matches!(self.child.try_wait(), Ok(None))
    }

    pub fn stderr_tail(&self, n: usize) -> Vec<String> {
        self.stderr.lock().map(|l| l.iter().rev().take(n).rev().cloned().collect()).unwrap_or_default()
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Asks the add-in to exit, then kills it if it has not within `grace`.
    pub fn shutdown(mut self, grace: Duration) {
        let _ = self.conn.call(core::SHUTDOWN, &core::Shutdown { reason: None }, grace);
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.kill();
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for AddinProcess {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.kill();
        }
    }
}

fn placeholder_hello() -> AddinHello {
    AddinHello {
        framing: FRAMING_VERSION,
        addin: Product { id: String::new(), name: String::new(), version: String::new() },
        requires: vec![],
        optional: vec![],
        limits: Limits::default(),
        auth: None,
    }
}

/// Keeps one add-in running: starts it on first use and again after it stops, counting restarts.
pub struct Supervisor {
    pub spec: LaunchSpec,
    pub host: HostInfo,
    pub timeout: Duration,
    process: Option<AddinProcess>,
    pub generation: u64,
}

impl Supervisor {
    pub fn new(spec: LaunchSpec, host: HostInfo) -> Self {
        Self { spec, host, timeout: Duration::from_secs(10), process: None, generation: 0 }
    }

    /// The running process, starting it if needed.
    pub fn process(&mut self) -> Result<&mut AddinProcess, Failure> {
        if !self.process.as_mut().is_some_and(AddinProcess::is_running) {
            self.process = None;
            let p = AddinProcess::launch(&self.spec, &self.host, self.timeout)?;
            self.generation += 1;
            self.process = Some(p);
        }
        self.process.as_mut().ok_or_else(|| exited(None))
    }

    /// The process if one was started, running or not; never starts one.
    pub fn current(&mut self) -> Option<&mut AddinProcess> {
        self.process.as_mut()
    }

    /// Takes a process started elsewhere (a background thread), so starting never blocks a frame.
    pub fn adopt(&mut self, p: AddinProcess) {
        if let Some(old) = self.process.replace(p) {
            drop(old);
        }
        self.generation += 1;
    }

    /// Hands the process out, for a shutdown that must not block the caller.
    pub fn take(&mut self) -> Option<AddinProcess> {
        self.process.take()
    }

    pub fn restart(&mut self) -> Result<&mut AddinProcess, Failure> {
        self.stop(Duration::from_millis(500));
        self.process()
    }

    pub fn kill(&mut self) {
        if let Some(p) = self.process.as_mut() {
            p.kill();
        }
    }

    pub fn stop(&mut self, grace: Duration) {
        if let Some(p) = self.process.take() {
            p.shutdown(grace);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unidentified_peer_is_not_the_child() {
        assert!(super::peer_is_child(Some(7), 7));
        assert!(!super::peer_is_child(Some(8), 7));
        assert!(!super::peer_is_child(None, 7));
    }
}
