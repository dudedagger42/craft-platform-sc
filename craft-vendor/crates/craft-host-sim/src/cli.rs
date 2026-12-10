//! The command lines of `craft-host-sim` and `craft-conform`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use craft_addin_host::Transport;
use serde_json::json;

use crate::launch::{HostOptions, SimHost};
use crate::session::{Session, stdout_emit};
use crate::{DRAFT, conform, exit, package, repl, script};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn host_sim_help() -> String {
    format!(
        "craft-host-sim {VERSION}\n{DRAFT}\n\n\
A mock Craft host: starts an add-in folder the way SolidCraft does (manifest and trust checks,\n\
local-1 with the auth handshake, stdio-1 (the simulator falls back to it), capability negotiation, watchdog) and lets you\n\
talk to it. Everything is printed as JSON lines on stdout.\n\n\
USAGE\n\
  craft-host-sim [flags] run <folder>                 interactive: call <method> [json], send, cancel, ...\n\
  craft-host-sim [flags] script <folder> <script.json> play a scenario; exit 1 if a step fails\n\
  craft-host-sim [flags] conform <folder> [--json]    the conformance suite (same as craft-conform)\n\
  craft-host-sim inspect <folder>                      what discovery makes of addin.json\n\
  craft-host-sim package <source> --exe <program> --out <dir> [--include <file>]...\n\
                                                       assemble an installable folder and write its files list\n\
  craft-host-sim caps                                  the capabilities this host offers\n\n\
FLAGS\n\
  --dev              the Developer add-ins preference: allow an unsigned folder and pin it on first use\n\
  --skip-trust       skip all trust checks (SolidCraft never does; for a folder with no files list yet)\n\
  --transport <t>    local-1 or stdio-1, instead of the manifest's list\n\
  --timeout <secs>   launch deadline (default 10)\n\
  --data-dir <dir>   the add-in's CRAFT_DATA_DIR (default: a temporary folder)\n\
  --arg <text>       an extra command-line argument for the add-in's program (repeatable)\n\
  --help, --version\n\n\
EXIT CODES\n\
  0 ok   1 a check or step failed   2 bad command line   3 the add-in could not be started\n"
    )
}

fn conform_help() -> String {
    format!(
        "craft-conform {VERSION}\n{DRAFT}\n\n\
Checks an add-in folder against the Craft add-in protocol: handshake on each declared transport,\n\
authentication, framing, every negotiated capability against the JSON Schemas, error classes,\n\
cancel, watchdog pings, shutdown and a closed channel.\n\n\
USAGE\n\
  craft-conform <addin folder> [--json] [--script <file>] [--skip-trust] [--trace]\n\n\
  --json             print the report as JSON instead of text\n\
  --script <file>    also play a scenario (see craft-host-sim script); `cancel_commands` in it gives the\n\
                     cancel check parameters for each cancellable command\n\
  --skip-trust       do not check the files list (default: the Developer add-ins switch is on)\n\
  --arg <text>       an extra command-line argument for the add-in's program (repeatable)\n\
  --trace            print every message of every launch to stderr\n\
  --help, --version\n\n\
EXIT CODES\n\
  0 pass   1 a check failed   2 bad command line   3 the add-in could not be started\n"
    )
}

/// Parsed flags and positional arguments.
#[derive(Default)]
struct Args {
    positional: Vec<String>,
    dev: bool,
    skip_trust: bool,
    json: bool,
    trace: bool,
    help: bool,
    version: bool,
    transport: Option<Transport>,
    timeout: Option<u64>,
    data_dir: Option<PathBuf>,
    script: Option<PathBuf>,
    exe: Option<PathBuf>,
    out: Option<PathBuf>,
    include: Vec<String>,
    args: Vec<String>,
}

fn parse(args: Vec<String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| it.next().ok_or_else(|| format!("{flag} needs a value"));
        match arg.as_str() {
            "--dev" => a.dev = true,
            "--skip-trust" => a.skip_trust = true,
            "--json" => a.json = true,
            "--trace" => a.trace = true,
            "--help" | "-h" => a.help = true,
            "--version" | "-V" => a.version = true,
            "--transport" => {
                let v = value("--transport")?;
                a.transport = Some(Transport::parse(&v).ok_or_else(|| format!("--transport: `{v}` is not local-1 or stdio-1"))?);
            }
            "--timeout" => a.timeout = Some(value("--timeout")?.parse().map_err(|_| "--timeout needs whole seconds".to_owned())?),
            "--data-dir" => a.data_dir = Some(value("--data-dir")?.into()),
            "--script" => a.script = Some(value("--script")?.into()),
            "--exe" => a.exe = Some(value("--exe")?.into()),
            "--out" => a.out = Some(value("--out")?.into()),
            "--include" => a.include.push(value("--include")?),
            "--arg" => a.args.push(value("--arg")?),
            flag if flag.starts_with("--") => return Err(format!("unknown flag {flag}")),
            _ => a.positional.push(arg),
        }
    }
    Ok(a)
}

impl Args {
    fn host(&self) -> HostOptions {
        let mut h = HostOptions {
            dev: self.dev,
            skip_trust: self.skip_trust,
            transport: self.transport,
            data_dir: self.data_dir.clone(),
            args: self.args.clone(),
            ..HostOptions::default()
        };
        if let Some(s) = self.timeout {
            h.timeout = Duration::from_secs(s);
        }
        h
    }
}

fn usage(msg: &str) -> ExitCode {
    eprintln!("{msg}\n(craft-host-sim --help)");
    ExitCode::from(exit::USAGE)
}

/// `craft-host-sim`.
pub fn host_sim(args: Vec<String>) -> ExitCode {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) => return usage(&e),
    };
    if a.version {
        println!("craft-host-sim {VERSION}\n{DRAFT}");
        return ExitCode::SUCCESS;
    }
    let cmd = a.positional.first().map(String::as_str);
    if a.help || cmd.is_none() {
        print!("{}", host_sim_help());
        return if a.help { ExitCode::SUCCESS } else { ExitCode::from(exit::USAGE) };
    }
    let rest: Vec<&String> = a.positional.iter().skip(1).collect();
    match (cmd, rest.as_slice()) {
        (Some("run"), [folder]) => {
            let mut session = Session::new(PathBuf::from(folder), &a.host(), stdout_emit());
            let (lines, tty) = repl::stdin_lines();
            let outcome = repl::run(&mut session, lines, tty);
            ExitCode::from(if outcome.started { exit::OK } else { exit::NOT_STARTED })
        }
        (Some("script"), [folder, file]) => {
            let text = match std::fs::read_to_string(file) {
                Ok(t) => t,
                Err(e) => return usage(&format!("{file}: {e}")),
            };
            let sc = match script::parse(&text) {
                Ok(s) => s,
                Err(e) => return usage(&format!("{file}: {e}")),
            };
            let mut session = Session::new(PathBuf::from(folder), &a.host(), stdout_emit());
            if session.start().is_err() {
                return ExitCode::from(exit::NOT_STARTED);
            }
            let results = script::run(&mut session, &sc);
            session.stop();
            ExitCode::from(if results.iter().all(|r| r.passed) { exit::OK } else { exit::FAILED })
        }
        (Some("conform"), [folder]) => run_conform(&a, folder),
        (Some("inspect"), [folder]) => {
            let host = SimHost::new(None, &a.host());
            let found = host.inspect(std::path::Path::new(folder.as_str()));
            let status = match &found.status {
                craft_addin_host::Status::Available(spec) => json!({
                    "available": true,
                    "executable": spec.executable.display().to_string(),
                    "transports": spec.transports.iter().map(|t| t.name()).collect::<Vec<_>>(),
                }),
                craft_addin_host::Status::Blocked(f) => json!({"available": false, "why": crate::launch::describe(f)}),
            };
            println!(
                "{}",
                json!({"folder": folder, "manifest": found.manifest.as_ref().and_then(|m| serde_json::to_value(m).ok()), "status": status})
            );
            ExitCode::from(if status.get("available") == Some(&json!(true)) { exit::OK } else { exit::NOT_STARTED })
        }
        (Some("package"), [source]) => {
            let (Some(exe), Some(out)) = (&a.exe, &a.out) else { return usage("package needs --exe <program> and --out <dir>") };
            match package::package(std::path::Path::new(source.as_str()), exe, out, &a.include) {
                Ok(p) => {
                    println!("{}", json!({"event": "packaged", "dir": p.dir.display().to_string(), "executable": p.executable, "files": p.files}));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::from(exit::FAILED)
                }
            }
        }
        (Some("caps"), []) => {
            println!("{}", json!({"event": "caps", "host_offers": serde_json::to_value(crate::launch::offers()).unwrap_or_default()}));
            ExitCode::SUCCESS
        }
        _ => usage("unknown command or wrong arguments"),
    }
}

/// `craft-conform`.
pub fn conform_main(args: Vec<String>) -> ExitCode {
    let a = match parse(args) {
        Ok(a) => a,
        Err(e) => return usage(&e),
    };
    if a.version {
        println!("craft-conform {VERSION}\n{DRAFT}");
        return ExitCode::SUCCESS;
    }
    if a.help || a.positional.is_empty() {
        print!("{}", conform_help());
        return if a.help { ExitCode::SUCCESS } else { ExitCode::from(exit::USAGE) };
    }
    match a.positional.as_slice() {
        [folder] => run_conform(&a, folder),
        _ => usage("craft-conform takes one add-in folder"),
    }
}

fn run_conform(a: &Args, folder: &str) -> ExitCode {
    if a.transport.is_some() || a.dev {
        return usage(
            "conform always runs with the Developer add-ins switch on and tests every transport the manifest declares: --dev and --transport do not apply",
        );
    }
    let mut opts = conform::Options::default();
    opts.host.skip_trust = a.skip_trust;
    opts.host.transport = None;
    if let Some(s) = a.timeout {
        opts.host.timeout = Duration::from_secs(s);
    }
    opts.host.data_dir = a.data_dir.clone();
    opts.host.args.clone_from(&a.args);
    opts.script = a.script.clone();
    opts.trace = a.trace;
    let report = conform::run(std::path::Path::new(folder), &opts);
    if a.json {
        println!("{}", serde_json::to_string_pretty(&report.to_json()).unwrap_or_default());
    } else {
        print!("{}", report.to_text());
    }
    let not_started = report.find("addin.json is read and this platform can run it").is_some_and(|c| c.outcome == conform::Outcome::Fail)
        || (report.checks.iter().any(|c| c.name.starts_with("handshake over"))
            && report.checks.iter().filter(|c| c.name.starts_with("handshake over")).all(|c| c.outcome == conform::Outcome::Fail));
    ExitCode::from(if report.passed() {
        exit::OK
    } else if not_started {
        exit::NOT_STARTED
    } else {
        exit::FAILED
    })
}
