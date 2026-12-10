//! The host's end of one channel: a writer thread draining an [`Outbox`] into the child's stdin,
//! a reader thread matching responses to waiting requests and passing notifications on.
//!
//! When the stream ends, every waiting request completes with `core.addin_exited` (a Refusal
//! whose remedy is restart), so nothing waits forever on a dead child.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use craft_channel::frame::{Event, Limits};
use craft_channel::message::core;
use craft_channel::message::{Envelope, Failure, Outcome};
use craft_channel::outbox::Outbox;
use craft_channel::stream::{FrameReader, ReadError};
use serde::Serialize;
use serde_json::Value;

/// What arrives from the add-in other than responses.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Notify {
        method: String,
        params: Value,
    },
    /// The stream ended. `reason` is set when it ended badly (garbage on stdout, a broken pipe).
    Closed {
        reason: Option<String>,
    },
    /// The watchdog changed its mind about the add-in: not responding (offer Wait / Restart) or
    /// responding again.
    Health(Health),
    /// The add-in sent a request or notification for a capability it was not granted. It was
    /// dropped (a request is answered `core.unknown_method`) and the connection kept.
    Refused {
        method: String,
    },
}

/// How the watchdog sees the add-in (TRANSPORT.md 4.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    Responsive,
    NotResponding(Reason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// This many consecutive `core.ping`s went unanswered.
    MissedPings(u32),
    /// One write has made no progress for the stall limit, so the add-in is not reading. A
    /// blocked write cannot be cancelled from another thread; killing the child ends it.
    WriteStalled,
}

/// The liveness rule: while a request is open or a workspace is shown, ping every `ping_every`;
/// `missed_limit` unanswered pings, or one write stuck for `write_stall`, mean not responding.
#[derive(Debug, Clone, Copy)]
pub struct Watchdog {
    pub ping_every: Duration,
    pub missed_limit: u32,
    pub write_stall: Duration,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self { ping_every: Duration::from_secs(5), missed_limit: 3, write_stall: Duration::from_secs(10) }
    }
}

type Waiter = Sender<Result<Value, Failure>>;

/// Called on the reader thread after each response or notification arrives, so a UI that sleeps
/// between frames can wake for it.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Default)]
struct Wake(Arc<Mutex<Option<Waker>>>);

impl Wake {
    fn wake(&self) {
        let waker = self.0.lock().ok().and_then(|w| w.clone());
        if let Some(waker) = waker {
            waker();
        }
    }
}

struct Out {
    outbox: Mutex<Outbox>,
    ready: Condvar,
}

/// The receive side's state: handshake limits until [`Connection::establish`].
#[derive(Default)]
struct Recv {
    /// Limits to switch to; taken by the reader after the next event.
    next: Mutex<Option<Limits>>,
    established: AtomicBool,
    /// Capability names the add-in may speak (`core` and what was negotiated); none until set.
    granted: Mutex<Option<std::collections::HashSet<String>>>,
}

impl Recv {
    fn allows(&self, method: &str) -> bool {
        let cap = method.split('.').next().unwrap_or_default();
        self.granted.lock().map(|g| g.as_ref().is_none_or(|g| cap == core::NAME || g.contains(cap))).unwrap_or(false)
    }
}

/// Everything the connection's threads and its watchdog share.
struct Core {
    out: Out,
    waiting: Arc<Mutex<HashMap<u64, Waiter>>>,
    closed: AtomicBool,
    next_id: AtomicU64,
    /// When the writer thread began the write it is in, while it is in one.
    write_since: Mutex<Option<Instant>>,
}

pub struct Connection {
    recv: Arc<Recv>,
    core: Arc<Core>,
    events: Sender<Incoming>,
    watch_active: Arc<AtomicBool>,
    health: Arc<Mutex<Health>>,
    wake: Wake,
}

/// A request in flight.
pub struct Pending {
    pub id: u64,
    rx: Receiver<Result<Value, Failure>>,
    /// Where this request waits for its answer. Dropping the `Pending` removes it, so a request
    /// nobody waits for any more (timed out, a ping the watchdog gave up on) is not counted as open.
    waiting: Arc<Mutex<HashMap<u64, Waiter>>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Ok(mut w) = self.waiting.lock() {
            w.remove(&self.id);
        }
    }
}

impl Pending {
    pub fn wait(&self, timeout: Duration) -> Result<Value, Failure> {
        match self.rx.recv_timeout(timeout) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                Err(core::Code::Timeout.failure(format!("The add-in did not answer within {} s.", timeout.as_secs_f32())))
            }
            Err(RecvTimeoutError::Disconnected) => Err(exited(None)),
        }
    }

    /// The result if it has arrived.
    pub fn try_take(&self) -> Option<Result<Value, Failure>> {
        self.rx.try_recv().ok()
    }
}

pub(crate) fn exited(reason: Option<&str>) -> Failure {
    let f = core::Code::AddinExited.failure("The add-in stopped.");
    match reason {
        Some(r) => f.with_detail(r.to_owned()),
        None => f,
    }
}

impl Connection {
    /// Starts the reader and writer threads. `limits` bound what this side accepts.
    pub fn start(input: impl Read + Send + 'static, output: impl Write + Send + 'static, limits: Limits) -> (Self, Receiver<Incoming>) {
        let (c, rx) = Self::start_unauthenticated(input, output, limits);
        c.recv.established.store(true, Ordering::SeqCst);
        (c, rx)
    }

    /// Like [`Connection::start`] for a peer that has not proved itself yet: until
    /// [`Connection::establish`] it may send one small message (the hello response), no buffers,
    /// and no requests or notifications.
    pub fn start_handshaking(input: impl Read + Send + 'static, output: impl Write + Send + 'static) -> (Self, Receiver<Incoming>) {
        Self::start_unauthenticated(input, output, Limits::handshake())
    }

    fn start_unauthenticated(input: impl Read + Send + 'static, output: impl Write + Send + 'static, limits: Limits) -> (Self, Receiver<Incoming>) {
        let recv = Arc::new(Recv::default());
        let core = Arc::new(Core {
            out: Out { outbox: Mutex::new(Outbox::new(Limits::default())), ready: Condvar::new() },
            waiting: Arc::default(),
            closed: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            write_since: Mutex::new(None),
        });
        let (tx, rx) = mpsc::channel();
        let events = tx.clone();

        let w_core = core.clone();
        let _ = std::thread::Builder::new().name("craft-host-writer".into()).spawn(move || write_loop(output, &w_core));

        let wake = Wake::default();
        let (r_core, r_wake, r_recv) = (core.clone(), wake.clone(), recv.clone());
        let _ = std::thread::Builder::new().name("craft-host-reader".into()).spawn(move || {
            let reason = read_loop(input, limits, &r_recv, &r_core.out, &r_core.waiting, &tx, &r_wake);
            r_core.closed.store(true, Ordering::SeqCst);
            r_core.out.ready.notify_all();
            let waiters: Vec<Waiter> = r_core.waiting.lock().map(|mut w| w.drain().map(|(_, s)| s).collect()).unwrap_or_default();
            for w in waiters {
                let _ = w.send(Err(exited(reason.as_deref())));
            }
            let _ = tx.send(Incoming::Closed { reason });
            r_wake.wake();
        });
        (Self { recv, core, events, watch_active: Arc::default(), health: Arc::new(Mutex::new(Health::Responsive)), wake }, rx)
    }

    /// The peer has proved itself: from the frame after the next response on, `limits` apply and
    /// requests and notifications are accepted. Call before sending the message whose response
    /// the peer may follow with anything beyond the handshake (`core.ready`).
    pub fn establish(&self, limits: Limits) {
        if let Ok(mut n) = self.recv.next.lock() {
            *n = Some(limits);
        }
        self.recv.established.store(true, Ordering::SeqCst);
    }

    /// Tells the watchdog a workspace of this add-in is shown, so it is pinged even with no
    /// request open.
    pub fn set_watch_active(&self, shown: bool) {
        self.watch_active.store(shown, Ordering::SeqCst);
    }

    pub fn health(&self) -> Health {
        self.health.lock().map(|h| h.clone()).unwrap_or(Health::Responsive)
    }

    /// Starts the watchdog thread; it ends with the connection.
    pub fn watch(&self, rule: Watchdog) {
        let (core, events, active, health, wake) =
            (self.core.clone(), self.events.clone(), self.watch_active.clone(), self.health.clone(), self.wake.clone());
        let tick = (rule.ping_every.min(rule.write_stall) / 4).clamp(Duration::from_millis(5), Duration::from_millis(250));
        let _ = std::thread::Builder::new().name("craft-host-watchdog".into()).spawn(move || {
            let mut pings: Vec<Pending> = Vec::new();
            let mut missed = 0u32;
            let mut slot = Instant::now();
            loop {
                std::thread::sleep(tick);
                if core.closed.load(Ordering::SeqCst) {
                    return;
                }
                let now = Instant::now();
                let stalled = core.write_since.lock().ok().and_then(|s| *s).is_some_and(|t| now.duration_since(t) >= rule.write_stall);
                let open = core.waiting.lock().map(|w| w.len()).unwrap_or(0).saturating_sub(pings.len());
                if open == 0 && !active.load(Ordering::SeqCst) {
                    pings.clear();
                    missed = 0;
                    slot = now;
                } else {
                    if pings.iter().any(|p| p.try_take().is_some()) {
                        pings.clear();
                        missed = 0;
                    }
                    if now.duration_since(slot) >= rule.ping_every {
                        if !pings.is_empty() {
                            missed += 1;
                        }
                        if pings.len() <= rule.missed_limit as usize {
                            pings.push(core.request(core::PING, &serde_json::json!({})));
                        }
                        slot = now;
                    }
                }
                let now_health = if stalled {
                    Health::NotResponding(Reason::WriteStalled)
                } else if missed >= rule.missed_limit {
                    Health::NotResponding(Reason::MissedPings(missed))
                } else {
                    Health::Responsive
                };
                let changed =
                    health.lock().map(|mut h| (*h != now_health).then(|| std::mem::replace(&mut *h, now_health.clone()))).ok().flatten().is_some();
                if changed {
                    let _ = events.send(Incoming::Health(now_health));
                    wake.wake();
                }
            }
        });
    }

    /// From now on only methods of these capabilities (and `core`) are accepted from the add-in:
    /// the dispatch table is the negotiated set, so a method of any other capability is refused
    /// and logged as [`Incoming::Refused`].
    pub fn grant(&self, capabilities: impl IntoIterator<Item = String>) {
        if let Ok(mut g) = self.recv.granted.lock() {
            *g = Some(capabilities.into_iter().collect());
        }
    }

    pub fn set_waker(&self, waker: Waker) {
        if let Ok(mut w) = self.wake.0.lock() {
            *w = Some(waker);
        }
    }

    pub fn is_closed(&self) -> bool {
        self.core.closed.load(Ordering::SeqCst)
    }

    /// Applies the limits the add-in announced in its hello to what this side sends.
    pub fn set_peer_limits(&self, limits: Limits) {
        if let Ok(mut o) = self.core.out.outbox.lock() {
            o.set_peer_limits(limits);
        }
    }

    pub fn request(&self, method: &str, params: &impl Serialize) -> Pending {
        self.core.request(method, params)
    }

    pub fn call(&self, method: &str, params: &impl Serialize, timeout: Duration) -> Result<Value, Failure> {
        self.request(method, params).wait(timeout)
    }

    pub fn notify(&self, method: &str, params: &impl Serialize) -> Result<(), Failure> {
        self.send(&Envelope::notify(method, params))
    }

    pub fn cancel(&self, request: u64) {
        let _ = self.notify(core::CANCEL, &core::Cancel { request });
    }

    fn send(&self, env: &Envelope) -> Result<(), Failure> {
        self.core.send(env)
    }
}

impl Core {
    fn request(&self, method: &str, params: &impl Serialize) -> Pending {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        if self.closed.load(Ordering::SeqCst) {
            let _ = tx.send(Err(exited(None)));
            return Pending { id, rx, waiting: self.waiting.clone() };
        }
        if let Ok(mut w) = self.waiting.lock() {
            w.insert(id, tx.clone());
        }
        if let Err(f) = self.send(&Envelope::request(id, method, params)) {
            if let Ok(mut w) = self.waiting.lock() {
                w.remove(&id);
            }
            let _ = tx.send(Err(f));
        }
        Pending { id, rx, waiting: self.waiting.clone() }
    }

    fn send(&self, env: &Envelope) -> Result<(), Failure> {
        let (json, priority) = env.encode().map_err(|e| core::Code::Internal.failure("Could not encode a message.").with_detail(e.to_string()))?;
        let mut o = self.out.outbox.lock().map_err(|_| exited(Some("writer poisoned")))?;
        o.send_message(&json, priority)
            .map_err(|e| core::Code::LimitExceeded.failure("The message is larger than the add-in accepts.").with_detail(e.to_string()))?;
        self.out.ready.notify_one();
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.core.closed.store(true, Ordering::SeqCst);
        self.core.out.ready.notify_all();
    }
}

fn write_loop(mut output: impl Write, core: &Core) {
    let (out, closed) = (&core.out, &core.closed);
    loop {
        let frame = {
            let Ok(mut o) = out.outbox.lock() else { return };
            loop {
                if let Some(f) = o.next_frame() {
                    break f;
                }
                if closed.load(Ordering::SeqCst) {
                    return;
                }
                o = match out.ready.wait_timeout(o, Duration::from_millis(200)) {
                    Ok((o, _)) => o,
                    Err(_) => return,
                };
            }
        };
        if let Ok(mut s) = core.write_since.lock() {
            *s = Some(Instant::now());
        }
        let wrote = output.write_all(&frame).and_then(|()| output.flush());
        if let Ok(mut s) = core.write_since.lock() {
            *s = None;
        }
        if wrote.is_err() {
            return;
        }
    }
}

fn read_loop(
    input: impl Read,
    limits: Limits,
    recv: &Recv,
    out: &Out,
    waiting: &Mutex<HashMap<u64, Waiter>>,
    tx: &Sender<Incoming>,
    wake: &Wake,
) -> Option<String> {
    let mut reader = FrameReader::new(input, limits);
    let mut before_established = 0u32;
    loop {
        // Applied between events, so the frame after the one that completed the handshake is
        // already decoded under the new limits.
        if let Some(l) = recv.next.lock().ok().and_then(|mut n| n.take()) {
            reader.set_limits(l);
        }
        let bytes = match reader.next_event() {
            Ok(Some(Event::Message(bytes))) => bytes,
            Ok(Some(_)) => continue,
            Ok(None) => return None,
            Err(ReadError::Io(e)) => return Some(e.to_string()),
            Err(ReadError::Frame(e)) => {
                let seen = craft_channel::frame::as_text(reader.failed_at());
                let sent = if seen.is_empty() { String::new() } else { format!("; it sent \"{seen}\"") };
                return Some(format!("the add-in's stdout is not channel frames: {e}{sent}"));
            }
        };
        let env = match Envelope::decode(&bytes) {
            Ok(env) => env,
            Err(f) => return Some(format!("{}: {}", f.message(), String::from_utf8_lossy(bytes.get(..200).unwrap_or(&bytes)))),
        };
        if !recv.established.load(Ordering::SeqCst) && !matches!(env, Envelope::Response { .. }) {
            return Some("the add-in sent a request or notification before the handshake finished".into());
        }
        if !recv.established.load(Ordering::SeqCst) {
            // Before the peer has proved itself exactly one message is allowed: the answer to hello.
            before_established += 1;
            if before_established > 1 {
                return Some("the add-in sent more than one message before the handshake finished".into());
            }
        }
        match env {
            Envelope::Response { id, outcome } => {
                let waiter = waiting.lock().ok().and_then(|mut w| w.remove(&id));
                if let Some(w) = waiter {
                    let _ = w.send(match outcome {
                        Outcome::Result(v) => Ok(v),
                        Outcome::Error(f) => Err(f.without_host_only_remedy()),
                    });
                    wake.wake();
                }
            }
            Envelope::Request { id, method, .. } => {
                if method != core::PING && !recv.allows(&method) && tx.send(Incoming::Refused { method: method.clone() }).is_err() {
                    return None;
                }
                let reply = if method == core::PING {
                    Envelope::ok(id, &serde_json::json!({}))
                } else {
                    Envelope::err(id, core::Code::UnknownMethod.failure("The host does not serve this request.").with_detail(method))
                };
                if let (Ok((json, p)), Ok(mut o)) = (reply.encode(), out.outbox.lock()) {
                    let _ = o.send_message(&json, p);
                    out.ready.notify_one();
                }
            }
            Envelope::Notify { method, params } => {
                if !recv.allows(&method) {
                    if tx.send(Incoming::Refused { method }).is_err() {
                        return None;
                    }
                    continue;
                }
                if tx.send(Incoming::Notify { method, params }).is_err() {
                    return None;
                }
                wake.wake();
            }
        }
    }
}
