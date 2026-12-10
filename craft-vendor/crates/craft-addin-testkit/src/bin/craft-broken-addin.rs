//! Deliberately broken add-ins for the conformance tests. The first argument picks the fault:
//! `stdout-noise` prints text before speaking the channel, `defect-on-params` answers odd
//! parameters with a Defect, `exit-on-command` exits mid-request, `env-check` reports the environment the host gave it, `print-mid-command` prints to stdout and stderr while serving (survivable through the SDK), `big-first-message`, `early-buffer`, `early-request` and `silent` misbehave, `ignore-bootstrap` sleeps without ever reading its bootstrap, `die-at-start` exits at once before the handshake and then wait, `busy` blocks every command
//! for `CRAFT_BUSY_MS` milliseconds (a well-behaved but slow add-in).

use std::time::Duration;

use craft_addin::craft_channel::commands::CommandSpec;
use craft_addin::craft_channel::message::Failure;
use craft_addin::craft_channel::message::core::{self, Product};
use craft_addin::{Addin, Context, Value, json, serve};

struct Broken {
    mode: String,
    /// Written when `core.ready` arrives: proof that the host sent a request to this peer.
    marker: Option<std::path::PathBuf>,
}

impl Addin for Broken {
    fn product(&self) -> Product {
        Product { id: "broken".into(), name: format!("Broken ({})", self.mode), version: "0.0.0".into() }
    }

    fn ready(&mut self, _: &craft_addin::craft_channel::message::core::Ready) {
        if let Some(m) = &self.marker {
            let _ = std::fs::write(m, b"ready");
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![CommandSpec { name: "work".into(), title: "Work".into(), description: String::new(), params: json!({}), cancellable: false }]
    }

    fn run_command(&mut self, _cx: &Context, _name: &str, params: Value) -> Result<Value, Failure> {
        match self.mode.as_str() {
            "defect-on-params" if !params.is_object() => Err(core::Code::Internal.failure("Unexpected parameters.")),
            "exit-on-command" => std::process::exit(3),
            "env-check" => Ok(json!({
                "channel_var_set": std::env::var_os("CRAFT_CHANNEL").is_some(),
                "data_dir": std::env::var("CRAFT_DATA_DIR").ok(),
                "no_bytecode": std::env::var("PYTHONDONTWRITEBYTECODE").ok(),
            })),
            "print-mid-command" => {
                println!("stray stdout text from a library");
                craft_stdout::write_fd1_like_native_code(b"native fd 1 text\n");
                eprintln!("stray stderr text");
                Ok(json!({}))
            }
            "busy" => {
                let from_env = std::env::var("CRAFT_BUSY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
                let ms = params.get("ms").and_then(Value::as_u64).unwrap_or(from_env);
                std::thread::sleep(Duration::from_millis(ms));
                Ok(json!({}))
            }
            _ => Ok(json!({})),
        }
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "ignore-bootstrap" {
        // Reads nothing, connects to nothing, never exits: what a bad-bootstrap check must not pass.
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    // Peers that misbehave before authenticating: write raw bytes, then wait to be killed.
    let raw: Option<Vec<u8>> = match mode.as_str() {
        "big-first-message" => Some(vec![1, 0, 0, 0x10, 0]),
        "early-buffer" => Some([&[2u8, 16, 0, 0, 0][..], &[0; 8], &[1, 0, 0, 0, 0, 0, 0, 0]].concat()),
        "early-request" => {
            let json = br#"{"kind":"request","id":1,"method":"core.ping","params":{}}"#;
            let mut f = vec![1, json.len() as u8, 0, 0, 0];
            f.extend_from_slice(json);
            Some(f)
        }
        "silent" => Some(Vec::new()),
        _ => None,
    };
    if mode == "no-token" || mode == "wrong-token" {
        // An add-in that was started by the host but does not hold the token it was given.
        let marker = std::env::args().nth(2).map(std::path::PathBuf::from);
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let Ok(boot) = craft_addin::craft_channel::auth::Bootstrap::parse(&line) else { std::process::exit(5) };
        let addin = Broken { mode: mode.clone(), marker };
        let served = if mode == "no-token" {
            match craft_transport::connect(&boot.endpoint) {
                Ok((r, w)) => craft_addin::run(addin, r, w),
                Err(e) => Err(e),
            }
        } else {
            craft_addin::serve_local_with_token(addin, &boot.endpoint, craft_addin::craft_channel::auth::Secret::new(vec![9; 32]))
        };
        if let Err(e) = served {
            eprintln!("craft-broken-addin: {e}");
        }
        return;
    }
    if mode == "die-at-start" {
        eprintln!("craft-broken-addin: dying at start");
        std::process::exit(7);
    }
    if let Some(bytes) = raw {
        use std::io::Write;
        if std::env::var_os("CRAFT_CHANNEL").is_some_and(|v| v == "1") {
            // local-1: the same bytes, down the channel instead of stdout.
            let mut line = String::new();
            let _ = std::io::stdin().read_line(&mut line);
            let Ok(boot) = craft_addin::craft_channel::auth::Bootstrap::parse(&line) else { std::process::exit(5) };
            let Ok((_r, mut w)) = craft_transport::connect(&boot.endpoint) else { std::process::exit(6) };
            let _ = w.write_all(&bytes);
            let _ = w.flush();
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let _ = std::io::stdout().write_all(&bytes);
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    if mode == "stdout-noise" {
        println!("Starting broken add-in...");
    }
    if let Err(e) = serve(Broken { mode, marker: None }) {
        eprintln!("craft-broken-addin: {e}");
    }
}
