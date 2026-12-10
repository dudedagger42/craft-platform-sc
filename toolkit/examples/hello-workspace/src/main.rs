//! hello-workspace: the smallest add-in that adds something to SolidCraft's screen: a "Hello"
//! workspace with a ribbon button and a docked panel. DRAFT: protocol major 0.
//!
//! - `greet` (command, run by the ribbon button and by the panel's button) says hello and counts.
//! - the panel `hello.panel` shows the last greeting, the count and a name field.
//!
//! The ribbon, the panel and the commands are declared twice, in `addin.json` (so the host can
//! draw the workspace before the program runs) and here (the live answer, which wins).

use craft_addin::craft_channel::message::core::Level;
use craft_addin::craft_channel::workspace::{Panel, RibbonCommand, RibbonGroup, RibbonTab, Workspace, Zone};
use craft_addin::{App, Command, Failure, Value, node, refuse};
use serde::{Deserialize, Serialize};

const PANEL: &str = "hello.panel";

#[derive(Default)]
struct State {
    name: String,
    last: String,
    count: u32,
}

#[derive(Deserialize, Default)]
struct Greet {
    /// Who to greet; the panel's name field when absent.
    name: Option<String>,
}

#[derive(Serialize)]
struct Greeting {
    text: String,
    count: u32,
}

fn greet(state: &mut State, cx: &craft_addin::Context, p: Greet) -> Result<Greeting, Failure> {
    let name = p.name.unwrap_or_else(|| state.name.clone());
    if name.trim().is_empty() {
        return Err(refuse("hello.no_name", "Type a name in the Hello panel first.", "name"));
    }
    if name.chars().count() > 100 {
        return Err(refuse("hello.name_too_long", "A name is at most 100 characters.", "name"));
    }
    state.count += 1;
    state.last = format!("Hello, {}!", name.trim());
    cx.log(Level::Info, &format!("greeted {}", name.trim()));
    Ok(Greeting { text: state.last.clone(), count: state.count })
}

fn tree(state: &State) -> Value {
    let shown = if state.last.is_empty() { "-" } else { &state.last };
    node::section(
        PANEL,
        Some("Hello"),
        vec![
            node::text_field(&format!("{PANEL}/name"), "Name", &state.name, 1),
            node::action(&format!("{PANEL}/greet"), "Greet", "hello.greet", state.name.trim().is_empty().then_some("Type a name first.")),
            node::readout(&format!("{PANEL}/last"), "Last greeting", shown),
            node::readout(&format!("{PANEL}/count"), "Greetings", &state.count.to_string()),
        ],
    )
}

fn workspace() -> Workspace {
    Workspace {
        id: "hello".into(),
        name: "Hello".into(),
        icon: String::new(),
        ribbon: vec![RibbonTab {
            name: "Hello".into(),
            groups: vec![RibbonGroup {
                name: "Greet".into(),
                commands: vec![RibbonCommand { command: "greet".into(), title: "Greet".into(), icon: String::new() }],
            }],
        }],
        panels: vec![Panel { module: PANEL.into(), zone: Zone::Left }],
    }
}

fn main() -> std::process::ExitCode {
    let app = App::new("hello", "Hello", env!("CARGO_PKG_VERSION"), State::default)
        .command(Command::new("greet", "Greet", "Says hello to the name in the panel, or to `name`."), greet)
        .panel(PANEL, "Hello", "tool_panel", tree)
        .on_intent(|state: &mut State, cx, _module, node_id, act, _phase| {
            match node_id.strip_prefix(PANEL).unwrap_or_default() {
                // The user's own edit: the revision stays, so the host keeps its edit buffer.
                "/name" => state.name = node::set_value(act).and_then(Value::as_str).unwrap_or_default().chars().take(100).collect(),
                "/greet" if node::is_activate(act) => {
                    greet(state, cx, Greet::default())?;
                }
                _ => {}
            }
            Ok(())
        })
        .workspace(workspace());
    match app.serve() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hello-workspace: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
