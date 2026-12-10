//! A stand-in host for the host-death test: starts an add-in, gives it a long command, prints its
//! pid, then waits to be killed. Arguments: transport (`local-1` or `stdio-1`), add-in program,
//! the add-in's first argument.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use craft_addin_host::craft_channel::commands;
use craft_addin_host::{AddinProcess, LaunchSpec, Transport};
use craft_addin_testkit::fake_host;
use serde_json::json;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(transport), Some(exe), Some(mode)) = (args.get(1).and_then(|t| Transport::parse(t)), args.get(2), args.get(3)) else {
        eprintln!("usage: craft-host-probe <transport> <addin> <mode>");
        std::process::exit(2);
    };
    let spec =
        LaunchSpec { executable: PathBuf::from(exe), args: vec![mode.clone()], cwd: None, transports: vec![transport], scope: None, trust: None };
    let process = match AddinProcess::launch(&spec, &fake_host(), Duration::from_secs(10)) {
        Ok(p) => p,
        Err(f) => {
            eprintln!("launch failed: {}", f.message());
            std::process::exit(3);
        }
    };
    let _work = process.request(commands::RUN, &json!({"name": "work"}));
    println!("pid {}", process.id());
    let _ = std::io::stdout().flush();
    std::thread::sleep(Duration::from_secs(120));
}
