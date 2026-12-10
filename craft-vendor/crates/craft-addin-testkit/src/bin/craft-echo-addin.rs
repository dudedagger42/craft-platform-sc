//! The trivial add-in that proves the loop: a panel with a text field, an Echo button, a
//! counter and a slow, cancellable count that reports progress.

use std::time::Duration;

use craft_addin::craft_channel::commands::CommandSpec;
use craft_addin::craft_channel::message::Failure;
use craft_addin::craft_channel::message::core::{Level, Product};
use craft_addin::craft_channel::ui::ModuleDecl;
use craft_addin::{Addin, Context, Value, json, node, refuse, serve, stopped};

const PANEL: &str = "echo.panel";

#[derive(Default)]
struct Echo {
    text: String,
    echoed: String,
    count: u32,
    status: String,
}

impl Echo {
    fn say(&mut self, text: &str) -> Result<String, Failure> {
        if text.trim().is_empty() {
            return Err(refuse("echo.empty", "Type something to echo.", "text"));
        }
        if text.chars().count() > 1000 {
            return Err(refuse("echo.too_long", "Echo takes at most 1,000 characters.", "text"));
        }
        self.count += 1;
        self.echoed = text.to_owned();
        Ok(self.echoed.clone())
    }

    fn slow(&mut self, cx: &Context, ms: u64) -> Result<Value, Failure> {
        let steps = 20u64;
        for i in 0..steps {
            if cx.cancelled() {
                self.status = "Stopped.".into();
                return Err(stopped());
            }
            let fraction = i as f64 / steps as f64;
            cx.progress(Some(fraction), &format!("Step {} of {steps}", i + 1));
            self.status = format!("Working... {:.0} %", fraction * 100.0);
            cx.snapshot(PANEL, self.tree());
            std::thread::sleep(Duration::from_millis(ms / steps));
        }
        self.status = "Done.".into();
        Ok(json!({ "steps": steps }))
    }

    fn tree(&self) -> Value {
        let here = format!("{} {} (pid {})", std::env::consts::OS, std::env::consts::ARCH, std::process::id());
        node::section(
            PANEL,
            Some("Echo add-in"),
            vec![
                node::body(&format!("{PANEL}/about"), "A separate process, drawn by the host through the Craft channel."),
                node::text_field(&format!("{PANEL}/text"), "Text", &self.text, 1),
                node::action(&format!("{PANEL}/say"), "Echo", "echo.say", self.text.trim().is_empty().then_some("Type something first.")),
                node::readout(&format!("{PANEL}/echoed"), "Echoed", if self.echoed.is_empty() { "-" } else { &self.echoed }),
                node::readout(&format!("{PANEL}/count"), "Times", &self.count.to_string()),
                node::separator(&format!("{PANEL}/sep")),
                node::action(&format!("{PANEL}/slow"), "Slow count (2 s)", "echo.slow", None),
                node::readout(&format!("{PANEL}/status"), "Status", if self.status.is_empty() { "Idle" } else { &self.status }),
                node::readout(&format!("{PANEL}/process"), "Process", &here),
            ],
        )
    }
}

impl Addin for Echo {
    fn product(&self) -> Product {
        Product { id: "echo".into(), name: "Echo".into(), version: env!("CARGO_PKG_VERSION").into() }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec {
                name: "say".into(),
                title: "Echo text".into(),
                description: "Returns the text it is given.".into(),
                params: json!({"type": "object", "required": ["text"], "properties": {"text": {"type": "string"}}}),
                cancellable: false,
            },
            CommandSpec {
                name: "slow".into(),
                title: "Slow count".into(),
                description: "Counts for `ms` milliseconds with progress; Stop ends it.".into(),
                params: json!({"type": "object", "properties": {"ms": {"type": "integer", "minimum": 0, "maximum": 60000}}}),
                cancellable: true,
            },
        ]
    }

    fn run_command(&mut self, cx: &Context, name: &str, params: Value) -> Result<Value, Failure> {
        match name {
            "say" => {
                let text = params.get("text").and_then(Value::as_str).ok_or_else(|| refuse("echo.no_text", "Give the text to echo.", "text"))?;
                self.say(text).map(|t| json!({ "text": t, "count": self.count }))
            }
            "slow" => {
                let ms = match params.get("ms") {
                    None => 2000,
                    Some(v) => v.as_u64().filter(|ms| *ms <= 60_000).ok_or_else(|| refuse("echo.bad_ms", "ms is 0 to 60,000.", "ms"))?,
                };
                self.slow(cx, ms)
            }
            _ => Err(refuse("echo.no_command", "No such command.", "name")),
        }
    }

    fn modules(&self) -> Vec<ModuleDecl> {
        vec![ModuleDecl { id: PANEL.into(), title: "Echo".into(), role: "tool_panel".into() }]
    }

    fn describe(&self, module: &str) -> Option<Value> {
        (module == PANEL).then(|| self.tree())
    }

    fn intent(&mut self, cx: &Context, _module: &str, node_id: &str, act: &Value, _phase: &str) -> Result<(), Failure> {
        match node_id.strip_prefix(PANEL).unwrap_or_default() {
            "/text" => {
                // The user's own edit: the revision stays, so the host keeps its edit buffer.
                if let Some(text) = node::set_value(act).and_then(Value::as_str) {
                    self.text = text.chars().take(1000).collect();
                }
            }
            "/say" if node::is_activate(act) => {
                let text = self.text.clone();
                self.say(&text)?;
                cx.log(Level::Info, &format!("echoed {} characters", text.chars().count()));
            }
            "/slow" if node::is_activate(act) => {
                self.slow(cx, 2000)?;
            }
            _ => {}
        }
        Ok(())
    }
}

fn main() -> std::process::ExitCode {
    match serve(Echo::default()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("craft-echo-addin: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
