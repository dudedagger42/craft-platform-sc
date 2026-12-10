//! The line REPL: `craft-host-sim run <folder>`. One command per line; everything the add-in does
//! is printed as JSON lines on stdout (prompts and help go to stderr).

use std::io::IsTerminal;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::launch::describe;
use crate::session::Session;

pub const HELP: &str = "\
commands (one per line; output is JSON lines on stdout):
  call <method> [json]     send a request and wait for the answer, e.g.  call ui.modules
  send <method> [json]     send a request without waiting; its answer prints when it arrives
  notify <method> [json]   send a notification, e.g.  notify design.selection {\"faces\":[]}
  cancel <id>              send core.cancel for a request id printed by `send`
  health                   what the watchdog thinks of the add-in
  caps                     the capabilities this simulated host offers and what was negotiated
  start | stop | restart | kill
  trust                    \"Trust this build\" after a developer add-in changed on disk (needs --dev)
  wait [ms]                keep printing what arrives for a while (default 1000)
  help | quit";

/// What the REPL ended with.
pub struct Outcome {
    /// False when the add-in never started.
    pub started: bool,
}

fn split_json(rest: &str) -> Result<Value, String> {
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(rest).map_err(|e| format!("not JSON: {e}"))
}

/// Runs the commands from `lines` until `quit` or the end of input.
pub fn run(session: &mut Session, lines: impl Iterator<Item = String> + Send + 'static, prompt: bool) -> Outcome {
    let started = session.start().is_ok();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in lines {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    if prompt {
        eprintln!("{}\n{HELP}", crate::DRAFT);
    }
    loop {
        if prompt {
            eprint!("> ");
        }
        // Print what arrives while idle, and notice the end of input.
        let line = loop {
            session.poll();
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(l) => break Some(l),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        let Some(line) = line else { break };
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (cmd, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let (method, args) = rest.trim().split_once(char::is_whitespace).unwrap_or((rest.trim(), ""));
        let error = |session: &Session, m: String| session.emit(json!({"event": "error", "message": m}));
        match cmd {
            "quit" | "exit" => break,
            "help" | "?" => eprintln!("{HELP}"),
            "caps" => {
                let negotiated = session.negotiated();
                session.emit(json!({
                    "event": "caps",
                    "host_offers": serde_json::to_value(&session.host.info.offers).unwrap_or_default(),
                    "negotiated": serde_json::to_value(&negotiated).unwrap_or_default(),
                }));
            }
            "start" => {
                let _ = session.start();
            }
            "restart" => {
                session.stop();
                let _ = session.start();
            }
            "stop" => session.stop(),
            "kill" => session.kill(),
            "trust" => {
                if session.trust_build().is_ok() {
                    let _ = session.start();
                }
            }
            "health" => {
                let h = session.health().map(|h| match h {
                    craft_addin_host::Health::Responsive => "responsive".to_owned(),
                    craft_addin_host::Health::NotResponding(r) => format!("not_responding: {r:?}"),
                });
                session.emit(json!({"event": "health", "state": h}));
            }
            "wait" => {
                let ms: u64 = rest.trim().parse().unwrap_or(1000);
                let end = std::time::Instant::now() + Duration::from_millis(ms);
                while std::time::Instant::now() < end {
                    session.poll();
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            "call" | "send" | "notify" if method.is_empty() => error(session, format!("usage: {cmd} <method> [json]")),
            "call" | "send" | "notify" => match split_json(args) {
                Err(e) => error(session, e),
                Ok(params) => match cmd {
                    "call" if session.process.is_none() => error(session, "the add-in is not running (use `start`)".into()),
                    "call" => {
                        if let Err(f) = session.call(method, params, Duration::from_secs(30))
                            && !session.running()
                        {
                            error(session, describe(&f));
                        }
                    }
                    "send" => {
                        if let Err(e) = session.send(method, params) {
                            error(session, e);
                        }
                    }
                    _ => {
                        if let Err(e) = session.notify(method, params) {
                            error(session, e);
                        }
                    }
                },
            },
            "cancel" => match rest.trim().parse::<u64>() {
                Ok(id) => {
                    if let Err(e) = session.cancel(id) {
                        error(session, e);
                    }
                }
                Err(_) => error(session, "usage: cancel <request id>".into()),
            },
            other => error(session, format!("unknown command `{other}` (try `help`)")),
        }
    }
    session.stop();
    Outcome { started }
}

/// The lines of stdin, and whether it is a terminal (so a prompt makes sense).
pub fn stdin_lines() -> (impl Iterator<Item = String> + Send + 'static, bool) {
    let tty = std::io::stdin().is_terminal();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    (rx.into_iter(), tty)
}
