//! A second workspace add-in, to show the workspace declaration is not FieldCraft-shaped: a CAM
//! workspace with setups and operations in its tree. Nothing is machined; every operation is a
//! placeholder.

use craft_addin::craft_channel::commands::CommandSpec;
use craft_addin::craft_channel::message::Failure;
use craft_addin::craft_channel::message::core::Product;
use craft_addin::craft_channel::ui::ModuleDecl;
use craft_addin::craft_channel::workspace::{Panel, RibbonCommand, RibbonGroup, RibbonTab, Workspace, Zone};
use craft_addin::{Addin, Context, Value, json, node, refuse, serve};

const TREE: &str = "cam-demo.tree";
const PROPS: &str = "cam-demo.properties";

const OPERATIONS: [(&str, &str); 7] = [
    ("facing", "Facing"),
    ("contour", "2D contour"),
    ("pocket", "2D pocket"),
    ("drill", "Drill"),
    ("adaptive", "Adaptive clearing"),
    ("parallel", "Parallel"),
    ("scallop", "Scallop"),
];

struct Setup {
    name: String,
    operations: Vec<(String, f64)>,
}

#[derive(Default)]
struct Cam {
    setups: Vec<Setup>,
    /// (setup, operation) of the selected tree row; operation `None` selects the setup.
    selected: Option<(usize, Option<usize>)>,
    note: String,
}

fn tab(name: &str, groups: &[(&str, &[(&str, &str)])]) -> RibbonTab {
    RibbonTab {
        name: name.into(),
        groups: groups
            .iter()
            .map(|(g, cmds)| RibbonGroup {
                name: (*g).into(),
                commands: cmds.iter().map(|(c, t)| RibbonCommand { command: (*c).into(), title: (*t).into(), icon: String::new() }).collect(),
            })
            .collect(),
    }
}

pub fn workspace() -> Workspace {
    Workspace {
        id: "machining".into(),
        name: "CAM demo".into(),
        icon: "cam".into(),
        ribbon: vec![
            tab("Setup", &[("Setup", &[("new-setup", "New setup"), ("stock", "Stock")]), ("Tools", &[("tools", "Tool library")])]),
            tab("2D", &[("2D", &[("facing", "Facing"), ("contour", "2D contour"), ("pocket", "2D pocket"), ("drill", "Drill")])]),
            tab("3D", &[("3D", &[("adaptive", "Adaptive clearing"), ("parallel", "Parallel"), ("scallop", "Scallop")])]),
            tab("Actions", &[("Check", &[("simulate", "Simulate")]), ("Output", &[("post", "Post process")])]),
        ],
        panels: vec![Panel { module: TREE.into(), zone: Zone::Left }, Panel { module: PROPS.into(), zone: Zone::Right }],
    }
}

impl Cam {
    fn add_operation(&mut self, kind: &str) -> Result<Value, Failure> {
        let title = OPERATIONS.iter().find(|(k, _)| *k == kind).map(|(_, t)| *t).unwrap_or(kind);
        if self.setups.is_empty() {
            self.new_setup();
        }
        let s = self.selected.map_or(self.setups.len() - 1, |(s, _)| s);
        let Some(setup) = self.setups.get_mut(s) else { return Err(refuse("cam.no_setup", "Select a setup first.", "")) };
        setup.operations.push((format!("{title} {}", setup.operations.len() + 1), 6.0));
        self.selected = Some((s, Some(setup.operations.len() - 1)));
        Ok(json!({}))
    }

    fn new_setup(&mut self) {
        self.setups.push(Setup { name: format!("Setup {}", self.setups.len() + 1), operations: Vec::new() });
        self.selected = Some((self.setups.len() - 1, None));
    }

    fn tree(&self) -> Value {
        let mut rows = vec![node::heading(&format!("{TREE}/h"), "Setups")];
        if self.setups.is_empty() {
            rows.push(node::body(&format!("{TREE}/empty"), "No setups yet. Setup > New setup starts one."));
        }
        for (i, s) in self.setups.iter().enumerate() {
            let mark = |sel: bool| if sel { "> " } else { "" };
            rows.push(node::action(&format!("{TREE}/s{i}"), &format!("{}{}", mark(self.selected == Some((i, None))), s.name), "cam.select", None));
            for (j, (op, _)) in s.operations.iter().enumerate() {
                let label = format!("    {}{op}", mark(self.selected == Some((i, Some(j)))));
                rows.push(node::action(&format!("{TREE}/s{i}o{j}"), &label, "cam.select", None));
            }
        }
        node::section(TREE, Some("CAM browser"), rows)
    }

    fn properties(&self) -> Value {
        let id = |s: &str| format!("{PROPS}/{s}");
        let mut rows = Vec::new();
        let setup = self.selected.and_then(|(s, _)| self.setups.get(s));
        match (setup, self.selected.and_then(|(_, o)| o)) {
            (Some(setup), None) => {
                rows.push(node::readout(&id("name"), "Setup", &setup.name));
                rows.push(node::readout(&id("wcs"), "Work origin", "Stock box, top corner"));
                rows.push(node::readout(&id("ops"), "Operations", &setup.operations.len().to_string()));
            }
            (Some(setup), Some(o)) if let Some((name, step)) = setup.operations.get(o) => {
                rows.push(node::readout(&id("name"), "Operation", name));
                rows.push(node::number_field(&id("stepdown"), "Stepdown", *step, Some("mm"), Some(0.1), Some(50.0), 1));
                rows.push(node::readout(&id("tool"), "Tool", "6 mm flat end mill (placeholder)"));
            }
            _ => rows.push(node::body(&id("none"), "Select a setup or an operation in the browser.")),
        }
        if !self.note.is_empty() {
            rows.push(node::notice(&id("note"), "info", &self.note));
        }
        node::section(PROPS, Some("Properties"), rows)
    }
}

impl Addin for Cam {
    fn product(&self) -> Product {
        Product { id: "cam-demo".into(), name: "CAM demo".into(), version: env!("CARGO_PKG_VERSION").into() }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let spec = |name: &str, title: &str| CommandSpec {
            name: name.into(),
            title: title.into(),
            description: String::new(),
            params: json!({"type": "object"}),
            cancellable: false,
        };
        let mut c = vec![
            spec("new-setup", "New setup"),
            spec("stock", "Stock"),
            spec("tools", "Tool library"),
            spec("simulate", "Simulate"),
            spec("post", "Post process"),
        ];
        c.extend(OPERATIONS.iter().map(|(k, t)| spec(k, t)));
        c
    }

    fn run_command(&mut self, _cx: &Context, name: &str, _params: Value) -> Result<Value, Failure> {
        self.note.clear();
        match name {
            "new-setup" => {
                self.new_setup();
                Ok(json!({}))
            }
            "stock" | "tools" | "simulate" | "post" => {
                self.note = format!("{name}: a placeholder in this demo.");
                Err(refuse("cam.placeholder", "This demo has no toolpaths: it shows the workspace only.", ""))
            }
            kind => self.add_operation(kind),
        }
    }

    fn modules(&self) -> Vec<ModuleDecl> {
        vec![
            ModuleDecl { id: TREE.into(), title: "CAM browser".into(), role: "tool_panel".into() },
            ModuleDecl { id: PROPS.into(), title: "Properties".into(), role: "tool_panel".into() },
        ]
    }

    fn workspaces(&self) -> Vec<Workspace> {
        vec![workspace()]
    }

    fn describe(&self, module: &str) -> Option<Value> {
        match module {
            TREE => Some(self.tree()),
            PROPS => Some(self.properties()),
            _ => None,
        }
    }

    fn intent(&mut self, _cx: &Context, _module: &str, node_id: &str, act: &Value, _phase: &str) -> Result<(), Failure> {
        if let Some(row) = node_id.strip_prefix(&format!("{TREE}/s")).filter(|_| node::is_activate(act)) {
            let (s, o) = row.split_once('o').map_or((row, None), |(s, o)| (s, Some(o)));
            let s: usize = s.parse().unwrap_or(usize::MAX);
            let o = o.and_then(|o| o.parse::<usize>().ok());
            if self.setups.get(s).is_some_and(|setup| o.is_none_or(|o| o < setup.operations.len())) {
                self.selected = Some((s, o));
            }
        }
        if node_id == format!("{PROPS}/stepdown")
            && let (Some((s, Some(o))), Some(v)) = (self.selected, node::set_value(act).and_then(Value::as_f64))
            && let Some(op) = self.setups.get_mut(s).and_then(|setup| setup.operations.get_mut(o))
        {
            op.1 = v.clamp(0.1, 50.0);
        }
        Ok(())
    }
}

fn main() -> std::process::ExitCode {
    // Stands in for a heavy add-in in demos and tests of the host's start-up line.
    if let Some(ms) = std::env::var("CRAFT_DEMO_START_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        std::thread::sleep(std::time::Duration::from_millis(ms.min(30_000)));
    }
    match serve(Cam::default()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("craft-cam-demo: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
