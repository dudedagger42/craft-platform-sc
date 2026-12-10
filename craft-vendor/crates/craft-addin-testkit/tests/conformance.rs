//! Conformance and supervisor tests against real child processes (the sample add-ins).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use craft_addin_host::craft_channel::commands;
use craft_addin_host::craft_channel::message::Class;
use craft_addin_host::craft_channel::message::core;
use craft_addin_host::craft_channel::{ui, workspace};
use craft_addin_host::{AddinProcess, Incoming, LaunchSpec, Supervisor, Transport};
use craft_addin_testkit::{fake_host, run};
use serde_json::json;

fn spec(exe: &str, args: &[&str]) -> LaunchSpec {
    LaunchSpec {
        executable: PathBuf::from(exe),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: None,
        transports: vec![Transport::Stdio1],
        scope: None,
        trust: None,
    }
}

fn echo() -> LaunchSpec {
    spec(env!("CARGO_BIN_EXE_craft-echo-addin"), &[])
}

fn on(mut spec: LaunchSpec, transport: Transport) -> LaunchSpec {
    spec.transports = vec![transport];
    spec
}

fn broken(mode: &str) -> LaunchSpec {
    spec(env!("CARGO_BIN_EXE_craft-broken-addin"), &[mode])
}

const T: Duration = Duration::from_secs(10);

#[test]
fn the_echo_addin_passes() {
    let report = run(&echo());
    assert!(report.passed(), "{report:#?}");
    let names: Vec<_> = report.checks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["handshake", "ping", "ui", "hostile params", "unknown method", "kill and restart"]);
}

#[test]
fn broken_addins_fail_with_a_named_reason() {
    let cases = [
        ("stdout-noise", "handshake", "it sent \"Starting broken add-in...\\n"),
        ("defect-on-params", "hostile params", "core.internal"),
        ("exit-on-command", "hostile params", "core.addin_exited"),
    ];
    for (mode, check, reason) in cases {
        let report = run(&broken(mode));
        let failure = report.failure(check).unwrap_or_else(|| panic!("{mode}: {report:#?}"));
        assert!(failure.contains(reason), "{mode}: {failure}");
    }
    assert!(run(&broken("plain")).passed());
}

#[test]
fn a_missing_executable_is_a_refusal_naming_it() {
    let err = AddinProcess::launch(&spec("no-such-addin.exe", &[]), &fake_host(), T).err().unwrap();
    assert_eq!((err.class(), err.code().as_str()), (Class::Refusal, "core.addin_exited"));
}

#[test]
fn kill_mid_request_is_a_refusal_with_restart_and_the_supervisor_restarts() {
    let mut sup = Supervisor::new(echo(), fake_host());
    let pending = sup.process().unwrap().request(commands::RUN, &json!({"name": "slow", "params": {"ms": 5000}}));
    std::thread::sleep(Duration::from_millis(200));
    sup.kill();
    let f = pending.wait(T).unwrap_err();
    assert_eq!((f.class(), f.code().as_str()), (Class::Refusal, "core.addin_exited"));
    assert!(matches!(f, craft_addin_host::craft_channel::Failure::Refusal { remedy: craft_addin_host::craft_channel::Remedy::RestartAddin, .. }));
    let first = sup.generation;
    sup.process().unwrap().call(core::PING, &json!({}), T).unwrap();
    assert_eq!(sup.generation, first + 1);
    sup.stop(Duration::from_secs(2));
}

#[test]
fn cancel_progress_and_snapshots() {
    let p = AddinProcess::launch(&echo(), &fake_host(), T).unwrap();
    let pending = p.request(commands::RUN, &json!({"name": "slow", "params": {"ms": 4000}}));
    let mut progress = 0;
    let mut snapshots = 0;
    while progress < 2 {
        match p.incoming.recv_timeout(T).unwrap() {
            Incoming::Notify { method, .. } if method == core::PROGRESS => progress += 1,
            Incoming::Notify { method, params } if method == ui::SNAPSHOT => {
                snapshots += 1;
                assert_eq!(params["module"], "echo.panel");
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(snapshots >= 1);
    let started = Instant::now();
    p.conn.cancel(pending.id);
    let f = pending.wait(T).unwrap_err();
    assert_eq!((f.class(), f.code().as_str()), (Class::Stopped, "core.cancelled"));
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    p.shutdown(Duration::from_secs(2));
}

#[test]
fn a_second_addin_answers_while_the_first_is_busy() {
    let busy = AddinProcess::launch(&broken("busy"), &fake_host(), T).unwrap();
    let echo = AddinProcess::launch(&echo(), &fake_host(), T).unwrap();
    let work = busy.request(commands::RUN, &json!({"name": "work"}));
    std::thread::sleep(Duration::from_millis(50));
    for _ in 0..10 {
        let t = Instant::now();
        echo.call(core::PING, &json!({}), T).unwrap();
        assert!(t.elapsed() < Duration::from_millis(50), "{:?}", t.elapsed());
    }
    assert!(work.try_take().is_none(), "the busy add-in should still be working");
    work.wait(T).unwrap();
    busy.shutdown(Duration::from_secs(2));
    echo.shutdown(Duration::from_secs(2));
}

#[test]
fn the_cam_demo_passes_and_lists_its_workspace() {
    let cam = spec(env!("CARGO_BIN_EXE_craft-cam-demo"), &[]);
    let report = run(&cam);
    assert!(report.passed(), "{report:#?}");
    let report = run(&on(cam.clone(), Transport::Local1));
    assert!(report.passed(), "local-1: {report:#?}");
    let p = AddinProcess::launch(&cam, &fake_host(), T).unwrap();
    let list: workspace::Workspaces = serde_json::from_value(p.call(workspace::LIST, &json!({}), T).unwrap()).unwrap();
    let tabs: Vec<_> = list.workspaces[0].ribbon.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(tabs, ["Setup", "2D", "3D", "Actions"]);
    // A ribbon command redraws both docked panels.
    p.call(commands::RUN, &json!({"name": "pocket"}), T).unwrap();
    let mut modules = Vec::new();
    while let Ok(Incoming::Notify { method, params }) = p.incoming.recv_timeout(Duration::from_millis(500)) {
        if method == ui::SNAPSHOT {
            modules.push(params["module"].as_str().unwrap_or_default().to_owned());
        }
    }
    assert_eq!(modules, ["cam-demo.tree", "cam-demo.properties"]);
    p.shutdown(Duration::from_secs(2));
}

#[test]
fn the_waker_runs_for_responses_and_notifications() {
    let p = AddinProcess::launch(&echo(), &fake_host(), T).unwrap();
    let woken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = woken.clone();
    p.conn.set_waker(std::sync::Arc::new(move || {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    p.call(core::PING, &json!({}), T).unwrap();
    assert!(woken.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    p.call(commands::RUN, &json!({"name": "slow", "params": {"ms": 100}}), T).unwrap();
    assert!(woken.load(std::sync::atomic::Ordering::SeqCst) >= 3, "progress notifications wake too");
    p.shutdown(Duration::from_secs(2));
}

#[test]
fn stray_prints_during_a_command_do_not_break_the_channel() {
    for transport in [Transport::Stdio1, Transport::Local1] {
        stray_prints(transport);
    }
}

fn stray_prints(transport: Transport) {
    let p = AddinProcess::launch(&on(broken("print-mid-command"), transport), &fake_host(), T).unwrap();
    for _ in 0..3 {
        p.call(commands::RUN, &json!({"name": "work"}), T).unwrap();
    }
    p.call(core::PING, &json!({}), T).unwrap();
    let deadline = Instant::now() + T;
    while !["stray stdout text", "native fd 1 text"].iter().all(|t| p.stderr_tail(50).iter().any(|l| l.contains(t))) {
        assert!(Instant::now() < deadline, "the stdout text should reach the log: {:?}", p.stderr_tail(50));
        std::thread::sleep(Duration::from_millis(20));
    }
    p.shutdown(Duration::from_secs(2));
}

#[test]
fn the_echo_addin_runs_end_to_end_on_both_transports() {
    for transport in [Transport::Stdio1, Transport::Local1] {
        let spec = on(echo(), transport);
        let report = run(&spec);
        assert!(report.passed(), "{transport:?}: {report:#?}");
        let p = AddinProcess::launch(&spec, &fake_host(), T).unwrap();
        // The add-in's hello carried the proof exactly on local-1.
        assert_eq!(p.hello.auth.is_some(), transport == Transport::Local1, "{transport:?}");
        assert_eq!(p.negotiated.minor("core", 1), Some(1));
        let r = p.call(commands::RUN, &json!({"name": "slow", "params": {"ms": 50}}), T).unwrap();
        assert!(r.is_object(), "{r}");
        p.shutdown(Duration::from_secs(2));
    }
}

#[test]
fn a_local_1_addin_that_dies_or_never_connects_fails_fast_with_its_output() {
    let started = Instant::now();
    let f = AddinProcess::launch(&on(broken("die-at-start"), Transport::Local1), &fake_host(), T).err().unwrap();
    assert_eq!(f.code().as_str(), "core.addin_exited", "{f:?}");
    assert!(format!("{f:?}").contains("dying at start"), "the child's stderr is in the failure: {f:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    // One that never connects hits the launch deadline.
    let started = Instant::now();
    let f = AddinProcess::launch(&on(broken("silent"), Transport::Local1), &fake_host(), Duration::from_millis(700)).err().unwrap();
    assert_eq!(f.code().as_str(), "core.timeout", "{f:?}");
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
}

#[test]
fn an_unauthenticated_peer_is_dropped_within_the_deadline() {
    let cases = [
        ("big-first-message", "over the 65536-byte limit"),
        ("early-buffer", "over the 0-byte limit"),
        ("early-request", "before the handshake finished"),
    ];
    // The same Connection code runs on both transports; both are exercised.
    for transport in [Transport::Stdio1, Transport::Local1] {
        for (mode, reason) in cases {
            let started = Instant::now();
            let f = AddinProcess::launch(&on(broken(mode), transport), &fake_host(), T).err().unwrap_or_else(|| panic!("{mode} launched"));
            assert_eq!(f.code().as_str(), "core.addin_exited", "{transport:?} {mode}: {f:?}");
            assert!(format!("{f:?}").contains(reason), "{transport:?} {mode}: {f:?}");
            assert!(started.elapsed() < Duration::from_secs(3), "{transport:?} {mode}: {:?}", started.elapsed());
        }
        // Nothing at all: the launch deadline ends it.
        let started = Instant::now();
        let f = AddinProcess::launch(&on(broken("silent"), transport), &fake_host(), Duration::from_millis(500)).err().unwrap();
        assert_eq!(f.code().as_str(), "core.timeout", "{transport:?}: {f:?}");
        assert!(started.elapsed() < Duration::from_secs(3), "{transport:?}: {:?}", started.elapsed());
    }
}

#[test]
fn a_second_message_before_the_handshake_finishes_drops_the_peer() {
    use craft_addin_host::craft_channel::frame::encode_message;
    use std::io::Write;
    let (listener, endpoint) = craft_transport::Listener::create().unwrap();
    let peer = std::thread::spawn(move || craft_transport::connect(&endpoint).unwrap());
    let (r, w, _) = listener.accept(Instant::now() + Duration::from_secs(5)).unwrap();
    let (_pr, mut pw) = peer.join().unwrap();
    let (_conn, rx) = craft_addin_host::Connection::start_handshaking(r, w);
    let mut frames = Vec::new();
    for id in [1, 2] {
        encode_message(&serde_json::to_vec(&craft_addin_host::craft_channel::Envelope::ok(id, &json!({}))).unwrap(), &mut frames);
    }
    pw.write_all(&frames).unwrap();
    let reason = loop {
        if let Incoming::Closed { reason } = rx.recv_timeout(Duration::from_secs(3)).expect("the peer was not dropped") {
            break reason;
        }
    };
    assert!(format!("{reason:?}").contains("more than one message before the handshake finished"), "{reason:?}");
}

/// A test process playing the host of one `local-1` launch of the echo add-in.
struct LocalLaunch {
    child: std::process::Child,
    conn: craft_addin_host::Connection,
    _incoming: std::sync::mpsc::Receiver<Incoming>,
}

fn token() -> Vec<u8> {
    let mut t = vec![0u8; 32];
    getrandom::fill(&mut t).unwrap();
    t
}

/// Starts the echo add-in the way a host does: endpoint first, bootstrap line on stdin, accept.
/// `line` replaces the bootstrap line when set (a hostile host).
fn start_local(token: &[u8], line: Option<&str>) -> Option<LocalLaunch> {
    start_local_with(env!("CARGO_BIN_EXE_craft-echo-addin"), &[], token, line)
}

fn start_local_with(exe: &str, args: &[&str], token: &[u8], line: Option<&str>) -> Option<LocalLaunch> {
    use std::io::Write;
    use std::process::Stdio;
    let (listener, endpoint) = craft_transport::Listener::create().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(args)
        .env("CRAFT_CHANNEL", "1")
        .env("CRAFT_BUSY_MS", "60000")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let boot = craft_addin_host::craft_channel::auth::Bootstrap::local_1(&endpoint, token, std::process::id()).to_line();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(line.map_or(&boot[..], str::as_bytes)).unwrap();
    drop(stdin);
    match listener.accept(Instant::now() + Duration::from_secs(2)) {
        Ok((r, w, _)) => {
            let (conn, incoming) = craft_addin_host::Connection::start(r, w, craft_addin_host::craft_channel::Limits::default());
            Some(LocalLaunch { child, conn, _incoming: incoming })
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

fn hello_with(nonce: Option<&[u8]>) -> craft_addin_host::craft_channel::message::core::HostHello {
    use craft_addin_host::craft_channel::auth;
    use craft_addin_host::craft_channel::message::core::{HostAuth, HostHello, Platform, Product};
    HostHello {
        framing: 1,
        host: Product { id: "impostor".into(), name: "Impostor".into(), version: "0".into() },
        platform: Platform { os: "x".into(), arch: "y".into() },
        offers: craft_addin::sdk_capabilities(),
        limits: craft_addin_host::craft_channel::Limits::default(),
        auth: nonce.map(|n| HostAuth { scheme: auth::SCHEME.into(), nonce: auth::to_hex(n) }),
    }
}

fn exits_within(child: &mut std::process::Child, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn serve_without_craft_channel_falls_back_to_stdio() {
    let p = AddinProcess::launch(&echo(), &fake_host(), T).unwrap();
    p.call(core::PING, &json!({}), T).unwrap();
    p.shutdown(Duration::from_secs(2));
}

#[test]
fn a_host_that_knows_the_token_is_served_over_local_1() {
    use craft_addin_host::craft_channel::auth::{self, Role};
    use craft_addin_host::craft_channel::message::core::{AddinHello, Ready, ReadyAuth};
    let token = token();
    let mut l = start_local(&token, None).expect("the add-in connects");
    let nh = [5u8; 32];
    let hello: AddinHello = serde_json::from_value(l.conn.call(core::HELLO, &hello_with(Some(&nh)), T).unwrap()).unwrap();
    let a = hello.auth.expect("the add-in answers the challenge");
    let na = auth::from_hex(&a.nonce).unwrap();
    assert!(auth::verify(&token, Role::Addin, &nh, &na, &a.proof));
    let proof = auth::proof(&token, Role::Host, &na, &nh).unwrap();
    let ready = Ready { capabilities: vec![], absent: vec![], auth: Some(ReadyAuth { proof }) };
    l.conn.call(core::READY, &ready, T).unwrap();
    l.conn.call(core::PING, &json!({}), T).unwrap();
    let _ = l.conn.call(core::SHUTDOWN, &json!({}), T);
    assert!(exits_within(&mut l.child, Duration::from_secs(3)));
}

#[test]
fn an_impostor_server_without_the_token_gets_nothing_served() {
    use craft_addin_host::craft_channel::auth::{self, Role};
    use craft_addin_host::craft_channel::message::core::{AddinHello, Ready, ReadyAuth};
    let real = token();
    let wrong = token();
    // Wrong proof in core.ready: the add-in refuses and exits; a later request is never answered.
    let mut l = start_local(&real, None).expect("connects");
    let nh = [5u8; 32];
    let hello: AddinHello = serde_json::from_value(l.conn.call(core::HELLO, &hello_with(Some(&nh)), T).unwrap()).unwrap();
    let na = auth::from_hex(&hello.auth.unwrap().nonce).unwrap();
    let proof = auth::proof(&wrong, Role::Host, &na, &nh).unwrap();
    let ready = Ready { capabilities: vec![], absent: vec![], auth: Some(ReadyAuth { proof }) };
    let f = l.conn.call(core::READY, &ready, T).unwrap_err();
    assert_eq!(f.code().as_str(), "core.auth_failed");
    assert!(l.conn.call(commands::LIST, &json!({}), Duration::from_secs(1)).is_err());
    assert!(exits_within(&mut l.child, Duration::from_secs(3)), "the add-in should exit");
    // No proof at all in core.ready.
    let mut l = start_local(&real, None).expect("connects");
    l.conn.call(core::HELLO, &hello_with(Some(&nh)), T).unwrap();
    let f = l.conn.call(core::READY, &Ready { capabilities: vec![], absent: vec![], auth: None }, T).unwrap_err();
    assert_eq!(f.code().as_str(), "core.auth_failed");
    assert!(exits_within(&mut l.child, Duration::from_secs(3)));
    // A hello with no challenge: the add-in does not answer with a proof and exits.
    let mut l = start_local(&real, None).expect("connects");
    let f = l.conn.call(core::HELLO, &hello_with(None), T).unwrap_err();
    assert_eq!(f.code().as_str(), "core.auth_failed");
    assert!(exits_within(&mut l.child, Duration::from_secs(3)));
}

#[test]
fn a_bad_bootstrap_makes_the_addin_exit_without_connecting() {
    for line in ["Loading mesh...\n", "{}\n", "", &format!("{}\n", "x".repeat(10_000))] {
        let launched = start_local(&token(), Some(line));
        assert!(launched.is_none(), "{line:.20}: nothing should have connected");
    }
}

fn marker_path(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("craft-marker-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn an_impostor_client_that_connects_first_is_rejected_and_hears_nothing() {
    use std::io::Read;
    use std::sync::{Arc, Mutex};
    let slot: Arc<Mutex<Option<(craft_transport::Reader, craft_transport::Writer)>>> = Arc::default();
    let mut host = fake_host();
    let put = slot.clone();
    // The test process connects the moment the endpoint exists, before the child has started.
    host.observe_endpoint = Some(Arc::new(move |endpoint| {
        *put.lock().unwrap() = craft_transport::connect(endpoint).ok();
    }));
    let f = AddinProcess::launch(&on(echo(), Transport::Local1), &host, T).err().expect("the launch must fail");
    assert_eq!((f.class(), f.code().as_str()), (Class::Refusal, "core.auth_failed"), "{f:?}");
    let (mut reader, _writer) = slot.lock().unwrap().take().expect("the impostor connected");
    // Nothing was ever sent to it: the host closed the channel without a single byte.
    let mut got = Vec::new();
    reader.read_to_end(&mut got).unwrap();
    assert!(got.is_empty(), "the impostor received {} bytes", got.len());
    // The real child found no endpoint and is gone: nothing is left serving.
    assert!(AddinProcess::launch(&on(echo(), Transport::Local1), &fake_host(), T).is_ok(), "a clean launch afterwards works");
}

#[test]
fn a_client_with_the_right_pid_but_no_valid_token_is_core_auth_failed_and_gets_no_ready() {
    for mode in ["no-token", "wrong-token"] {
        let marker = marker_path(mode);
        let spec = on(spec(env!("CARGO_BIN_EXE_craft-broken-addin"), &[mode, &marker.display().to_string()]), Transport::Local1);
        let f = AddinProcess::launch(&spec, &fake_host(), T).err().unwrap_or_else(|| panic!("{mode} launched"));
        assert_eq!((f.class(), f.code().as_str()), (Class::Refusal, "core.auth_failed"), "{mode}: {f:?}");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!marker.exists(), "{mode}: the host sent core.ready to a peer without the token");
    }
}

/// Whether a process with this pid is still running, asked of the OS tools (this crate has no unsafe).
fn pid_alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        std::process::Command::new("kill").args(["-0", &pid.to_string()]).stderr(std::process::Stdio::null()).status().unwrap().success()
    }
}

/// `ps` for a process that should be gone, for the failure message (Unix only).
fn describe_pid(pid: u32) -> String {
    if cfg!(windows) {
        return String::new();
    }
    let out = std::process::Command::new("ps").args(["-o", "pid,ppid,stat,command", "-p", &pid.to_string()]).output();
    let ps = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let lsof = std::process::Command::new("lsof").args(["-p", &pid.to_string()]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    format!("{ps}\n{lsof}")
}

#[test]
fn when_the_host_dies_the_addin_is_gone_within_three_seconds() {
    use std::io::{BufRead, BufReader};
    for transport in ["stdio-1", "local-1"] {
        let mut probe = std::process::Command::new(env!("CARGO_BIN_EXE_craft-host-probe"))
            .args([transport, env!("CARGO_BIN_EXE_craft-broken-addin"), "busy"])
            .env("CRAFT_BUSY_MS", "120000")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(probe.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let pid: u32 = line.trim().strip_prefix("pid ").and_then(|p| p.parse().ok()).unwrap_or_else(|| panic!("{transport}: probe said {line:?}"));
        assert!(pid_alive(pid), "{transport}: the add-in should be running a long command");
        probe.kill().unwrap();
        let _ = probe.wait();
        let end = Instant::now() + Duration::from_secs(3);
        while pid_alive(pid) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!pid_alive(pid), "{transport}: the add-in outlived its host; ps: {}", describe_pid(pid));
    }
}

#[test]
fn a_closed_channel_ends_the_addin_after_two_seconds_even_when_its_work_ignores_cancel() {
    use craft_addin_host::craft_channel::auth::{self, Role};
    use craft_addin_host::craft_channel::message::core::{AddinHello, Ready, ReadyAuth};
    let token = token();
    let mut l = start_local_with(env!("CARGO_BIN_EXE_craft-broken-addin"), &["busy"], &token, None).expect("connects");
    let nh = [5u8; 32];
    let hello: AddinHello = serde_json::from_value(l.conn.call(core::HELLO, &hello_with(Some(&nh)), T).unwrap()).unwrap();
    let na = auth::from_hex(&hello.auth.unwrap().nonce).unwrap();
    let proof = auth::proof(&token, Role::Host, &na, &nh).unwrap();
    l.conn.call(core::READY, &Ready { capabilities: vec![], absent: vec![], auth: Some(ReadyAuth { proof }) }, T).unwrap();
    // A command that sleeps for a minute and never looks at cancel.
    let _work = l.conn.request(commands::RUN, &json!({"name": "work"}));
    std::thread::sleep(Duration::from_millis(300));
    assert!(l.child.try_wait().unwrap().is_none());
    let closed = Instant::now();
    drop(l.conn);
    assert!(exits_within(&mut l.child, Duration::from_secs(4)), "the add-in must leave on its own");
    assert!(closed.elapsed() >= Duration::from_millis(1500), "it waited out the grace period: {:?}", closed.elapsed());
}

fn connected_pair() -> (craft_addin_host::Connection, std::sync::mpsc::Receiver<Incoming>, craft_transport::Reader, craft_transport::Writer) {
    let (listener, endpoint) = craft_transport::Listener::create().unwrap();
    let peer = std::thread::spawn(move || craft_transport::connect(&endpoint).unwrap());
    let (r, w, _) = listener.accept(Instant::now() + Duration::from_secs(5)).unwrap();
    let (pr, pw) = peer.join().unwrap();
    let (conn, rx) = craft_addin_host::Connection::start(r, w, craft_addin_host::craft_channel::Limits::default());
    (conn, rx, pr, pw)
}

fn quick_watchdog(stall_ms: u64) -> craft_addin_host::Watchdog {
    craft_addin_host::Watchdog { ping_every: Duration::from_millis(200), missed_limit: 3, write_stall: Duration::from_millis(stall_ms) }
}

fn next_health(rx: &std::sync::mpsc::Receiver<Incoming>, within: Duration) -> Option<craft_addin_host::Health> {
    let end = Instant::now() + within;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(Incoming::Health(h)) = rx.recv_timeout(left) {
            return Some(h);
        }
    }
    None
}

#[test]
fn a_busy_but_reading_addin_is_not_reported_as_hung() {
    let mut host = fake_host();
    host.watchdog = quick_watchdog(10_000);
    let p = AddinProcess::launch(&broken("busy"), &host, T).unwrap();
    let work = p.request(commands::RUN, &json!({"name": "work", "params": {"ms": 1500}}));
    // 1.5 s of one long command is several ping periods; the SDK's reader answers them all.
    assert_eq!(next_health(&p.incoming, Duration::from_millis(1200)), None);
    assert_eq!(p.conn.health(), craft_addin_host::Health::Responsive);
    work.wait(T).unwrap();
    p.shutdown(Duration::from_secs(2));
}

#[test]
fn a_peer_that_stops_answering_pings_is_not_responding_and_recovers_when_it_answers() {
    use craft_addin_host::craft_channel::frame::{Event, encode_message};
    use craft_addin_host::craft_channel::stream::FrameReader;
    use craft_addin_host::craft_channel::{Envelope, Limits};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (conn, rx, pr, mut pw) = connected_pair();
    conn.watch(quick_watchdog(10_000));
    let answer = std::sync::Arc::new(AtomicBool::new(false));
    let on = answer.clone();
    std::thread::spawn(move || {
        let mut reader = FrameReader::new(pr, Limits::default());
        while let Ok(Some(event)) = reader.next_event() {
            if let Event::Message(bytes) = event
                && let Ok(Envelope::Request { id, method, .. }) = Envelope::decode(&bytes)
                && method == core::PING
                && on.load(Ordering::SeqCst)
            {
                let mut frame = Vec::new();
                encode_message(&serde_json::to_vec(&Envelope::ok(id, &json!({}))).unwrap(), &mut frame);
                let _ = pw.write_all(&frame);
            }
        }
    });
    let _open = conn.request("x.long", &json!({}));
    let started = Instant::now();
    let h = next_health(&rx, Duration::from_secs(10)).expect("not responding was never reported");
    assert_eq!(h, craft_addin_host::Health::NotResponding(craft_addin_host::Reason::MissedPings(3)));
    assert!(started.elapsed() < Duration::from_secs(6), "{:?}", started.elapsed());
    answer.store(true, Ordering::SeqCst);
    // More missed pings may already be queued behind the first report; recovery is the one that counts.
    let end = Instant::now() + Duration::from_secs(10);
    let recovered = loop {
        match next_health(&rx, end.saturating_duration_since(Instant::now())) {
            Some(craft_addin_host::Health::Responsive) => break true,
            Some(_) => continue,
            None => break false,
        }
    };
    assert!(recovered, "it never reported responsive again");
}

#[test]
fn after_a_hang_and_recovery_an_add_in_with_nothing_open_is_not_pinged_or_reported() {
    use craft_addin_host::craft_channel::frame::{Event, encode_message};
    use craft_addin_host::craft_channel::stream::FrameReader;
    use craft_addin_host::craft_channel::{Envelope, Limits};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let (conn, rx, pr, mut pw) = connected_pair();
    conn.watch(quick_watchdog(10_000));
    let answer = std::sync::Arc::new(AtomicBool::new(false));
    let pings = std::sync::Arc::new(AtomicUsize::new(0));
    let (on, count) = (answer.clone(), pings.clone());
    std::thread::spawn(move || {
        let mut reader = FrameReader::new(pr, Limits::default());
        while let Ok(Some(event)) = reader.next_event() {
            if let Event::Message(bytes) = event
                && let Ok(Envelope::Request { id, method, .. }) = Envelope::decode(&bytes)
                && method == core::PING
            {
                count.fetch_add(1, Ordering::SeqCst);
                if on.load(Ordering::SeqCst) {
                    let mut frame = Vec::new();
                    encode_message(&serde_json::to_vec(&Envelope::ok(id, &json!({}))).unwrap(), &mut frame);
                    let _ = pw.write_all(&frame);
                }
            }
        }
    });
    // A request that times out on the host's side: nobody waits for it any more.
    let open = conn.request("x.long", &json!({}));
    assert_eq!(open.wait(Duration::from_millis(50)).unwrap_err().code().as_str(), "core.timeout");
    let h = next_health(&rx, Duration::from_secs(10)).expect("not responding was never reported");
    assert!(matches!(h, craft_addin_host::Health::NotResponding(_)));
    drop(open);
    answer.store(true, Ordering::SeqCst);
    assert_eq!(next_health(&rx, Duration::from_secs(10)), Some(craft_addin_host::Health::Responsive));
    // Nothing is open and no workspace is shown: the pinging stops and nothing more is reported.
    std::thread::sleep(Duration::from_millis(500));
    let settled = pings.load(Ordering::SeqCst);
    assert_eq!(next_health(&rx, Duration::from_millis(1200)), None);
    assert_eq!(pings.load(Ordering::SeqCst), settled, "the add-in is still being pinged with nothing open");
}

#[test]
fn a_peer_that_stops_reading_stalls_the_write_and_killing_it_frees_the_waiters() {
    let (conn, rx, pr, pw) = connected_pair();
    conn.watch(craft_addin_host::Watchdog { ping_every: Duration::from_secs(30), missed_limit: 3, write_stall: Duration::from_millis(400) });
    // The peer holds both ends and never reads. A message far larger than a pipe buffer blocks
    // the writer thread inside one write.
    let blob = "x".repeat(12 << 20);
    let stuck = conn.request("x.blob", &json!({ "blob": blob }));
    let started = Instant::now();
    let h = next_health(&rx, Duration::from_secs(5)).expect("the stall was never reported");
    assert_eq!(h, craft_addin_host::Health::NotResponding(craft_addin_host::Reason::WriteStalled));
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    // An urgent cancel cannot pass the stuck write; ending the process is what works.
    drop((pr, pw));
    let f = stuck.wait(T).unwrap_err();
    assert_eq!(f.code().as_str(), "core.addin_exited", "{f:?}");
}

fn req(name: &str, major: u32, minor: u32) -> craft_addin_host::craft_channel::message::core::Requirement {
    craft_addin_host::craft_channel::message::core::Requirement { name: name.into(), major, minor, min_minor: 0 }
}

#[test]
fn a_hello_asking_for_more_than_the_manifest_declares_is_refused_before_ready() {
    let mut full = echo();
    full.scope = Some(craft_addin_host::Scope { requires: vec![req("core", 1, 0), req("ui", 0, 9), req("addin-commands", 0, 9)], optional: vec![] });
    let p = AddinProcess::launch(&full, &fake_host(), T).unwrap();
    p.shutdown(Duration::from_secs(2));
    for (name, requires) in [
        ("lacks ui", vec![req("core", 1, 0), req("addin-commands", 0, 9)]),
        ("lower minor", vec![req("ui", 0, 0), req("addin-commands", 0, 9)]),
        ("other major", vec![req("ui", 1, 9), req("addin-commands", 0, 9)]),
    ] {
        let mut narrow = echo();
        narrow.scope = Some(craft_addin_host::Scope { requires, optional: vec![] });
        let f = AddinProcess::launch(&narrow, &fake_host(), T).err().unwrap_or_else(|| panic!("{name}: launched"));
        assert_eq!(f.code().as_str(), "core.protocol", "{name}: {f:?}");
    }
}

#[test]
fn methods_of_ungranted_capabilities_are_refused_logged_and_the_connection_is_kept() {
    use craft_addin_host::craft_channel::frame::{Event, encode_message};
    use craft_addin_host::craft_channel::stream::FrameReader;
    use craft_addin_host::craft_channel::{Envelope, Limits};
    use std::io::Write;
    let (conn, rx, pr, mut pw) = connected_pair();
    conn.grant(["ui".to_owned()]);
    let send = |pw: &mut craft_transport::Writer, env: Envelope| {
        let mut frame = Vec::new();
        encode_message(&serde_json::to_vec(&env).unwrap(), &mut frame);
        pw.write_all(&frame).unwrap();
    };
    send(&mut pw, Envelope::notify("mesh.surprise", &json!({"big": 1})));
    send(&mut pw, Envelope::request(7, "design.edit", &json!({})));
    send(&mut pw, Envelope::request(8, "ui.nothing_here", &json!({})));
    send(&mut pw, Envelope::notify(ui::SNAPSHOT, &json!({"module": "m"})));
    send(&mut pw, Envelope::request(9, core::PING, &json!({})));
    let mut replies = std::collections::HashMap::new();
    let mut reader = FrameReader::new(pr, Limits::default());
    while replies.len() < 3 {
        let Some(Event::Message(bytes)) = reader.next_event().unwrap() else { continue };
        if let Envelope::Response { id, outcome } = Envelope::decode(&bytes).unwrap() {
            replies.insert(id, outcome);
        }
    }
    use craft_addin_host::craft_channel::message::Outcome;
    for id in [7, 8] {
        let Some(Outcome::Error(f)) = replies.remove(&id) else { panic!("request {id} was not refused") };
        assert_eq!(f.code().as_str(), "core.unknown_method");
    }
    assert!(matches!(replies.remove(&9), Some(Outcome::Result(_))), "the connection still answers pings");
    let seen: Vec<_> = std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(300)).ok()).collect();
    let refused: Vec<_> = seen.iter().filter_map(|i| if let Incoming::Refused { method } = i { Some(method.as_str()) } else { None }).collect();
    assert_eq!(refused, ["mesh.surprise", "design.edit"]);
    assert!(seen.iter().any(|i| matches!(i, Incoming::Notify { method, .. } if method == ui::SNAPSHOT)), "granted notifications still pass");
    assert!(!conn.is_closed());
}

#[test]
fn a_100_mb_buffer_from_an_addin_with_no_buffer_capability_is_refused() {
    use craft_addin_host::craft_channel::frame::{encode_buffer_begin, encode_buffer_chunk};
    use craft_addin_host::craft_channel::grant::receive_limits;
    use craft_addin_host::craft_channel::message::core::CapabilityVersion;
    use std::io::Write;
    let caps =
        |names: &[&str]| -> Vec<CapabilityVersion> { names.iter().map(|n| CapabilityVersion { name: (*n).into(), major: 0, minor: 1 }).collect() };
    for (names, refused) in [(&["core", "ui", "addin-commands"][..], true), (&["core", "ui", "values"][..], false)] {
        let (r, w, mut pr_unused, mut pw) = {
            let (listener, endpoint) = craft_transport::Listener::create().unwrap();
            let peer = std::thread::spawn(move || craft_transport::connect(&endpoint).unwrap());
            let (r, w, _) = listener.accept(Instant::now() + Duration::from_secs(5)).unwrap();
            let (pr, pw) = peer.join().unwrap();
            (r, w, pr, pw)
        };
        let _ = &mut pr_unused;
        let (conn, rx) = craft_addin_host::Connection::start_handshaking(r, w);
        conn.establish(receive_limits(&caps(names), craft_addin_host::craft_channel::Limits::default()));
        // The established limits apply from the frame after the next response, so answer one.
        let mut frame = Vec::new();
        craft_addin_host::craft_channel::frame::encode_message(br#"{"kind":"response","id":99,"result":{}}"#, &mut frame);
        encode_buffer_begin(1, 100_000_000, &mut frame);
        encode_buffer_chunk(1, &vec![0u8; 1 << 20], &mut frame);
        // A refused peer sees the pipe end under it; that is the point.
        let _ = pw.write_all(&frame);
        let closed = std::iter::from_fn(|| rx.recv_timeout(Duration::from_millis(600)).ok()).find_map(|i| match i {
            Incoming::Closed { reason } => Some(reason),
            _ => None,
        });
        if refused {
            let reason = closed.expect("the channel should close").expect("with a reason");
            assert!(reason.contains("100000000") && reason.contains("0-byte limit"), "{reason}");
        } else {
            assert!(closed.is_none(), "{names:?}: a granted buffer capability may send 100 MB");
        }
    }
}

/// A folder shaped like an installed add-in: a copy of the echo add-in and a manifest with `files`.
fn installed_echo(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("craft-trust-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("echo");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_craft-echo-addin"), dir.join("bin/echo.exe")).unwrap();
    std::fs::write(dir.join("extra.dat"), b"data").unwrap();
    write_manifest(&dir, "bin/echo.exe");
    (root, dir)
}

fn write_manifest(dir: &std::path::Path, executable: &str) {
    let here = craft_addin_host::HostInfo::platform_here();
    let mut m = json!({
        "id": "echo", "name": "Echo", "version": "1.0.0",
        "platforms": [{"os": here.os, "arch": here.arch, "executable": executable}],
        "requires": [{"name": "ui", "major": 0, "minor": 1}, {"name": "addin-commands", "major": 0, "minor": 1}],
    });
    let _ = std::fs::remove_file(dir.join("addin.json"));
    let files = craft_addin_host::trust::manifest_files(dir).unwrap();
    m["files"] = files.iter().map(|f| json!({"path": f.path, "sha256": f.sha256})).collect();
    std::fs::write(dir.join("addin.json"), serde_json::to_vec(&m).unwrap()).unwrap();
}

fn discovered_spec(dir: &std::path::Path) -> LaunchSpec {
    let found = craft_addin_host::discover(&[dir.to_path_buf()], &craft_addin_host::HostInfo::platform_here(), &fake_host().offers);
    match found.into_iter().next().unwrap().status {
        craft_addin_host::Status::Available(spec) => spec,
        craft_addin_host::Status::Blocked(f) => panic!("blocked: {f:?}"),
    }
}

#[test]
fn a_tampered_addin_folder_is_blocked_before_anything_starts_and_a_clean_one_runs() {
    use craft_addin_host::{PinStore, TrustPolicy};
    use std::sync::{Arc, Mutex};
    let (root, dir) = installed_echo("tamper");
    let pins = Arc::new(Mutex::new(PinStore::default()));
    let mut host = fake_host();
    host.trust = TrustPolicy::enforcing(pins.clone(), Some(root.clone()));
    let spec = discovered_spec(&dir);
    // Not installed: nothing starts without a pin, however clean the folder is.
    let f = AddinProcess::launch(&spec, &host, T).err().unwrap();
    assert_eq!((f.class(), f.code().as_str()), (Class::Block, "core.addin_untrusted"), "{f:?}");
    // Developer add-ins on: runs unsigned, and hands back the pin to store.
    host.trust.developer_addins = true;
    let p = AddinProcess::launch(&spec, &host, T).unwrap();
    let verified = p.verified.clone().unwrap();
    assert!(verified.first_use);
    p.shutdown(Duration::from_secs(2));
    pins.lock().unwrap().set("echo", verified.pin);
    let p = AddinProcess::launch(&spec, &host, T).unwrap();
    assert!(!p.verified.clone().unwrap().first_use);
    p.shutdown(Duration::from_secs(2));
    // A flipped byte in the program, a swapped manifest, `executable` pointed elsewhere.
    let exe = dir.join("bin/echo.exe");
    let original = std::fs::read(&exe).unwrap();
    let mut flipped = original.clone();
    flipped[original.len() / 2] ^= 1;
    std::fs::write(&exe, &flipped).unwrap();
    let f = AddinProcess::launch(&spec, &host, T).err().unwrap();
    assert_eq!(f.code().as_str(), "core.addin_untrusted", "{f:?}");
    assert!(f.message().contains("bin/echo.exe changed"), "{}", f.message());
    std::fs::write(&exe, &original).unwrap();
    write_manifest(&dir, "extra.dat");
    let swapped = discovered_spec(&dir);
    let f = AddinProcess::launch(&swapped, &host, T).err().unwrap();
    assert!(f.message().contains("addin.json changed"), "{}", f.message());
    write_manifest(&dir, "bin/echo.exe");
    // Rewriting the manifest to the same bytes is the original again.
    let again = AddinProcess::launch(&discovered_spec(&dir), &host, T).unwrap();
    again.shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&root);
}

/// `cargo test -p craft-addin-testkit --test conformance launch_times -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, not a check"]
fn launch_times_by_transport() {
    for (name, exe) in [("echo", env!("CARGO_BIN_EXE_craft-echo-addin")), ("cam-demo", env!("CARGO_BIN_EXE_craft-cam-demo"))] {
        for transport in [Transport::Stdio1, Transport::Local1] {
            let spec = on(spec(exe, &[]), transport);
            let mut times = Vec::new();
            for _ in 0..25 {
                let t = Instant::now();
                let p = AddinProcess::launch(&spec, &fake_host(), T).unwrap();
                times.push(t.elapsed());
                p.shutdown(Duration::from_secs(2));
            }
            times.sort();
            println!("{name} {transport:?}: launch to core.ready, median {:?}, min {:?}, max {:?} (25 runs)", times[12], times[0], times[24]);
        }
    }
}

#[test]
fn craft_channel_is_not_leaked_to_stdio_addins_or_passed_on_by_local_1_addins() {
    use std::io::{BufRead, BufReader};
    // A host that has CRAFT_CHANNEL=1 itself still starts a stdio add-in as a stdio add-in.
    let mut probe = std::process::Command::new(env!("CARGO_BIN_EXE_craft-host-probe"))
        .args(["stdio-1", env!("CARGO_BIN_EXE_craft-echo-addin"), "x"])
        .env("CRAFT_CHANNEL", "1")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(probe.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let _ = probe.kill();
    let _ = probe.wait();
    assert!(line.starts_with("pid "), "the stdio add-in did not start: {line:?}");
    // A local-1 add-in drops the variable once it has the bootstrap, so its children do not see it.
    let p = AddinProcess::launch(&on(broken("env-check"), Transport::Local1), &fake_host(), T).unwrap();
    let r = p.call(commands::RUN, &json!({"name": "work"}), T).unwrap();
    assert_eq!(r["channel_var_set"], false);
    p.shutdown(Duration::from_secs(2));
}

#[test]
fn an_addin_gets_its_own_data_folder_outside_its_install_folder() {
    let data = std::env::temp_dir().join(format!("craft-data-{}", std::process::id()));
    let mut host = fake_host();
    host.data_dir = Some(data.clone());
    let mut spec = broken("env-check");
    spec.trust = Some(craft_addin_host::TrustSpec {
        dir: std::env::temp_dir(),
        id: "demo-addin".into(),
        name: "Demo".into(),
        version: "1".into(),
        files: vec![],
        executable: "x".into(),
        manifest: vec![],
        signature: None,
    });
    let p = AddinProcess::launch(&spec, &host, T).unwrap();
    let r = p.call(commands::RUN, &json!({"name": "work"}), T).unwrap();
    let own = data.join("demo-addin");
    assert!(own.is_dir(), "the host did not create the data folder");
    assert_eq!(r["data_dir"], own.to_string_lossy().as_ref());
    assert_eq!(r["no_bytecode"], "1");
    p.shutdown(Duration::from_secs(2));
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn an_addin_cannot_offer_trust_this_build_on_its_own_failures() {
    use craft_addin_host::craft_channel::frame::{Event, encode_message};
    use craft_addin_host::craft_channel::stream::FrameReader;
    use craft_addin_host::craft_channel::{Envelope, Limits, Remedy};
    use std::io::Write;
    let (conn, _rx, pr, mut pw) = connected_pair();
    // The peer answers every request with an error that carries the host-only remedy.
    std::thread::spawn(move || {
        let mut reader = FrameReader::new(pr, Limits::default());
        while let Ok(Some(event)) = reader.next_event() {
            if let Event::Message(bytes) = event
                && let Ok(Envelope::Request { id, .. }) = Envelope::decode(&bytes)
            {
                let failure = core::Code::AddinUntrusted.failure("x").with_remedy(Remedy::TrustBuild);
                let mut frame = Vec::new();
                encode_message(&serde_json::to_vec(&Envelope::err(id, failure)).unwrap(), &mut frame);
                let _ = pw.write_all(&frame);
            }
        }
    });
    let f = conn.request("x.fail", &json!({})).wait(T).unwrap_err();
    assert!(!format!("{f:?}").contains("TrustBuild"), "{f:?}");
    assert!(matches!(f, craft_addin_host::craft_channel::Failure::Block { remedy: None, .. }), "{f:?}");
}

#[cfg(windows)]
#[test]
fn a_data_folder_that_is_a_junction_is_refused() {
    let base = std::env::temp_dir().join(format!("craft-data-link-{}", std::process::id()));
    let target = base.join("elsewhere");
    std::fs::create_dir_all(&target).unwrap();
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(base.join("demo-addin")).arg(&target).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stdout));
    let mut host = fake_host();
    host.data_dir = Some(base.clone());
    let mut spec = broken("env-check");
    spec.trust = Some(craft_addin_host::TrustSpec {
        dir: std::env::temp_dir(),
        id: "demo-addin".into(),
        name: "Demo".into(),
        version: "1".into(),
        files: vec![],
        executable: "x".into(),
        manifest: vec![],
        signature: None,
    });
    let f = AddinProcess::launch(&spec, &host, T).err().expect("a linked data folder launched");
    assert!(f.message().contains("data folder"), "{f:?}");
    let _ = std::fs::remove_dir_all(&base);
}
